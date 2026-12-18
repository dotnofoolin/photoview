//! HTTP routes, view models, and templates.

use std::sync::{Arc, LazyLock, OnceLock};

use askama::Template;
use axum::body::Body;
use axum::extract::{Path, Query, Request, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::routing::get;
use axum::Router;
use percent_encoding::{AsciiSet, CONTROLS, utf8_percent_encode};
use serde::Deserialize;
use tower::ServiceExt;
use tower_http::compression::CompressionLayer;
use tower_http::services::ServeFile;
use tower_http::trace::{DefaultMakeSpan, DefaultOnResponse, TraceLayer};

use crate::error::AppError;
use crate::imaging::{Imaging, Variant};
use crate::library::{Entry, Library, SortKey, is_image_name, sort_entries};

/// Items per page; further pages load as you scroll.
const PAGE_SIZE: usize = 200;
const PREFS_COOKIE: &str = "pv";

pub struct AppState {
    pub library: Library,
    pub imaging: Imaging,
}

type St = State<Arc<AppState>>;

/// `base_path` is the URL prefix photoview is served under: empty for the
/// site root, or e.g. `/photoview` behind a reverse proxy (see
/// [`normalize_base_path`]). Every route and generated URL carries it.
pub fn router(state: Arc<AppState>, base_path: String) -> Router {
    BASE.set(base_path).expect("router() is called once");
    let b = base();
    let mut app = Router::new()
        .route(&format!("{b}/"), get(browse_root))
        .route(&format!("{b}/browse/{{*path}}"), get(browse))
        .route(&format!("{b}/view/{{*path}}"), get(view))
        .route(&format!("{b}/thumb/{{*path}}"), get(thumb))
        .route(&format!("{b}/preview/{{*path}}"), get(preview))
        .route(&format!("{b}/original/{{*path}}"), get(original))
        .route(&format!("{b}/static/{{file}}"), get(static_file))
        .route(&format!("{b}/healthz"), get(|| async { "ok" }));
    if !b.is_empty() {
        // `/photoview` and `/` both lead to the library root, `/photoview/`.
        let to_root = || async { Redirect::permanent(&format!("{}/", base())) };
        app = app.route(b, get(to_root)).route("/", get(to_root));
    }
    app
        // Authentication goes here later: a `.route_layer(...)` that checks a
        // session cookie (or trusts a reverse proxy's identity header) and
        // redirects to /login. Per-path permissions belong in
        // `Library::resolve`, which every route already goes through.
        .layer(CompressionLayer::new())
        .layer(
            TraceLayer::new_for_http()
                .make_span_with(DefaultMakeSpan::new().level(tracing::Level::INFO))
                .on_response(DefaultOnResponse::new().level(tracing::Level::INFO)),
        )
        .with_state(state)
}

// ---------------------------------------------------------------- URLs ----

/// Characters escaped in a single path segment.
const SEGMENT: &AsciiSet = &CONTROLS
    .add(b' ').add(b'"').add(b'#').add(b'%').add(b'/').add(b'<').add(b'>')
    .add(b'?').add(b'`').add(b'{').add(b'}').add(b'\\').add(b'^').add(b'|')
    .add(b'[').add(b']').add(b'+');

fn enc(rel: &str) -> String {
    rel.split('/')
        .map(|s| utf8_percent_encode(s, SEGMENT).to_string())
        .collect::<Vec<_>>()
        .join("/")
}

static BASE: OnceLock<String> = OnceLock::new();

/// The URL prefix photoview is served under: `""` or e.g. `"/photoview"`.
pub fn base() -> &'static str {
    BASE.get().map_or("", String::as_str)
}

/// Turn user input like `photoview`, `/photoview/` or `/` into `/photoview`
/// or `""`.
pub fn normalize_base_path(input: &str) -> Result<String, String> {
    let trimmed = input.trim().trim_matches('/');
    if trimmed.is_empty() {
        return Ok(String::new());
    }
    let ok = |c: char| c.is_ascii_alphanumeric() || "-._~/".contains(c);
    if !trimmed.chars().all(ok) || trimmed.contains("//") {
        return Err(format!(
            "invalid base path {input:?}: use letters, digits, '-', '.', '_', '~' and '/'"
        ));
    }
    Ok(format!("/{trimmed}"))
}

fn dir_url(rel: &str) -> String {
    if rel.is_empty() { format!("{}/", base()) } else { format!("{}/browse/{}", base(), enc(rel)) }
}

