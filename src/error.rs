use axum::http::StatusCode;
use axum::response::{Html, IntoResponse, Response};

#[derive(Debug)]
pub enum AppError {
    NotFound,
    Internal(anyhow::Error),
}

impl<E: Into<anyhow::Error>> From<E> for AppError {
    fn from(e: E) -> Self {
        AppError::Internal(e.into())
    }
}

impl IntoResponse for AppError {
    fn into_response(self) -> Response {
        let (status, msg) = match self {
            AppError::NotFound => (StatusCode::NOT_FOUND, "Not found"),
            AppError::Internal(e) => {
                tracing::warn!("internal error: {e:#}");
                (StatusCode::INTERNAL_SERVER_ERROR, "Something went wrong")
            }
        };
        let base = crate::web::base();
        let body = format!(
            "<!doctype html><meta charset=utf-8><title>{msg}</title>\
             <link rel=stylesheet href={base}/static/app.css>\
             <main class=error><h1>{msg}</h1><p><a href={base}/>Back to photos</a></p></main>"
        );
        (status, Html(body)).into_response()
    }
}
