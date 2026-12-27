//! HTTP layer: server-rendered pages (Askama) + a small JSON API used by
//! static/app.js for edits (tasks, Kanban, library, settings).

mod api;
mod assistant;
mod boards;
mod error;
mod expenses;
mod files;
mod focus;
mod pages;
pub mod queries;
mod widget;

use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context;
use axum::Router;
use axum::extract::{DefaultBodyLimit, Request};
use axum::http::{HeaderValue, Method, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, patch, post, put};
use sqlx::SqlitePool;
use tokio::net::TcpListener;
use tokio::sync::{Mutex, watch};
use tower_http::services::ServeDir;
use tower_http::set_header::{SetResponseHeader, SetResponseHeaderLayer};

use crate::assistant::{Assistant, voice};
use crate::config::{Config, DEFAULT_PORT};
use crate::render::LinkIndex;
use crate::sync::{self, SyncCache, SyncReport};

/// The wiki link index, with the hash of the titles it was built from.
type CachedLinks = (u64, Arc<LinkIndex>);

#[derive(Clone)]
pub struct AppState {
    pub cfg: Arc<Config>,
    pub pool: SqlitePool,
    pub assistant: Arc<Assistant>,
    /// Holding it also serialises syncs (background loop, "Sync now").
    sync: Arc<Mutex<SyncCache>>,
    links: Arc<std::sync::Mutex<Option<CachedLinks>>>,
    /// Something about the focus timer is different now.
    timer_changed: watch::Sender<()>,
    /// How many pages have the focus. One at most, unless browsers disagree.
    focused: watch::Sender<usize>,
}

impl AppState {
    pub fn new(cfg: Config, pool: SqlitePool, chats: SqlitePool) -> anyhow::Result<Self> {
        Ok(Self {
            cfg: Arc::new(cfg),
            pool,
            assistant: Arc::new(Assistant::new(chats)?),
            sync: Default::default(),
            links: Default::default(),
            timer_changed: Default::default(),
            focused: Default::default(),
        })
    }

    #[cfg(test)]
    pub async fn for_tests() -> (tempfile::TempDir, Self) {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = Config::from_env().unwrap();
        cfg.data_dir = dir.path().to_path_buf();
        cfg.notify = false;
        cfg.ensure_dirs().unwrap();
        let chats = crate::db::open_chat(&cfg.chat_db_path()).await.unwrap();
        let pool = crate::db::open_memory().await.unwrap();
        (dir, Self::new(cfg, pool, chats).unwrap())
    }

    /// `force` reads every source again, changed or not.
    pub async fn run_sync(&self, force: bool) -> SyncReport {
        let mut cache = self.sync.lock().await;
        if force {
            *cache = SyncCache::default();
        }
        sync::run(&self.cfg, &self.pool, &mut cache).await
    }

    /// Titles of all notes, compiled for linking. Building it is the slow part
    /// of rendering an article, so it is kept until a title or slug changes.
    /// Keyed by the titles themselves: no writer can forget to invalidate it.
    pub async fn links(&self) -> anyhow::Result<Arc<LinkIndex>> {
        let rows: Vec<(String, String)> =
            sqlx::query_as("SELECT title, slug FROM notes ORDER BY id")
                .fetch_all(&self.pool)
                .await?;
        let mut h = DefaultHasher::new();
        rows.hash(&mut h);
        let key = h.finish();
        let mut cache = self.links.lock().expect("no panics while held");
        if let Some((k, index)) = cache.as_ref()
            && *k == key
        {
            return Ok(index.clone());
        }
        let index = Arc::new(LinkIndex::new(&rows));
        *cache = Some((key, index.clone()));
        Ok(index)
    }
}

/// Everything comes from this server. In particular no remote images: a note
/// or a model's answer could otherwise leak text through an image address.
/// `blob:` is a picture on its way to a card, shown before it is uploaded.
const CSP: &str = "default-src 'self'; img-src 'self' data: blob:; style-src 'self' 'unsafe-inline'; \
                   object-src 'none'; base-uri 'none'; form-action 'self'; frame-ancestors 'none'";

