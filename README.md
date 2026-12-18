# photoview

A fast, database-free web photo viewer. Point it at a folder; it serves a
Finder-style list view and an iPhone-Photos-style thumbnail grid, with
thumbnails and previews generated on the fly.

- **No database.** Everything comes from the filesystem: folder structure,
  file names, sizes, and modified times. Capture dates are parsed from
  file names when present (`IMG_20240612_181502.jpg`, `PXL_…`,
  `2024-06-12 18.15.02.jpg`, `Screenshot 2024-06-12 at …`), otherwise the
  modified time is used. Dotfiles and system folders that NAS devices and
  operating systems create are hidden, for example Synology's `@eaDir`,
  `#recycle` and `#snapshot`, `$RECYCLE.BIN` and `lost+found`.
- **Rust backend** (axum + tokio). Thumbnails (360 px square) and previews
  (2048 px) are generated at request time and cached on disk.
- **HTML + htmx frontend.** Server-rendered pages, boosted navigation,
  infinite scroll. No build step and no CSS framework: one small CSS file and
  one small JS file.

| Folders | List view | Grid view | Viewer |
| :-----: | :-------: | :-------: | :----: |
| <img src="screenshots/1-home.png" width="200" alt="Folder list on a phone"> | <img src="screenshots/2-list.png" width="200" alt="List view with thumbnails, names and dates"> | <img src="screenshots/3-grid.png" width="200" alt="Thumbnail grid view"> | <img src="screenshots/4-view.png" width="200" alt="Full-screen photo viewer"> |

## Run it

HEIC support (iPhone photos) needs the system libheif, version 1.17 or newer:

```bash
brew install libheif          # macOS
```

On Ubuntu 24.04+ or Debian 13, run `sudo apt install libheif-dev`. To build
without HEIC support, use `cargo build --no-default-features`.

```bash
cargo run --release -- /path/to/photos
```

Then open http://127.0.0.1:3000. With no directory given, it serves
`./Photos` and caches derivatives in `./.cache`.

| Option              | Environment variable | Default          | Meaning                                  |
| ------------------- | -------------------- | ---------------- | ---------------------------------------- |
| `PHOTOS_DIR`        | `PHOTOVIEW_ROOT`     | `./Photos`       | Library root                             |
| `-b`, `--bind`      | `PHOTOVIEW_BIND`     | `127.0.0.1:3000` | Listen address (`0.0.0.0:3000` for LAN)  |
| `-c`, `--cache`     | `PHOTOVIEW_CACHE`    | `./.cache`       | Thumbnail/preview cache (safe to delete) |
| `-w`, `--workers`   | `PHOTOVIEW_WORKERS`  | CPU count        | Max concurrent image-processing jobs     |
| `--base-path`       | `PHOTOVIEW_BASE_PATH`| none             | URL prefix, e.g. `/photoview` (see below)|

Command-line options override environment variables. `RUST_LOG` sets the log
filter: the default is `photoview=info,tower_http=info`, and
`photoview=debug` also shows image-processing times. Run
`photoview --help` for the full list.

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

## Deploy to an Ubuntu server (binary + systemd)

There's no need for Docker on the server: photoview is a single binary. The
only runtime dependency is libheif, for HEIC files. The `deploy/` folder has
everything used below.

**1. Build the binary on your Mac.** It has to be built for Linux, and
against Ubuntu 24.04's libraries, so the build runs inside an Ubuntu
container:

```bash
deploy/build-ubuntu.sh            # x86_64 server  -> dist/linux-amd64/photoview
deploy/build-ubuntu.sh arm64      # ARM server     -> dist/linux-arm64/photoview
```

Check the server's architecture with `uname -m`: `x86_64` means amd64 and
`aarch64` means arm64. Building for x86_64 on Apple Silicon runs under
emulation, so it is slow the first time. Later builds reuse the
dependency cache.

**2. Copy it and the config files to the server:**

```bash
scp dist/linux-amd64/photoview deploy/photoview.service deploy/Caddyfile you@server:/tmp/
```

**3. On the server, install and start it:**

