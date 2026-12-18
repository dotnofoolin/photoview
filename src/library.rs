//! The photo library: everything photoview knows about photos comes from the
//! filesystem — file names, directory names, and basic file metadata.
//! There is no database.

use std::cmp::Ordering;
use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant, SystemTime};

use chrono::{DateTime, Local, NaiveDate, NaiveDateTime, NaiveTime, TimeZone};
use regex::Regex;

use crate::error::AppError;

/// File extensions photoview treats as photos (lower-case).
#[cfg(feature = "heic")]
pub const IMAGE_EXTS: &[&str] =
    &["jpg", "jpeg", "png", "gif", "webp", "bmp", "tif", "tiff", "heic", "heif", "hif"];
#[cfg(not(feature = "heic"))]
pub const IMAGE_EXTS: &[&str] = &["jpg", "jpeg", "png", "gif", "webp", "bmp", "tif", "tiff"];

const HEIF_EXTS: &[&str] = &["heic", "heif", "hif"];

pub fn is_heif_path(path: &Path) -> bool {
    path.extension()
        .is_some_and(|e| HEIF_EXTS.contains(&e.to_string_lossy().to_ascii_lowercase().as_str()))
}

/// How long a directory listing may be reused before re-reading the disk,
/// even if the directory's own mtime did not change.
const LISTING_TTL: Duration = Duration::from_secs(10);

/// Folders that NAS devices and operating systems create for their own use.
const SYSTEM_NAMES: &[&str] = &[
    // Synology
    "@eaDir", "@SynoResource", "@SynoEAStream", "@tmp", "@sharebin", "#recycle", "#snapshot",
    // QNAP
    "@Recycle", "@Recently-Snapshot", "@__thumb",
    // Windows
    "$RECYCLE.BIN", "System Volume Information",
    // macOS / misc
    "lost+found", "Network Trash Folder", "Temporary Items",
];

/// Names photoview never shows or serves: dotfiles and system folders.
pub fn is_hidden_name(name: &str) -> bool {
    name.starts_with('.') || SYSTEM_NAMES.iter().any(|s| s.eq_ignore_ascii_case(name))
}

pub fn is_image_name(name: &str) -> bool {
    extension(name).is_some_and(|e| IMAGE_EXTS.contains(&e.as_str()))
}

fn extension(name: &str) -> Option<String> {
    Path::new(name)
        .extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
}

#[derive(Debug, Clone)]
pub struct Entry {
    /// File or directory name.
    pub name: String,
    /// Path relative to the library root, `/`-separated, no leading slash.
    pub rel: String,
    pub is_dir: bool,
    pub size: u64,
    pub modified: SystemTime,
    /// The date the photo was taken if the file name carries one
    /// (e.g. `IMG_20240612_181502.jpg`), otherwise the modified time.
    pub date: DateTime<Local>,
    /// True when `date` came from the file name rather than the filesystem.
    pub date_from_name: bool,
    /// Upper-case format label, e.g. `JPEG`.
    pub format: String,
}

impl Entry {
    /// A short token that changes whenever the file changes. Used to version
    /// image URLs so browsers can cache them forever.
    pub fn version(&self) -> String {
        let nanos = self
            .modified
            .duration_since(SystemTime::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        format!("{:x}{:x}", nanos, self.size)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SortKey {
    Name,
    Date,
    Size,
    Type,
}

impl SortKey {
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "name" => Some(Self::Name),
            "date" => Some(Self::Date),
            "size" => Some(Self::Size),
            "type" => Some(Self::Type),
            _ => None,
        }
    }
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Name => "name",
            Self::Date => "date",
            Self::Size => "size",
            Self::Type => "type",
        }
    }
}

struct CachedListing {
    dir_mtime: SystemTime,
    read_at: Instant,
    entries: Arc<Vec<Entry>>,
}

pub struct Library {
    root: PathBuf,
    /// Directories to hide from browsing (e.g. a cache dir inside the root).
    hidden: Vec<PathBuf>,
    listings: Mutex<HashMap<PathBuf, CachedListing>>,
}