fn view_url(rel: &str) -> String {
    format!("{}/view/{}", base(), enc(rel))
}

fn parent_rel(rel: &str) -> &str {
    rel.rsplit_once('/').map(|(p, _)| p).unwrap_or("")
}

fn thumb_url(e: &Entry) -> String {
    format!("{}/thumb/{}?v={}", base(), enc(&e.rel), e.version())
}

fn preview_url(e: &Entry) -> String {
    format!("{}/preview/{}?v={}", base(), enc(&e.rel), e.version())
}

/// Hash of the embedded static assets, used to version their URLs.
pub fn asset_v() -> &'static str {
    static V: LazyLock<String> = LazyLock::new(|| {
        let mut h = blake3::Hasher::new();
        for (_, body, _) in ASSETS {
            h.update(body.as_bytes());
        }
        h.finalize().to_hex()[..10].to_string()
    });
    &V
}

// --------------------------------------------------------- Preferences ----

#[derive(Clone, Copy, PartialEq)]
enum ViewMode {
    List,
    Grid,
}

#[derive(Clone, Copy)]
struct Prefs {
    view: ViewMode,
    sort: SortKey,
    desc: bool,
}

impl Default for Prefs {
    fn default() -> Self {
        Prefs { view: ViewMode::List, sort: SortKey::Name, desc: false }
    }
}

impl Prefs {
    fn encode(self) -> String {
        format!(
            "{}.{}.{}",
            if self.view == ViewMode::Grid { "grid" } else { "list" },
            self.sort.as_str(),
            if self.desc { "desc" } else { "asc" }
        )
    }

    fn apply(&mut self, view: Option<&str>, sort: Option<&str>, order: Option<&str>) {
        match view {
            Some("grid") => self.view = ViewMode::Grid,
            Some("list") => self.view = ViewMode::List,
            _ => {}
        }
        if let Some(k) = sort.and_then(SortKey::parse) {
            self.sort = k;
        }
        match order {
            Some("asc") => self.desc = false,
            Some("desc") => self.desc = true,
            _ => {}
        }
    }

    /// Preferences live in a cookie so they stick across folders and visits;
    /// query parameters override (and update) them.
    fn resolve(headers: &HeaderMap, q: &BrowseQuery) -> (Prefs, bool) {
        let mut p = Prefs::default();
        if let Some(saved) = cookie(headers, PREFS_COOKIE) {
            let mut parts = saved.split('.');
            p.apply(parts.next(), parts.next(), parts.next());
        }
        let before = p.encode();
        p.apply(q.view.as_deref(), q.sort.as_deref(), q.order.as_deref());
        let changed = p.encode() != before;
        (p, changed)
    }

    fn set_cookie(self) -> HeaderValue {
        HeaderValue::from_str(&format!(
            "{PREFS_COOKIE}={}; Path={}; Max-Age=31536000; SameSite=Lax",
            self.encode(),
            if base().is_empty() { "/" } else { base() }
        ))
        .unwrap()
    }
}

fn cookie<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .find_map(|kv| kv.trim().strip_prefix(name)?.strip_prefix('='))
}

// ---------------------------------------------------------- Formatting ----

fn human_size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut v = bytes as f64;
    let mut i = 0;
    while v >= 1000.0 && i < UNITS.len() - 1 {
        v /= 1000.0;
        i += 1;
    }
    if i == 0 { format!("{bytes} B") } else if v < 10.0 { format!("{v:.1} {}", UNITS[i]) } else { format!("{v:.0} {}", UNITS[i]) }
}

fn human_date(e: &Entry) -> String {
    e.date.format("%b %-d, %Y %-I:%M %p").to_string()
}

// --------------------------------------------------------- View models ----

pub struct Crumb {
    pub name: String,
    pub href: String,
}

pub struct ItemView {
    pub name: String,
    pub href: String,
    pub thumb: String,
    pub is_dir: bool,
    pub date: String,
    /// Date without the time, for narrow screens.
    pub short_date: String,
    pub date_title: &'static str,
    pub size: String,
    pub format: String,
    /// Month heading to show before this item (grid view, sorted by date).
    pub group: Option<String>,
}

impl ItemView {
    fn new(e: &Entry) -> Self {
        ItemView {
            name: e.name.clone(),
            href: if e.is_dir { dir_url(&e.rel) } else { view_url(&e.rel) },
            thumb: if e.is_dir { String::new() } else { thumb_url(e) },
            is_dir: e.is_dir,
            date: human_date(e),
            short_date: e.date.format("%b %-d, %Y").to_string(),
            date_title: if e.date_from_name { "Date from file name" } else { "Date modified" },
            size: if e.is_dir { "—".into() } else { human_size(e.size) },
            format: e.format.clone(),
            group: None,
        }
    }
}