```bash
sudo apt install libheif1 libheif-plugin-libde265      # HEIC decoding
sudo install -m 755 /tmp/photoview /usr/local/bin/photoview
sudo useradd --system --no-create-home --shell /usr/sbin/nologin photoview
# Edit the /mnt/photos paths in the unit file to match your mount point first.
sudo cp /tmp/photoview.service /etc/systemd/system/
sudo systemctl daemon-reload
sudo systemctl enable --now photoview
systemctl status photoview          # logs: journalctl -u photoview -f
```

The service:

- runs as the unprivileged `photoview` user, with the whole filesystem
  read-only except `/var/cache/photoview`;
- waits for the network drive to be mounted (`RequiresMountsFor=`);
- restarts if it crashes;
- keeps its cache on the server's local disk, which matters because reading
  thumbnails back over a network share would be much slower.

**The network drive must be readable by the `photoview` user.**

- **SMB/CIFS:** the mount options in `/etc/fstab` decide this, for example
  `uid=photoview,gid=photoview` or `file_mode=0644,dir_mode=0755`.
- **NFS:** the NAS checks numeric user and group IDs, and it doesn't
  recognize the `photoview` user's ID. Either run the service as a user the
  NAS accepts (set `User=`/`Group=` in the unit), or map client users on the
  NAS side, such as Synology's NFS rule "Squash: Map all users to admin".
  The mapping option gives every user on the server that level of access to
  the share.

Check access with:

```bash
sudo -u photoview ls /mnt/photos
```

**Updating:** copy a new binary over the old one, then run
`sudo systemctl restart photoview`.

### Exposing it on your network

photoview listens on `127.0.0.1:3000` (localhost only), and
[Caddy](https://caddyserver.com) serves it to the network on port 80 at
`http://<server-name-or-ip>/photoview/`:

```bash
sudo apt install caddy
sudo cp /tmp/Caddyfile /etc/caddy/Caddyfile
sudo systemctl reload caddy
sudo ufw allow 80/tcp                # if ufw is enabled
```

Everyone on the LAN can then open `http://<server-name-or-ip>/photoview/`.

**The `/photoview` prefix** comes from two settings that must match:
`--base-path /photoview` in `photoview.service`, so the links photoview
generates include the prefix, and the `/photoview` matcher in the Caddyfile.
Caddy passes the path through unchanged (`handle`, not `handle_path`). To
serve at the site root instead, drop `--base-path` and use the plain
`reverse_proxy` block at the bottom of the Caddyfile.

Caddy is used rather than nginx because the configuration is a few lines,
it can require a password today (see the commented `basic_auth` block in
the Caddyfile), and it gets HTTPS certificates automatically if you later
point a real domain at the server. nginx would also work:
`location /photoview/ { proxy_pass http://127.0.0.1:3000; }` (no trailing
slash after the port, so the prefix is kept) is all photoview needs.

Ubuntu 24.04's own Caddy package is 2.6, which spells the directive
`basicauth`. Caddy's
[official apt repository](https://caddyserver.com/docs/install#debian-ubuntu-raspbian)
has current releases, which use `basic_auth`.

**Without a proxy:** change the unit to `--bind 0.0.0.0:3000` and allow port
3000 through the firewall. People then visit `http://<server>:3000/photoview/`,
or `http://<server>:3000/` without `--base-path`. This works fine; you just
don't get port 80 or a password.

## Deploy with Docker

```bash
docker compose up -d --build
```

This mounts `./Photos` read-only at `/photos` and keeps the cache in a named
volume. To serve a network drive instead, change the volume to
`/mnt/photos:/photos:ro`. The image is based on Debian trixie, is about
110 MB including the HEIC codecs, and runs as a non-root user. To use the
image directly:

```bash
docker build -t photoview .
docker run -p 3000:3000 -v /mnt/photos:/photos:ro -v photoview-cache:/cache photoview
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
src/main.rs      command-line/env config + startup
src/library.rs   path resolution, listing, filename dates, sorting
src/imaging.rs   decode → resize → encode pipeline and disk cache
src/web.rs       routes, view models, preferences
src/error.rs     error → HTTP response
templates/       askama templates (compiled into the binary)
static/          app.css, app.js, htmx (embedded into the binary)
deploy/          Ubuntu build script, systemd unit, Caddyfile
```