impl Library {
    pub fn new(root: &Path, hidden: Vec<PathBuf>) -> std::io::Result<Self> {
        Ok(Self {
            root: root.canonicalize()?,
            hidden: hidden
                .into_iter()
                .filter_map(|p| p.canonicalize().ok())
                .collect(),
            listings: Mutex::new(HashMap::new()),
        })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Map a URL path (relative to the library root) to an absolute path on
    /// disk, refusing anything that escapes the root or is hidden.
    ///
    /// This is the single choke point for "may this request see this path?".
    /// When authentication lands, per-user access rules belong here.
    pub fn resolve(&self, rel: &str) -> Result<PathBuf, AppError> {
        let mut path = self.root.clone();
        for comp in Path::new(rel.trim_matches('/')).components() {
            match comp {
                Component::Normal(c) => {
                    if is_hidden_name(&c.to_string_lossy()) {
                        return Err(AppError::NotFound);
                    }
                    path.push(c);
                }
                Component::CurDir => {}
                _ => return Err(AppError::NotFound),
            }
        }
        // Canonicalize to resolve symlinks, then re-check containment.
        let canon = path.canonicalize().map_err(|_| AppError::NotFound)?;
        if !canon.starts_with(&self.root) || self.hidden.iter().any(|h| canon.starts_with(h)) {
            return Err(AppError::NotFound);
        }
        Ok(canon)
    }

    /// Path of `abs` relative to the root, `/`-separated.
    pub fn rel_of(&self, abs: &Path) -> String {
        abs.strip_prefix(&self.root)
            .unwrap_or(Path::new(""))
            .components()
            .map(|c| c.as_os_str().to_string_lossy())
            .collect::<Vec<_>>()
            .join("/")
    }

    /// Build an [`Entry`] for a single file or directory.
    pub fn entry(&self, abs: &Path) -> Result<Entry, AppError> {
        let meta = std::fs::metadata(abs).map_err(|_| AppError::NotFound)?;
        let name = abs
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        Ok(make_entry(name, self.rel_of(abs), &meta))
    }

    /// List the photos and sub-directories in a directory, unsorted.
    /// Listings are cached briefly so pagination and photo-to-photo
    /// navigation don't re-read large directories on every request.
    pub fn list(&self, dir: &Path) -> Result<Arc<Vec<Entry>>, AppError> {
        let dir_mtime = std::fs::metadata(dir)
            .and_then(|m| m.modified())
            .map_err(|_| AppError::NotFound)?;
        if let Some(c) = self.listings.lock().unwrap().get(dir) {
            if c.dir_mtime == dir_mtime && c.read_at.elapsed() < LISTING_TTL {
                return Ok(c.entries.clone());
            }
        }

        let base_rel = self.rel_of(dir);
        let mut entries = Vec::new();
        for de in std::fs::read_dir(dir).map_err(|_| AppError::NotFound)? {
            let Ok(de) = de else { continue };
            let name = de.file_name().to_string_lossy().into_owned();
            if is_hidden_name(&name) {
                continue;
            }
            let path = de.path();
            // Follow symlinks for metadata; skip anything we can't stat.
            let Ok(meta) = std::fs::metadata(&path) else { continue };
            if meta.is_dir() {
                if self.hidden.iter().any(|h| path.canonicalize().is_ok_and(|p| p == *h)) {
                    continue;
                }
            } else if !(meta.is_file() && is_image_name(&name)) {
                continue;
            }
            let rel = if base_rel.is_empty() {
                name.clone()
            } else {
                format!("{base_rel}/{name}")
            };
            entries.push(make_entry(name, rel, &meta));
        }

        let entries = Arc::new(entries);
        let mut cache = self.listings.lock().unwrap();
        if cache.len() > 512 {
            cache.clear();
        }
        cache.insert(
            dir.to_path_buf(),
            CachedListing { dir_mtime, read_at: Instant::now(), entries: entries.clone() },
        );
        Ok(entries)
    }

}

fn make_entry(name: String, rel: String, meta: &std::fs::Metadata) -> Entry {
    let modified = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
    let (date, date_from_name) = match date_from_name(&name) {
        Some(d) => (d, true),
        None => (DateTime::<Local>::from(modified), false),
    };
    let format = if meta.is_dir() {
        "Folder".to_string()
    } else {
        match extension(&name).as_deref() {
            Some("jpg" | "jpeg") => "JPEG".to_string(),
            Some("tif" | "tiff") => "TIFF".to_string(),
            Some("heic" | "hif") => "HEIC".to_string(),
            Some(e) => e.to_ascii_uppercase(),
            None => String::new(),
        }
    };
    Entry {
        name,
        rel,
        is_dir: meta.is_dir(),
        size: if meta.is_dir() { 0 } else { meta.len() },
        modified,
        date,
        date_from_name,
        format,
    }
}

/// Extract a capture date from common camera/phone file-name patterns:
/// `IMG_20240612_181502.jpg`, `PXL_20240612_181502123.jpg`,
/// `2024-06-12 18.15.02.jpg`, `Screenshot 2024-06-12 at 18.15.02.png`,
/// `20240612.jpg`, ...
pub fn date_from_name(name: &str) -> Option<DateTime<Local>> {
    static RE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"(?:^|\D)((?:19|20)\d{2})[-_.]?(0[1-9]|1[0-2])[-_.]?(0[1-9]|[12]\d|3[01])(?:(?:[ T_-]|\sat\s)?([01]\d|2[0-3])[-_.:h]?([0-5]\d)[-_.:m]?([0-5]\d))?",
        )
        .unwrap()
    });
    let c = RE.captures(name)?;
    let num = |i: usize| c.get(i).and_then(|m| m.as_str().parse::<u32>().ok());
    let date = NaiveDate::from_ymd_opt(num(1)? as i32, num(2)?, num(3)?)?;
    let time = match (num(4), num(5), num(6)) {
        (Some(h), Some(m), Some(s)) => NaiveTime::from_hms_opt(h, m, s)?,
        _ => NaiveTime::MIN,
    };
    Local
        .from_local_datetime(&NaiveDateTime::new(date, time))
        .earliest()
}

