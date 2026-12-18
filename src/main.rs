//! photoview — a fast, database-free web photo viewer.

mod error;
mod imaging;
mod library;
mod web;

use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{Context, bail};
use tracing_subscriber::EnvFilter;

const USAGE: &str = "\
photoview — a fast, database-free web photo viewer

Usage: photoview [OPTIONS] [PHOTOS_DIR]

Arguments:
  [PHOTOS_DIR]           Photo library root            [env: PHOTOVIEW_ROOT]    [default: ./Photos]

Options:
  -b, --bind <ADDR>      Address to listen on          [env: PHOTOVIEW_BIND]    [default: 127.0.0.1:3000]
  -c, --cache <DIR>      Thumbnail/preview cache       [env: PHOTOVIEW_CACHE]   [default: ./.cache]
  -w, --workers <N>      Max concurrent image jobs     [env: PHOTOVIEW_WORKERS] [default: CPU count]
      --base-path <PATH> URL prefix, e.g. /photoview   [env: PHOTOVIEW_BASE_PATH] [default: none]
  -h, --help             Print help
  -V, --version          Print version

Command-line options override environment variables.
Logging is controlled by RUST_LOG (default: photoview=info,tower_http=info).

Example:
  photoview /mnt/photos --bind 0.0.0.0:3000 --cache /var/cache/photoview

  Behind a reverse proxy at http://server/photoview/:
  photoview /mnt/photos --base-path /photoview
";

struct Config {
    root: PathBuf,
    cache: PathBuf,
    bind: String,
    workers: usize,
    base_path: String,
}

impl Config {
    /// Defaults, then environment variables, then command-line arguments.
    fn load() -> anyhow::Result<Config> {
        let env = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
        let mut root = env("PHOTOVIEW_ROOT").unwrap_or_else(|| "Photos".into());
        let mut cache = env("PHOTOVIEW_CACHE").unwrap_or_else(|| ".cache".into());
        let mut bind = env("PHOTOVIEW_BIND").unwrap_or_else(|| "127.0.0.1:3000".into());
        let mut workers = env("PHOTOVIEW_WORKERS");
        let mut base_path = env("PHOTOVIEW_BASE_PATH").unwrap_or_default();

        let mut args = std::env::args().skip(1);
        let mut positional = Vec::new();
        while let Some(arg) = args.next() {
            // Accept both `--bind ADDR` and `--bind=ADDR`.
            let (flag, inline) = match arg.split_once('=') {
                Some((f, v)) if f.starts_with("--") => (f.to_string(), Some(v.to_string())),
                _ => (arg.clone(), None),
            };
            let mut value = || -> anyhow::Result<String> {
                match inline.clone() {
                    Some(v) => Ok(v),
                    None => args.next().with_context(|| format!("{flag} needs a value")),
                }
            };
            match flag.as_str() {
                "-h" | "--help" => {
                    print!("{USAGE}");
                    std::process::exit(0);
                }
                "-V" | "--version" => {
                    println!("photoview {}", env!("CARGO_PKG_VERSION"));
                    std::process::exit(0);
                }
                "-b" | "--bind" => bind = value()?,
                "-c" | "--cache" => cache = value()?,
                "-w" | "--workers" => workers = Some(value()?),
                "--base-path" => base_path = value()?,
                f if f.starts_with('-') && f.len() > 1 => {
                    bail!("unknown option {f}\n\n{USAGE}")
                }
                _ => positional.push(arg),
            }
        }
        match positional.as_slice() {
            [] => {}
            [dir] => root = dir.clone(),
            _ => bail!("expected at most one PHOTOS_DIR\n\n{USAGE}"),
        }

        let workers = match workers {
            Some(w) => w.parse().with_context(|| format!("invalid worker count {w:?}"))?,
            None => std::thread::available_parallelism().map_or(4, |n| n.get()),
        };
        let base_path = web::normalize_base_path(&base_path).map_err(anyhow::Error::msg)?;
        Ok(Config { root: root.into(), cache: cache.into(), bind, workers, base_path })
    }
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let cfg = Config::load()?;
    tracing_subscriber::fmt()
        // Colors only on a terminal, not in journald or `docker logs`.
        .with_ansi(std::io::IsTerminal::is_terminal(&std::io::stdout()))
        .with_env_filter(
            EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| EnvFilter::new("photoview=info,tower_http=info")),
        )
        .init();

    if !cfg.root.is_dir() {
        bail!("photo directory {} does not exist or is not a directory", cfg.root.display());
    }
    let imaging = imaging::Imaging::new(cfg.cache.clone(), cfg.workers)
        .with_context(|| format!("cannot create cache directory {}", cfg.cache.display()))?;
    let library = library::Library::new(&cfg.root, vec![cfg.cache.clone()])
        .with_context(|| format!("photo directory {} is not readable", cfg.root.display()))?;
    let listener = tokio::net::TcpListener::bind(&cfg.bind)
        .await
        .with_context(|| format!("cannot listen on {}", cfg.bind))?;
    tracing::info!(
        root = %library.root().display(),
        cache = %cfg.cache.display(),
        workers = cfg.workers,
        "photoview {} listening on http://{}{}/",
        env!("CARGO_PKG_VERSION"),
        cfg.bind,
        cfg.base_path
    );

    let app = web::router(Arc::new(web::AppState { library, imaging }), cfg.base_path);
    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await?;
    Ok(())
}

async fn shutdown_signal() {
    let ctrl_c = async { tokio::signal::ctrl_c().await.ok() };
    #[cfg(unix)]
    let term = async {
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            .expect("install SIGTERM handler")
            .recv()
            .await
    };
    #[cfg(not(unix))]
    let term = std::future::pending::<()>();
    tokio::select! {
        _ = ctrl_c => {},
        _ = term => {},
    }
}
