# photoview

A fast, database-free web photo viewer. Point it at a folder; it serves a
Finder-style list view and an iPhone-Photos-style thumbnail grid, with
thumbnails and previews generated on the fly.

- **No database.** Everything comes from the filesystem: folder structure,
  file names, sizes, and modified times. Capture dates are parsed from
  file names when present (`IMG_20240612_181502.jpg`, `PXL_…`,
  `2024-06-12 18.15.02.jpg`, `Screenshot 2024-06-12 at …`), otherwise the
  modified time is used.
- **Rust backend** (axum + tokio). Thumbnails (360 px square) and previews
  (2048 px) are generated at request time and cached on disk.
- **HTML + htmx frontend.** Server-rendered pages, boosted navigation,
  infinite scroll. No build step and no CSS framework: one small CSS file and
  one small JS file.

## Run it

HEIC support (iPhone photos) needs the system libheif, version 1.19 or newer:

```bash
brew install libheif          # macOS
```

On Debian 13 / Ubuntu 25.04+, run `apt install libheif-dev`. To build
without HEIC support, use `cargo build --no-default-features`.

```bash
cargo run --release
```

Then open http://127.0.0.1:3000. By default it serves `./Photos` and caches
derivatives in `./.cache`.

| Variable            | Default                          | Meaning                                     |
| ------------------- | -------------------------------- | ------------------------------------------- |
| `PHOTOVIEW_ROOT`    | `Photos`                         | Library root                                |
| `PHOTOVIEW_CACHE`   | `.cache`                         | Thumbnail/preview cache (safe to delete)    |
| `PHOTOVIEW_BIND`    | `127.0.0.1:3000`                 | Listen address                              |
| `PHOTOVIEW_WORKERS` | CPU count                        | Max concurrent image-processing jobs        |
| `RUST_LOG`          | `photoview=info,tower_http=info` | Log filter (`photoview=debug` shows timing) |

## Using it

- **List / grid**: toggle in the top-right. View and sort choices are kept in
  a cookie, so they carry across folders and visits.
- **Sort**: click a column header in the list (click again to reverse), or
  use Name / Date / Size in the grid. Sorting the grid by date groups photos
  by month.
- **Grid size**: the slider sets the thumbnail size, saved per browser.
- **Viewer**: ← / → (or swipe) for previous/next, Esc to go back to the
  folder at the same scroll position, D to download the original.
  Neighbouring photos are preloaded.

## Routes

| Route                         | What                                                |
| ----------------------------- | --------------------------------------------------- |
| `/`, `/browse/{path}`         | Folder (list or grid)                               |
| `/view/{path}`                | Photo viewer                                        |
| `/thumb/{path}?v=…`           | 360 px square JPEG thumbnail                        |
| `/preview/{path}?v=…`         | JPEG preview, 2048 px on the long edge              |
| `/original/{path}[?download]` | Untouched original (supports Range requests)        |
| `/healthz`                    | Liveness check                                      |

`v` is a version token made from the file's mtime and size. Versioned image
URLs are served with `Cache-Control: immutable`, so the browser never
re-fetches a thumbnail until the file changes.

## Performance

- **JPEG DCT scaling.** JPEGs decode at 1/2, 1/4 or 1/8 scale straight from
  the compressed data, so a 33 MP photo becomes a thumbnail in about 50 ms
  and a preview in about 120 ms (Apple Silicon, release build). Cached hits
  take under 1 ms.
- **SIMD resizing** with `fast_image_resize` (Lanczos3).
- **Single-flight generation.** Concurrent requests for the same image share
  one job, and a semaphore caps total CPU work so browsing stays responsive.
- **Disk cache** keyed by path, size, mtime and variant. Changed files get
  new derivatives automatically. The cache can be deleted at any time.
- **Short-lived listing cache**, so pagination and next/previous don't
  re-read large folders.
- EXIF orientation is honoured. Transparent PNG/WebP/GIF images are flattened
  onto a light-gray background.

Supported formats: JPEG, HEIC/HEIF, PNG, GIF (first frame), WebP, BMP, TIFF.
HEIC files are decoded by libheif, which applies their rotation itself. A
full HEIC decode is slower than the reduced-resolution JPEG decode (about
0.1–0.3 s per photo), but it happens only once per file because the result is
cached. Browsers can't display HEIC themselves, so only the generated JPEG
thumbnails and previews are shown. **Download** still gives you the original
`.heic`.

## Deploy with Docker

```bash
docker compose up -d --build
```

This mounts `./Photos` read-only at `/photos` and keeps the cache in a named
volume. The image is based on Debian trixie (for libheif 1.19), is about
110 MB including the HEIC codecs, and runs as a non-root user.
To use the image directly:

```bash
docker build -t photoview .
docker run -p 3000:3000 -v /path/to/photos:/photos:ro -v photoview-cache:/cache photoview
```

## Authentication (not yet built)

The code is set up for authentication to be added later:

- Every request that touches the library goes through `Library::resolve`
  ([src/library.rs](src/library.rs)), which already blocks path traversal,
  hidden files and the cache directory. Per-user rules, such as "this user
  may only see these folders", belong there.
- [src/web.rs](src/web.rs) marks where an auth middleware layer goes in
  `router()`.
- The cache is keyed by file, not by user. That's safe because the access
  check runs before anything is served.

The simplest option is to put photoview behind an authenticating proxy, such
as Tailscale, Cloudflare Access, oauth2-proxy or Caddy with `basic_auth`.
For built-in logins, the natural fit is a session-cookie middleware (for
example `tower-sessions` with argon2-hashed passwords in a config file, which
still needs no database).

## Layout

```
src/main.rs      config + startup
src/library.rs   path resolution, listing, filename dates, sorting
src/imaging.rs   decode → resize → encode pipeline and disk cache
src/web.rs       routes, view models, preferences
src/error.rs     error → HTTP response
templates/       askama templates (compiled into the binary)
static/          app.css, app.js, htmx (embedded into the binary)
```