/// Sort entries in place. Folders always come first.
pub fn sort_entries(entries: &mut [Entry], key: SortKey, desc: bool) {
    entries.sort_by(|a, b| {
        b.is_dir.cmp(&a.is_dir).then_with(|| {
            let ord = match key {
                SortKey::Name => natural_cmp(&a.name, &b.name),
                SortKey::Date => a.date.cmp(&b.date),
                SortKey::Size => a.size.cmp(&b.size),
                SortKey::Type => a.format.cmp(&b.format),
            }
            .then_with(|| natural_cmp(&a.name, &b.name));
            if desc { ord.reverse() } else { ord }
        })
    });
}

/// Case-insensitive "natural" ordering so `IMG_2` sorts before `IMG_10`.
pub fn natural_cmp(a: &str, b: &str) -> Ordering {
    let (mut a, mut b) = (a.chars().peekable(), b.chars().peekable());
    loop {
        match (a.peek().copied(), b.peek().copied()) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(x), Some(y)) if x.is_ascii_digit() && y.is_ascii_digit() => {
                let take = |it: &mut std::iter::Peekable<std::str::Chars>| {
                    let mut s = String::new();
                    while let Some(c) = it.peek().copied().filter(char::is_ascii_digit) {
                        s.push(c);
                        it.next();
                    }
                    s
                };
                let (na, nb) = (take(&mut a), take(&mut b));
                let (ta, tb) = (na.trim_start_matches('0'), nb.trim_start_matches('0'));
                let ord = ta.len().cmp(&tb.len()).then_with(|| ta.cmp(tb));
                if ord != Ordering::Equal {
                    return ord;
                }
            }
            (Some(x), Some(y)) => {
                let ord = x.to_lowercase().cmp(y.to_lowercase());
                if ord != Ordering::Equal {
                    return ord;
                }
                a.next();
                b.next();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{Datelike, Timelike};

    #[test]
    fn dates_from_names() {
        let d = date_from_name("IMG_20240612_181502.jpg").unwrap();
        assert_eq!((d.year(), d.month(), d.day(), d.hour(), d.minute()), (2024, 6, 12, 18, 15));
        let d = date_from_name("PXL_20231231_235959123.jpg").unwrap();
        assert_eq!((d.year(), d.second()), (2023, 59));
        let d = date_from_name("2022-01-05 09.08.07.png").unwrap();
        assert_eq!((d.day(), d.hour()), (5, 9));
        let d = date_from_name("Screenshot 2024-06-12 at 18.15.02.png").unwrap();
        assert_eq!(d.hour(), 18);
        assert!(date_from_name("really_big_moon.jpg").is_none());
        assert!(date_from_name("IMG_1234.jpg").is_none());
        assert!(date_from_name("20241399.jpg").is_none());
    }

    #[test]
    fn hides_system_folders() {
        for n in [".DS_Store", "@eaDir", "#recycle", "#snapshot", "$RECYCLE.BIN", "@EADIR"] {
            assert!(is_hidden_name(n), "{n}");
        }
        for n in ["2026 Summer", "#1 trip", "@home", "IMG_1.jpg"] {
            assert!(!is_hidden_name(n), "{n}");
        }
    }

    #[test]
    fn natural_ordering() {
        let mut v = vec!["IMG_10.jpg", "img_2.jpg", "IMG_1.jpg"];
        v.sort_by(|a, b| natural_cmp(a, b));
        assert_eq!(v, ["IMG_1.jpg", "img_2.jpg", "IMG_10.jpg"]);
    }
}
