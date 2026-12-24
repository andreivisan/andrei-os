//! Files on cards: receiving, showing and removing them.

use axum::Json;
use axum::body::Body;
use axum::extract::{Path, Request, State};
use axum::http::{HeaderMap, HeaderValue, header};
use axum::response::{IntoResponse, Response};
use percent_encoding::{NON_ALPHANUMERIC, percent_decode_str, utf8_percent_encode};
use serde::Deserialize;
use serde_json::{Value, json};
use tower_http::services::ServeFile;

use super::AppState;
use super::error::{ApiError, PageError, not_found};
use super::pages::IMMUTABLE;
use crate::service::files::{self, File, Size};

type ApiResult = Result<Json<Value>, ApiError>;

/// The body is the file itself, written to disk as it arrives; its name comes
/// percent-encoded in a header.
pub async fn upload(
    State(st): State<AppState>,
    Path(task): Path<i64>,
    headers: HeaderMap,
    body: Body,
) -> Result<Json<File>, ApiError> {
    let name = headers
        .get("x-file-name")
        .map(|n| {
            percent_decode_str(&String::from_utf8_lossy(n.as_bytes()))
                .decode_utf8_lossy()
                .into_owned()
        })
        .unwrap_or_default();
    let file = files::add(&st.cfg, &st.pool, task, &name, body.into_data_stream()).await?;
    Ok(Json(file))
}

#[derive(Deserialize)]
pub struct FilePatch {
    cover: bool,
}

pub async fn update(
    State(st): State<AppState>,
    Path(id): Path<i64>,
    Json(p): Json<FilePatch>,
) -> ApiResult {
    files::set_cover(&st.pool, id, p.cover).await?;
    Ok(Json(json!({ "ok": true })))
}

pub async fn remove(State(st): State<AppState>, Path(id): Path<i64>) -> ApiResult {
    files::set_removed(&st.pool, id, true).await?;
    Ok(Json(json!({ "ok": true })))
}

pub async fn restore(State(st): State<AppState>, Path(id): Path<i64>) -> ApiResult {
    files::set_removed(&st.pool, id, false).await?;
    Ok(Json(json!({ "ok": true })))
}

// ------------------------------------------------------------------ showing them

pub async fn preview(
    State(st): State<AppState>,
    Path(hash): Path<String>,
    req: Request,
) -> Result<Response, PageError> {
    send(&st, &hash, Size::Preview, "image/jpeg", req).await
}

pub async fn large(
    State(st): State<AppState>,
    Path(hash): Path<String>,
    req: Request,
) -> Result<Response, PageError> {
    send(&st, &hash, Size::Large, "image/jpeg", req).await
}

pub async fn original(
    State(st): State<AppState>,
    Path((hash, name)): Path<(String, String)>,
    req: Request,
) -> Result<Response, PageError> {
    let mime: Option<String> =
        sqlx::query_scalar("SELECT mime FROM task_files WHERE hash = ? LIMIT 1")
            .bind(&hash)
            .fetch_optional(&st.pool)
            .await?;
    let mime = mime.ok_or_else(|| not_found("File"))?;
    let shown = mime != "application/octet-stream";
    let full = if mime == "text/plain" {
        "text/plain; charset=utf-8"
    } else {
        &mime
    };
    let mut r = send(&st, &hash, Size::Original, full, req).await?;
    let how = if shown { "inline" } else { "attachment" };
    let name = utf8_percent_encode(&name, NON_ALPHANUMERIC);
    r.headers_mut().insert(
        header::CONTENT_DISPOSITION,
        HeaderValue::from_str(&format!("{how}; filename*=UTF-8''{name}"))?,
    );
    Ok(r)
}

/// With support for ranges, which players need to jump around in a recording.
async fn send(
    st: &AppState,
    hash: &str,
    size: Size,
    mime: &str,
    req: Request,
) -> Result<Response, PageError> {
    let path = files::path(&st.cfg, hash, size).ok_or_else(|| not_found("File"))?;
    let mut r = match ServeFile::new(path).try_call(req).await {
        Ok(r) => r.into_response(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Err(not_found("File")),
        Err(e) => return Err(e.into()),
    };
    let h = r.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_str(mime)?);
    // the address contains the hash of the content
    if r.status().is_success() {
        r.headers_mut()
            .insert(header::CACHE_CONTROL, HeaderValue::from_static(IMMUTABLE));
    }
    // Someone else's file on this app's address: an SVG opened on its own must
    // not run scripts here. Chrome shows no PDF inside a sandbox, and a PDF
    // cannot reach the page anyway.
    if mime != "application/pdf" {
        r.headers_mut().insert(
            header::CONTENT_SECURITY_POLICY,
            HeaderValue::from_static(
                "default-src 'none'; img-src 'self' data:; media-src 'self'; style-src 'unsafe-inline'; sandbox",
            ),
        );
    }
    Ok(r)
}