/// For spreadsheets, which arrive as base64 inside JSON.
const MAX_UPLOAD: usize = 32 * 1024 * 1024;

pub fn router(state: AppState) -> Router {
    let media = ServeDir::new(state.cfg.media_dir());
    // Poster addresses carry a version (`?v=`), so they never go stale.
    let posters = SetResponseHeader::overriding(
        ServeDir::new(state.cfg.posters_dir()),
        header::CACHE_CONTROL,
        |r: &axum::http::Response<_>| {
            r.status()
                .is_success()
                .then(|| HeaderValue::from_static(pages::IMMUTABLE))
        },
    );
    Router::new()
        .route("/", get(pages::dashboard))
        .route("/projects", get(pages::projects_index))
        .route("/projects/{slug}", get(boards::project))
        .route("/expenses", get(expenses::page))
        .route("/expenses/example.csv", get(expenses::example))
        .route("/tasks", get(pages::tasks_page))
        .route("/area/{area}", get(pages::area))
        .route("/wiki", get(pages::wiki_home))
        .route("/wiki/special/all", get(pages::wiki_all))
        .route("/wiki/special/random", get(pages::wiki_random))
        .route("/wiki/category/{key}", get(pages::wiki_category))
        .route("/wiki/{slug}", get(pages::wiki_article))
        .route("/wiki/{slug}/links-here", get(pages::wiki_links_here))
        .route("/library", get(pages::library))
        .route("/library/{id}", get(pages::library_item))
        .route("/sync", get(pages::sync_log))
        .route("/static/styles.css", get(pages::styles))
        .route("/static/{script}", get(pages::script))
        .route("/favicon.svg", get(pages::favicon))
        // ---- API
        .route("/api/tasks", post(api::create_task))
        .route(
            "/api/tasks/{id}",
            get(boards::card)
                .patch(api::update_task)
                .delete(api::delete_task),
        )
        .route("/api/tasks/{id}/copy", post(boards::copy))
        // counts what it receives itself, so no limit on the body
        .route(
            "/api/tasks/{id}/files",
            post(files::upload).layer(DefaultBodyLimit::disable()),
        )
        .route(
            "/api/files/{id}",
            patch(files::update).delete(files::remove),
        )
        .route("/api/files/{id}/restore", post(files::restore))
        .route("/files/{hash}/preview", get(files::preview))
        .route("/files/{hash}/large", get(files::large))
        .route("/files/{hash}/original/{name}", get(files::original))
        .route("/api/focus", get(focus::get).post(focus::act))
        .route("/api/focus/settings", put(focus::settings))
        .route("/api/focus/live", get(focus::live))
        .route("/api/tasks/{id}/checklist", post(boards::add_check))
        .route("/api/tasks/{id}/comments", post(boards::add_comment))
        .route(
            "/api/checklist/{id}",
            patch(boards::update_check).delete(boards::delete_check),
        )
        .route("/api/comments/{id}", delete(boards::delete_comment))
        .route("/api/projects/{id}/columns", post(boards::add_column))
        .route(
            "/api/columns/{id}",
            patch(boards::update_column).delete(boards::delete_column),
        )
        .route("/api/columns/{id}/archive", post(boards::archive_cards))
        .route("/api/projects/{id}/labels", post(boards::add_label))
        .route(
            "/api/labels/{id}",
            patch(boards::update_label).delete(boards::delete_label),
        )
        .route("/api/projects/{id}/sprints", post(boards::add_sprint))
        .route(
            "/api/sprints/{id}",
            patch(boards::update_sprint).delete(boards::delete_sprint),
        )
        .route("/api/sprints/{id}/close", post(boards::close_sprint))
        .route("/api/expenses", post(expenses::create))
        .route(
            "/api/expenses/{id}",
            patch(expenses::recategorise).delete(expenses::delete),
        )
        .route(
            "/api/expenses/preview",
            post(expenses::preview).layer(DefaultBodyLimit::max(MAX_UPLOAD)),
        )
        .route(
            "/api/expenses/import",
            post(expenses::import).layer(DefaultBodyLimit::max(MAX_UPLOAD)),
        )
        .route(
            "/api/expenses/imports/{id}",
            delete(expenses::remove_import),
        )
        .route(
            "/api/expenses/categories/{id}",
            patch(expenses::update_category),
        )
        .route("/api/tasks/{id}/restore", post(api::restore_task))
        .route("/api/notes", post(api::create_note))
        .route(
            "/api/notes/{slug}",
            get(api::get_note)
                .put(api::update_note)
                .delete(api::delete_note),
        )
        .route("/api/assistant/models", get(assistant::models))
        .route("/api/assistant/model", put(assistant::choose_model))
        .route("/api/assistant/chat", post(assistant::chat))
        .route(
            "/api/assistant/pictures",
            post(assistant::add_picture).layer(DefaultBodyLimit::max(assistant::MAX_PICTURE)),
        )
        .route("/api/assistant/pictures/{id}", get(assistant::picture))
        .route("/api/assistant/listen", post(assistant::listen))
        .route(
            "/api/assistant/voice",
            post(assistant::voice).layer(DefaultBodyLimit::max(voice::MAX_BYTES)),
        )
        .route("/api/assistant/chats", get(assistant::chats))
        .route(
            "/api/assistant/chats/{id}",
            get(assistant::open_chat).delete(assistant::delete_chat),
        )
        .route("/api/assistant/undo/{step}", post(assistant::undo))
        .route("/api/search", get(api::search))
        .route("/api/sync", post(api::sync_now))
        .route("/api/settings/focus", post(api::set_focus))
        .route("/api/library", post(api::create_library_item))
        .route(
            "/api/library/{id}",
            patch(api::update_library_item).delete(api::delete_library_item),
        )
        .route("/api/projects/{id}/notes", post(api::pin_note))
        .route(
            "/api/projects/{id}/notes/{note_id}",
            delete(api::unpin_note),
        )
        .nest_service("/media", media)
        .nest_service("/posters", posters)
        .fallback(pages::fallback_404)
        .layer(middleware::from_fn(guard))
        .layer(SetResponseHeaderLayer::overriding(
            header::X_CONTENT_TYPE_OPTIONS,
            HeaderValue::from_static("nosniff"),
        ))
        .layer(SetResponseHeaderLayer::overriding(
            header::REFERRER_POLICY,
            HeaderValue::from_static("no-referrer"),
        ))
        // a file from a card brings a stricter one
        .layer(SetResponseHeaderLayer::if_not_present(
            header::CONTENT_SECURITY_POLICY,
            HeaderValue::from_static(CSP),
        ))
        // Always ask again (a 304 costs nothing on localhost) unless the
        // handler knows better.
        .layer(SetResponseHeaderLayer::if_not_present(
            header::CACHE_CONTROL,
            HeaderValue::from_static("no-cache"),
        ))
        .with_state(state)
}

