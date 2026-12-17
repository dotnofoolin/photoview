//! On-the-fly thumbnails and previews.
//!
//! Derivatives are generated at request time and written to a disk cache
//! keyed by (path, size, mtime, variant), so each one is only ever computed
//! once per version of the source file. Deleting the cache directory is
//! always safe.
//!
//! Speed tricks:
//! * JPEGs are decoded with DCT scaling (1/2, 1/4, 1/8), so a 24 MP photo
//!   is never fully decoded just to make a 360 px thumbnail.
//! * Resizing uses SIMD (fast_image_resize).
//! * Concurrent requests for the same derivative share one job, and total
//!   CPU work is bounded by a semaphore so the server stays responsive.

use std::collections::HashMap;
use std::fs::File;
use std::io::{BufReader, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use fast_image_resize as fr;
use image::metadata::Orientation;
use image::{DynamicImage, ImageDecoder, ImageReader, RgbImage};
use tokio::sync::Semaphore;

use crate::library::Entry;

/// Bump to invalidate every cached derivative after changing the pipeline.
const PIPELINE_VERSION: &str = "1";

#[derive(Debug, Clone, Copy)]
pub enum Variant {
    /// Square, center-cropped tile for the grid and list views.
    Thumb,
    /// Fits within a box; for the full-screen viewer.
    Preview,
}

impl Variant {
    fn name(self) -> &'static str {
        match self {
            Variant::Thumb => "thumb",
            Variant::Preview => "preview",
        }
    }
    fn size(self) -> u32 {
        match self {
            Variant::Thumb => 360,
            Variant::Preview => 2048,
        }
    }
    fn quality(self) -> u8 {
        match self {
            Variant::Thumb => 78,
            Variant::Preview => 84,
        }
    }
    fn crop(self) -> bool {
        matches!(self, Variant::Thumb)
    }
}

pub struct Imaging {
    cache_dir: PathBuf,
    limiter: Semaphore,
    inflight: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
}

impl Imaging {
    pub fn new(cache_dir: PathBuf, workers: usize) -> std::io::Result<Self> {
        std::fs::create_dir_all(&cache_dir)?;
        Ok(Self {
            cache_dir,
            limiter: Semaphore::new(workers.max(1)),
            inflight: Mutex::new(HashMap::new()),
        })
    }

    /// Cache key for a derivative; also used as the HTTP ETag.
    pub fn key(entry: &Entry, variant: Variant) -> String {
        let mut h = blake3::Hasher::new();
        for part in [PIPELINE_VERSION, variant.name(), &entry.rel, &entry.version()] {
            h.update(part.as_bytes());
            h.update(&[0]);
        }
        h.finalize().to_hex()[..32].to_string()
    }

    fn cache_path(&self, key: &str, variant: Variant) -> PathBuf {
        self.cache_dir
            .join(variant.name())
            .join(&key[..2])
            .join(format!("{key}.jpg"))
    }

    /// Return the path of the cached derivative, generating it if needed.
    pub async fn get(
        &self,
        src: &Path,
        entry: &Entry,
        variant: Variant,
    ) -> anyhow::Result<(PathBuf, String)> {
        let key = Self::key(entry, variant);
        let out = self.cache_path(&key, variant);
        if tokio::fs::try_exists(&out).await.unwrap_or(false) {
            return Ok((out, key));
        }

        // Single-flight: one generator per key; latecomers wait, then hit the cache.
        let lock = self
            .inflight
            .lock()
            .unwrap()
            .entry(key.clone())
            .or_default()
            .clone();
        let _guard = lock.lock().await;
        let result = async {
            if tokio::fs::try_exists(&out).await.unwrap_or(false) {
                return Ok(());
            }
            let _permit = self.limiter.acquire().await?;
            let (src, out) = (src.to_path_buf(), out.clone());
            tokio::task::spawn_blocking(move || -> anyhow::Result<()> {
                let started = std::time::Instant::now();
                let jpeg = render(&src, variant)?;
                write_atomic(&out, &jpeg)?;
                tracing::debug!(
                    src = %src.display(),
                    variant = variant.name(),
                    ms = started.elapsed().as_millis() as u64,
                    bytes = jpeg.len(),
                    "generated"
                );
                Ok(())
            })
            .await?
        }
        .await;
        self.inflight.lock().unwrap().remove(&key);
        result.map(|_| (out, key))
    }
}