pub struct DirView {
    pub title: String,
    pub crumbs: Vec<Crumb>,
    pub dir_url: String,
    pub grid: bool,
    pub sort: &'static str,
    pub desc: bool,
    pub summary: String,
    pub items: Vec<ItemView>,
    pub next_url: Option<String>,
}

impl DirView {
    pub fn view_href(&self, view: &str) -> String {
        format!("{}?view={view}", self.dir_url)
    }
    /// Clicking the active sort column flips the order.
    pub fn sort_href(&self, key: &str) -> String {
        let order = if key == self.sort {
            if self.desc { "asc" } else { "desc" }
        } else if key == "name" || key == "type" {
            "asc"
        } else {
            "desc"
        };
        format!("{}?sort={key}&order={order}", self.dir_url)
    }
    pub fn sort_mark(&self, key: &str) -> &'static str {
        match (key == self.sort, self.desc) {
            (false, _) => "",
            (true, false) => "↑",
            (true, true) => "↓",
        }
    }
}

#[derive(Template)]
#[template(path = "browse.html")]
struct BrowsePage {
    v: DirView,
}

#[derive(Template)]
#[template(path = "items.html")]
struct ItemsPartial {
    v: DirView,
}

#[derive(Template)]
#[template(path = "viewer.html")]
struct ViewerPage {
    name: String,
    folder_url: String,
    preview: String,
    original: String,
    download: String,
    meta: Vec<String>,
    position: String,
    prev: Option<String>,
    next: Option<String>,
    preload: String,
}

fn render(t: &impl Template) -> Result<Html<String>, AppError> {
    Ok(Html(t.render()?))
}

// ------------------------------------------------------------ Handlers ----

#[derive(Deserialize, Default)]
struct BrowseQuery {
    view: Option<String>,
    sort: Option<String>,
    order: Option<String>,
    page: Option<usize>,
}

async fn browse_root(st: St, q: Query<BrowseQuery>, headers: HeaderMap) -> Result<Response, AppError> {
    browse_dir(st, String::new(), q.0, headers).await
}

async fn browse(st: St, Path(rel): Path<String>, q: Query<BrowseQuery>, headers: HeaderMap) -> Result<Response, AppError> {
    browse_dir(st, rel, q.0, headers).await
}

async fn browse_dir(State(st): St, rel: String, q: BrowseQuery, headers: HeaderMap) -> Result<Response, AppError> {
    let abs = st.library.resolve(&rel)?;
    let rel = st.library.rel_of(&abs);
    if !abs.is_dir() {
        return Ok(Redirect::to(&view_url(&rel)).into_response());
    }
    let (prefs, prefs_changed) = Prefs::resolve(&headers, &q);

    let lib = st.clone();
    let listing = tokio::task::spawn_blocking(move || lib.library.list(&abs)).await??;
    let mut entries = listing.as_ref().clone();
    sort_entries(&mut entries, prefs.sort, prefs.desc);

    // htmx infinite-scroll requests get just the next page of items.
    let is_htmx = headers.contains_key("hx-request")
        && !headers.contains_key("hx-boosted")
        && !headers.contains_key("hx-history-restore-request");
    let page = if is_htmx { q.page.unwrap_or(0) } else { 0 };
    let start = (page * PAGE_SIZE).min(entries.len());
    let end = (start + PAGE_SIZE).min(entries.len());

    let month = |e: &Entry| (!e.is_dir).then(|| e.date.format("%B %Y").to_string());
    let group_by_month = prefs.view == ViewMode::Grid && prefs.sort == SortKey::Date;
    let mut prev_month = start.checked_sub(1).and_then(|i| month(&entries[i]));
    let items = entries[start..end]
        .iter()
        .map(|e| {
            let mut item = ItemView::new(e);
            if group_by_month {
                let m = month(e);
                if m.is_some() && m != prev_month {
                    item.group = m.clone();
                }
                prev_month = m;
            }
            item
        })
        .collect();

    let mut crumbs = vec![Crumb { name: "Photos".into(), href: dir_url("") }];
    let mut acc = String::new();
    for part in rel.split('/').filter(|s| !s.is_empty()) {
        if !acc.is_empty() {
            acc.push('/');
        }
        acc.push_str(part);
        crumbs.push(Crumb { name: part.into(), href: dir_url(&acc) });
    }

    let dirs = entries.iter().filter(|e| e.is_dir).count();
    let photos = entries.len() - dirs;
    let plural = |n: usize, s: &str| format!("{n} {s}{}", if n == 1 { "" } else { "s" });
    let summary = match (photos, dirs) {
        (0, 0) => "Empty".to_string(),
        (p, 0) => plural(p, "photo"),
        (0, d) => plural(d, "folder"),
        (p, d) => format!("{} · {}", plural(p, "photo"), plural(d, "folder")),
    };

    let du = dir_url(&rel);
    let v = DirView {
        title: crumbs.last().map(|c| c.name.clone()).unwrap_or_default(),
        crumbs,
        next_url: (end < entries.len()).then(|| {
            format!("{du}?page={}&{}", page + 1, prefs_query(prefs))
        }),
        dir_url: du,
        grid: prefs.view == ViewMode::Grid,
        sort: prefs.sort.as_str(),
        desc: prefs.desc,
        summary,
        items,
    };

    let mut res = if is_htmx && page > 0 {
        render(&ItemsPartial { v })?.into_response()
    } else {
        render(&BrowsePage { v })?.into_response()
    };
    let h = res.headers_mut();
    h.insert(header::VARY, HeaderValue::from_static("HX-Request"));
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    if prefs_changed {
        h.insert(header::SET_COOKIE, prefs.set_cookie());
    }
    Ok(res)
}