fn is_local_host(host: &str) -> bool {
    let h = host.rsplit_once(':').map_or(host, |(h, port)| {
        if port.chars().all(|c| c.is_ascii_digit()) {
            h
        } else {
            host
        }
    });
    matches!(h, "127.0.0.1" | "localhost" | "[::1]")
}

/// This app holds personal data and listens on localhost, so it must not be
/// usable by other websites open in the browser:
/// - the Host header must be local (blocks DNS-rebinding);
/// - state-changing requests must be same-origin, and JSON or marked with a
///   header of our own (blocks CSRF: from another site, both need a CORS
///   preflight, which we never grant).
async fn guard(req: Request, next: Next) -> Response {
    let host = req
        .headers()
        .get(header::HOST)
        .and_then(|h| h.to_str().ok())
        .unwrap_or("");
    if !is_local_host(host) {
        return (StatusCode::FORBIDDEN, "AndreiOS only answers on localhost").into_response();
    }
    let mutating = !matches!(*req.method(), Method::GET | Method::HEAD | Method::OPTIONS);
    if mutating {
        if let Some(origin) = req
            .headers()
            .get(header::ORIGIN)
            .and_then(|o| o.to_str().ok())
        {
            let origin_host = origin.split("://").nth(1).unwrap_or("");
            if origin_host != host {
                return (StatusCode::FORBIDDEN, "cross-origin request refused").into_response();
            }
        }
        let json = req
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.starts_with("application/json"));
        let ajax = req.headers().get("x-requested-with").is_some();
        if !json && !ajax {
            return (StatusCode::UNSUPPORTED_MEDIA_TYPE, "JSON requests only").into_response();
        }
    }
    next.run(req).await
}

