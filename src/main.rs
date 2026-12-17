//! photoview — a fast, database-free web photo viewer.
//!
//! Configuration (environment variables):
//!   PHOTOVIEW_ROOT     photo library root          (default: ./Photos)
//!   PHOTOVIEW_CACHE    thumbnail/preview cache dir (default: ./.cache)
//!   PHOTOVIEW_BIND     listen address              (default: 127.0.0.1:3000)
//!   PHOTOVIEW_WORKERS  max concurrent image jobs   (default: CPU count)
//!   RUST_LOG           log filter                  (default: photoview=info,tower_http=info)

mod error;
mod imaging;
mod library;
mod web;

use std::path::PathBuf;
use std::sync::Arc;

use tracing_subscriber::EnvFilter;

fn env_or(key: &str, default: &str) -> String {
    std::env::var(key).unwrap_or_else(|_| default.to_string())
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| EnvFilter::new("photoview=info,tower_http=info")),
        )
        .init();

    let root = PathBuf::from(env_or("PHOTOVIEW_ROOT", "Photos"));
    let cache = PathBuf::from(env_or("PHOTOVIEW_CACHE", ".cache"));
    let bind = env_or("PHOTOVIEW_BIND", "127.0.0.1:3000");
    let workers = std::env::var("PHOTOVIEW_WORKERS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or_else(|| std::thread::available_parallelism().map_or(4, |n| n.get()));

    let imaging = imaging::Imaging::new(cache.clone(), workers)?;
    let library = library::Library::new(&root, vec![cache.clone()]).map_err(|e| {
        anyhow::anyhow!("photo root {} is not readable: {e}", root.display())
    })?;
    tracing::info!(
        root = %library.root().display(),
        cache = %cache.display(),
        workers,
        "photoview listening on http://{bind}"
    );

    let app = web::router(Arc::new(web::AppState { library, imaging }));
    let listener = tokio::net::TcpListener::bind(&bind).await?;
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