fn prefs_query(p: Prefs) -> String {
    let mut parts = p.encode().split('.').map(str::to_string).collect::<Vec<_>>().into_iter();
    format!(
        "view={}&sort={}&order={}",
        parts.next().unwrap(),
        parts.next().unwrap(),
        parts.next().unwrap()
    )
}

async fn view(State(st): St, Path(rel): Path<String>, headers: HeaderMap) -> Result<Response, AppError> {
    let abs = st.library.resolve(&rel)?;
    let rel = st.library.rel_of(&abs);
    if abs.is_dir() {
        return Ok(Redirect::to(&dir_url(&rel)).into_response());
    }
    let (prefs, _) = Prefs::resolve(&headers, &BrowseQuery::default());

    let lib = st.clone();
    let abs2 = abs.clone();
    let (entry, siblings, dims) = tokio::task::spawn_blocking(move || -> Result<_, AppError> {
        let entry = lib.library.entry(&abs2)?;
        if entry.is_dir || !is_image_name(&entry.name) {
            return Err(AppError::NotFound);
        }
        let parent = abs2.parent().ok_or(AppError::NotFound)?;
        let mut siblings: Vec<Entry> =
            lib.library.list(parent)?.iter().filter(|e| !e.is_dir).cloned().collect();
        sort_entries(&mut siblings, prefs.sort, prefs.desc);
        Ok((entry, siblings, crate::imaging::dimensions(&abs2)))
    })
    .await??;

    let idx = siblings.iter().position(|e| e.name == entry.name).unwrap_or(0);
    let prev = idx.checked_sub(1).and_then(|i| siblings.get(i));
    let next = siblings.get(idx + 1);

    let mut meta = vec![human_date(&entry)];
    if let Some((w, h)) = dims {
        meta.push(format!("{w} × {h}"));
    }
    meta.push(human_size(entry.size));
    meta.push(entry.format.clone());

    let original = format!("{}/original/{}", base(), enc(&entry.rel));
    let page = ViewerPage {
        name: entry.name.clone(),
        folder_url: dir_url(parent_rel(&entry.rel)),
        preview: preview_url(&entry),
        download: format!("{original}?download=1"),
        original,
        meta,
        position: format!("{} of {}", idx + 1, siblings.len()),
        prev: prev.map(|e| view_url(&e.rel)),
        next: next.map(|e| view_url(&e.rel)),
        preload: [next, prev, siblings.get(idx + 2)]
            .into_iter()
            .flatten()
            .map(preview_url)
            .collect::<Vec<_>>()
            .join(" "),
    };
    let mut res = render(&page)?.into_response();
    res.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    Ok(res)
}

#[derive(Deserialize)]
struct VersionQuery {
    v: Option<String>,
}

async fn thumb(st: St, Path(rel): Path<String>, q: Query<VersionQuery>, headers: HeaderMap) -> Result<Response, AppError> {
    derivative(st, rel, q.0, headers, Variant::Thumb).await
}