/// Listen where told to, or on the first free port from `DEFAULT_PORT` up: the
/// background copy usually has the first one already.
async fn listen(bind: Option<&str>) -> anyhow::Result<TcpListener> {
    if let Some(addr) = bind {
        return TcpListener::bind(addr).await.with_context(|| {
            format!("cannot listen on {addr} (pick another with --port or ANDREIOS_BIND)")
        });
    }
    for port in DEFAULT_PORT..DEFAULT_PORT + 50 {
        match TcpListener::bind(("127.0.0.1", port)).await {
            Ok(l) => {
                if port != DEFAULT_PORT {
                    tracing::info!(
                        "port {DEFAULT_PORT} is taken (probably by AndreiOS in the background), using {port}"
                    );
                }
                return Ok(l);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => {}
            Err(e) => return Err(e.into()),
        }
    }
    anyhow::bail!(
        "no free port between {DEFAULT_PORT} and {}",
        DEFAULT_PORT + 49
    )
}

pub async fn serve(
    mut cfg: Config,
    pool: SqlitePool,
    chats: SqlitePool,
    open_browser: bool,
) -> anyhow::Result<()> {
    // First of all, so a taken port is reported before any work starts.
    let listener = listen(cfg.bind.as_deref()).await?;
    cfg.bind = Some(listener.local_addr()?.to_string());
    let state = AppState::new(cfg, pool, chats)?;

    sync::notes::reindex_if_old(&state.cfg, &state.pool).await?;

    // Background sync: once at startup, then every N minutes.
    if state.cfg.sync_interval_mins > 0 {
        let st = state.clone();
        tokio::spawn(async move {
            let mut tick =
                tokio::time::interval(Duration::from_secs(st.cfg.sync_interval_mins * 60));
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                tick.tick().await;
                let r = st.run_sync(false).await;
                if r.ok {
                    tracing::info!("sync ok: {}", r.lines.join("; "));
                } else {
                    tracing::warn!("sync errors: {}", r.errors.join("; "));
                }
                if let Err(e) = crate::service::files::sweep(&st.cfg, &st.pool).await {
                    tracing::warn!("cleaning up files: {e:#}");
                }
            }
        });
    }

    tokio::spawn(focus::watch(state.clone()));
    if state.cfg.notify {
        tokio::spawn(widget::run(state.clone()));
    }

    let url = format!("http://{}", listener.local_addr()?);
    tracing::info!("AndreiOS on {url}");
    if open_browser {
        let _ = tokio::process::Command::new("/usr/bin/open")
            .arg(&url)
            .spawn();
    }
    let server = axum::serve(listener, router(state)).with_graceful_shutdown(shutdown());
    tokio::select! {
        r = server => r?,
        // open pages keep a connection each, which would never end by itself
        () = async { shutdown().await; tokio::time::sleep(Duration::from_millis(500)).await } => {}
    }
    Ok(())
}

async fn shutdown() {
    let _ = tokio::signal::ctrl_c().await;
}

#[cfg(test)]
mod tests {
    use super::{is_local_host, listen};

    #[tokio::test]
    async fn a_taken_port_is_skipped_but_an_explicit_one_is_an_error() {
        let first = listen(None).await.unwrap();
        let second = listen(None).await.unwrap();
        assert_ne!(first.local_addr().unwrap(), second.local_addr().unwrap());
        let taken = first.local_addr().unwrap().to_string();
        let e = listen(Some(&taken)).await.unwrap_err();
        assert!(e.to_string().contains(&taken));
    }

    #[test]
    fn hosts() {
        assert!(is_local_host("127.0.0.1:4000"));
        assert!(is_local_host("localhost:4000"));
        assert!(is_local_host("[::1]:4000"));
        assert!(!is_local_host("evil.com"));
        assert!(!is_local_host("127.0.0.1.evil.com:4000"));
    }
}