fn write_atomic(out: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let dir = out.parent().expect("cache path has a parent");
    std::fs::create_dir_all(dir)?;
    let tmp = dir.join(format!(
        ".tmp-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let mut f = File::create(&tmp)?;
    f.write_all(bytes)?;
    drop(f);
    std::fs::rename(&tmp, out)
}

/// Decode `src`, resize for `variant`, and encode as JPEG.
pub fn render(src: &Path, variant: Variant) -> anyhow::Result<Vec<u8>> {
    let is_jpeg = src
        .extension()
        .map(|e| e.eq_ignore_ascii_case("jpg") || e.eq_ignore_ascii_case("jpeg"))
        .unwrap_or(false);

    let decoded = if is_jpeg {
        decode_jpeg_scaled(src, variant).or_else(|e| {
            tracing::debug!("fast JPEG path failed for {}: {e}; falling back", src.display());
            decode_generic(src)
        })?
    } else if crate::library::is_heif_path(src) {
        decode_heif(src)?
    } else {
        decode_generic(src)?
    };
    let (rgb, orientation) = decoded;

    let resized = resize(rgb, variant)?;
    let mut img = DynamicImage::ImageRgb8(resized);
    // Applied after resizing: cheaper, and a centered square crop is the
    // same no matter how the image is rotated.
    img.apply_orientation(orientation);
    let rgb = img.into_rgb8();

    let mut buf = Vec::with_capacity(64 * 1024);
    jpeg_encoder::Encoder::new(&mut buf, variant.quality()).encode(
        rgb.as_raw(),
        u16::try_from(rgb.width())?,
        u16::try_from(rgb.height())?,
        jpeg_encoder::ColorType::Rgb,
    )?;
    Ok(buf)
}

/// Fast path for JPEG: let the decoder downscale during the inverse DCT.
fn decode_jpeg_scaled(src: &Path, variant: Variant) -> anyhow::Result<(RgbImage, Orientation)> {
    let mut dec = jpeg_decoder::Decoder::new(BufReader::new(File::open(src)?));
    dec.read_info()?;
    let info = dec.info().ok_or_else(|| anyhow::anyhow!("no JPEG info"))?;
    if !matches!(info.pixel_format, jpeg_decoder::PixelFormat::RGB24 | jpeg_decoder::PixelFormat::L8) {
        anyhow::bail!("unsupported pixel format {:?}", info.pixel_format);
    }
    let (w, h) = (info.width as f64, info.height as f64);
    // Smallest decode that still covers the target on the side that matters.
    let edge = if variant.crop() { w.min(h) } else { w.max(h) };
    let factor = (variant.size() as f64 / edge).min(1.0);
    dec.scale((w * factor).ceil() as u16, (h * factor).ceil() as u16)?;

    let pixels = dec.decode()?;
    let info = dec.info().ok_or_else(|| anyhow::anyhow!("no JPEG info"))?;
    let orientation = dec
        .exif_data()
        .and_then(Orientation::from_exif_chunk)
        .unwrap_or(Orientation::NoTransforms);
    let (w, h) = (info.width as u32, info.height as u32);
    let rgb = match info.pixel_format {
        jpeg_decoder::PixelFormat::RGB24 => RgbImage::from_raw(w, h, pixels),
        _ => RgbImage::from_raw(w, h, pixels.iter().flat_map(|&l| [l, l, l]).collect()),
    }
    .ok_or_else(|| anyhow::anyhow!("bad JPEG buffer size"))?;
    Ok((rgb, orientation))
}

/// Any format the `image` crate understands. Transparency is flattened
/// onto a neutral background since derivatives are JPEG.
fn decode_generic(src: &Path) -> anyhow::Result<(RgbImage, Orientation)> {
    let mut decoder = ImageReader::open(src)?.with_guessed_format()?.into_decoder()?;
    let orientation = decoder.orientation().unwrap_or(Orientation::NoTransforms);
    let img = DynamicImage::from_decoder(decoder)?;
    let rgb = if img.color().has_alpha() {
        let rgba = img.into_rgba8();
        let (w, h) = rgba.dimensions();
        let bg = [236u16, 236, 236];
        let mut out = RgbImage::new(w, h);
        for (o, p) in out.pixels_mut().zip(rgba.pixels()) {
            let a = p[3] as u16;
            for c in 0..3 {
                o[c] = ((p[c] as u16 * a + bg[c] * (255 - a) + 127) / 255) as u8;
            }
        }
        out
    } else {
        img.into_rgb8()
    };
    Ok((rgb, orientation))
}

/// HEIC/HEIF via libheif. libheif applies the file's rotation and mirroring
/// itself, so no further orientation fix-up is needed.
#[cfg(feature = "heic")]
fn decode_heif(src: &Path) -> anyhow::Result<(RgbImage, Orientation)> {
    use libheif_rs::{ColorSpace, HeifContext, RgbChroma};
    let ctx = HeifContext::read_from_file(
        src.to_str().ok_or_else(|| anyhow::anyhow!("non UTF-8 path"))?,
    )?;
    let handle = ctx.primary_image_handle()?;
    let image = heif_lib().decode(&handle, ColorSpace::Rgb(RgbChroma::Rgb), None)?;
    let plane = image
        .planes()
        .interleaved
        .ok_or_else(|| anyhow::anyhow!("HEIF decode produced no RGB plane"))?;
    let (w, h) = (plane.width, plane.height);
    let row = w as usize * 3;
    let mut buf = Vec::with_capacity(row * h as usize);
    for y in 0..h as usize {
        buf.extend_from_slice(&plane.data[y * plane.stride..y * plane.stride + row]);
    }
    let rgb = RgbImage::from_raw(w, h, buf).ok_or_else(|| anyhow::anyhow!("bad HEIF buffer"))?;
    Ok((rgb, Orientation::NoTransforms))
}

#[cfg(not(feature = "heic"))]
fn decode_heif(_src: &Path) -> anyhow::Result<(RgbImage, Orientation)> {
    anyhow::bail!("built without HEIC support")
}

/// libheif must be initialized once per process (it loads codec plugins).
#[cfg(feature = "heic")]
fn heif_lib() -> &'static libheif_rs::LibHeif {
    static LIB: std::sync::LazyLock<libheif_rs::LibHeif> =
        std::sync::LazyLock::new(libheif_rs::LibHeif::new);
    &LIB
}

/// Pixel dimensions as displayed (rotation applied), reading headers only.
pub fn dimensions(path: &Path) -> Option<(u32, u32)> {
    #[cfg(feature = "heic")]
    if crate::library::is_heif_path(path) {
        heif_lib();
        let ctx = libheif_rs::HeifContext::read_from_file(path.to_str()?).ok()?;
        let handle = ctx.primary_image_handle().ok()?;
        return Some((handle.width(), handle.height()));
    }
    let mut dec = ImageReader::open(path).ok()?.with_guessed_format().ok()?.into_decoder().ok()?;
    let (w, h) = dec.dimensions();
    use Orientation::*;
    match dec.orientation().ok()? {
        Rotate90 | Rotate270 | Rotate90FlipH | Rotate270FlipH => Some((h, w)),
        _ => Some((w, h)),
    }
}

fn resize(src: RgbImage, variant: Variant) -> anyhow::Result<RgbImage> {
    let (w, h) = src.dimensions();
    let target = variant.size();
    let (dw, dh) = if variant.crop() {
        let side = target.min(w).min(h);
        (side, side)
    } else {
        let scale = (target as f64 / w.max(h) as f64).min(1.0);
        (
            ((w as f64 * scale).round() as u32).max(1),
            ((h as f64 * scale).round() as u32).max(1),
        )
    };
    if (dw, dh) == (w, h) {
        return Ok(src);
    }

    let src_img = fr::images::Image::from_vec_u8(w, h, src.into_raw(), fr::PixelType::U8x3)?;
    let mut dst_img = fr::images::Image::new(dw, dh, fr::PixelType::U8x3);
    let mut options = fr::ResizeOptions::new()
        .resize_alg(fr::ResizeAlg::Convolution(fr::FilterType::Lanczos3));
    if variant.crop() {
        options = options.fit_into_destination(Some((0.5, 0.5)));
    }
    fr::Resizer::new().resize(&src_img, &mut dst_img, &options)?;
    RgbImage::from_raw(dw, dh, dst_img.into_vec())
        .ok_or_else(|| anyhow::anyhow!("resize produced a bad buffer"))
}