async fn preview(st: St, Path(rel): Path<String>, q: Query<VersionQuery>, headers: HeaderMap) -> Result<Response, AppError> {
    derivative(st, rel, q.0, headers, Variant::Preview).await
}

async fn derivative(
    State(st): St,
    rel: String,
    q: VersionQuery,
    headers: HeaderMap,
    variant: Variant,
) -> Result<Response, AppError> {
    let abs = st.library.resolve(&rel)?;
    let entry = st.library.entry(&abs)?;
    if entry.is_dir || !is_image_name(&entry.name) {
        return Err(AppError::NotFound);
    }
    let etag = format!("\"{}\"", Imaging::key(&entry, variant));
    // Versioned URLs never change content, so they can be cached forever.
    let cache_control = if q.v.as_deref() == Some(entry.version().as_str()) {
        "public, max-age=31536000, immutable"
    } else {
        "no-cache"
    };
    let mut res = if headers.get(header::IF_NONE_MATCH).is_some_and(|v| v.as_bytes() == etag.as_bytes()) {
        StatusCode::NOT_MODIFIED.into_response()
    } else {
        let (path, _) = st.imaging.get(&abs, &entry, variant).await?;
        let bytes = tokio::fs::read(path).await?;
        ([(header::CONTENT_TYPE, "image/jpeg")], bytes).into_response()
    };
    let h = res.headers_mut();
    h.insert(header::ETAG, HeaderValue::from_str(&etag)?);
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static(cache_control));
    Ok(res)
}

#[derive(Deserialize)]
struct DownloadQuery {
    download: Option<String>,
}

/// The untouched original, with Range and conditional-request support.
async fn original(
    State(st): St,
    Path(rel): Path<String>,
    q: Query<DownloadQuery>,
    req: Request,
) -> Result<Response, AppError> {
    let abs = st.library.resolve(&rel)?;
    let name = abs.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    if !abs.is_file() || !is_image_name(&name) {
        return Err(AppError::NotFound);
    }
    let mut res = ServeFile::new(&abs).oneshot(req).await?.map(Body::new);
    if q.download.is_some() {
        let ascii: String = name
            .chars()
            .map(|c| if c.is_ascii_graphic() && c != '"' && c != '\\' || c == ' ' { c } else { '_' })
            .collect();
        let value = format!(
            "attachment; filename=\"{ascii}\"; filename*=UTF-8''{}",
            utf8_percent_encode(&name, SEGMENT)
        );
        res.headers_mut().insert(header::CONTENT_DISPOSITION, HeaderValue::from_str(&value)?);
    }
    res.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("private, max-age=3600"));
    Ok(res)
}

const ASSETS: &[(&str, &str, &str)] = &[
    ("app.css", include_str!("../static/app.css"), "text/css; charset=utf-8"),
    ("app.js", include_str!("../static/app.js"), "text/javascript; charset=utf-8"),
    ("htmx.min.js", include_str!("../static/htmx.min.js"), "text/javascript; charset=utf-8"),
];

async fn static_file(Path(file): Path<String>) -> Result<Response, AppError> {
    let (_, body, mime) = ASSETS.iter().find(|(n, _, _)| *n == file).ok_or(AppError::NotFound)?;
    Ok((
        [
            (header::CONTENT_TYPE, *mime),
            (header::CACHE_CONTROL, "public, max-age=31536000, immutable"),
        ],
        *body,
    )
        .into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_segments() {
        assert_eq!(enc("2026 Summer/a#b.jpg"), "2026%20Summer/a%23b.jpg");
        assert_eq!(dir_url(""), "/");
    }

    #[test]
    fn base_paths() {
        assert_eq!(normalize_base_path("").unwrap(), "");
        assert_eq!(normalize_base_path("/").unwrap(), "");
        assert_eq!(normalize_base_path("photoview").unwrap(), "/photoview");
        assert_eq!(normalize_base_path("/photoview/").unwrap(), "/photoview");
        assert_eq!(normalize_base_path("/a/b").unwrap(), "/a/b");
        assert!(normalize_base_path("/a b").is_err());
        assert!(normalize_base_path("/a//b").is_err());
        assert!(normalize_base_path("/a?b").is_err());
    }

    #[test]
    fn sizes() {
        assert_eq!(human_size(512), "512 B");
        assert_eq!(human_size(1_234_567), "1.2 MB");
        assert_eq!(human_size(45_600_000), "46 MB");
    }
}
