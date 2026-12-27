//! HTTP side of the assistant: pick a model, chat (streamed), undo.

use std::convert::Infallible;

use axum::Json;
use axum::body::{Body, Bytes};
use axum::extract::{Path, State};
use axum::http::header;
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::mpsc;

use super::AppState;
use super::error::ApiError;
use super::pages::IMMUTABLE;
use crate::assistant::{self, Ask, store, tools};
use crate::service::{files, invalid};

type ApiResult = Result<Json<Value>, ApiError>;

pub async fn models(State(st): State<AppState>) -> ApiResult {
    let (list, current) = assistant::current_model(&st).await?;
    Ok(Json(
        json!({ "models": list, "current": current.map(|m| m.id) }),
    ))
}

#[derive(Deserialize)]
pub struct Choice {
    id: String,
}

pub async fn choose_model(State(st): State<AppState>, Json(c): Json<Choice>) -> ApiResult {
    assistant::choose_model(&st, &c.id).await?;
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
pub struct Question {
    conversation: Option<i64>,
    message: String,
    page: Option<String>,
    #[serde(default)]
    pictures: Vec<i64>,
    #[serde(default)]
    think: bool,
}

/// One JSON object per line, as the answer is made. Closing the connection
/// (the Stop button) stops the model.
pub async fn chat(
    State(st): State<AppState>,
    Json(q): Json<Question>,
) -> Result<Response, ApiError> {
    if q.message.trim().is_empty() && q.pictures.is_empty() {
        return Err(invalid("the message is empty").into());
    }
    if q.pictures.len() > tools::PICTURES {
        let most = tools::PICTURES;
        return Err(invalid(format!("{most} pictures at most in one message")).into());
    }
    let ask = Ask {
        conversation: q.conversation,
        message: q.message.trim().to_string(),
        page: q.page.map(|p| p.chars().take(200).collect()),
        pictures: q.pictures,
        think: q.think,
    };
    let (tx, rx) = mpsc::unbounded_channel();
    tokio::spawn(async move { assistant::answer(&st, ask, &tx).await });
    let lines = futures_util::stream::unfold(rx, |mut rx| async move {
        let event = rx.recv().await?;
        let mut line = serde_json::to_vec(&event).unwrap_or_default();
        line.push(b'\n');
        Some((Ok::<_, Infallible>(line), rx))
    });
    Ok((
        [(header::CONTENT_TYPE, "application/x-ndjson")],
        Body::from_stream(lines),
    )
        .into_response())
}

/// Bigger than any phone's photo.
pub const MAX_PICTURE: usize = 60 * 1024 * 1024;

/// A picture for the message being written, sent as soon as it is chosen: by
/// the time the question is there, it is ready for the model.
pub async fn add_picture(
    State(st): State<AppState>,
    bytes: Bytes,
) -> Result<Json<store::Picture>, ApiError> {
    let (jpeg, shape) = files::picture(&bytes, tools::PICTURE_SIDE).await?;
    let kept = store::add_picture(&st.assistant.chats, &jpeg, shape).await?;
    Ok(Json(kept))
}

pub async fn picture(
    State(st): State<AppState>,
    Path(id): Path<i64>,
) -> Result<impl IntoResponse, ApiError> {
    let jpeg = store::picture(&st.assistant.chats, id).await?;
    Ok((
        [
            (header::CONTENT_TYPE, "image/jpeg"),
            (header::CACHE_CONTROL, IMMUTABLE),
        ],
        jpeg,
    ))
}

/// The page starts to listen: be ready when it has something.
pub async fn listen(State(st): State<AppState>) -> ApiResult {
    st.assistant.voice.prepare(&st.cfg).await?;
    Ok(Json(json!({ "ok": true })))
}

/// What was said, as text. The page then sends it like any typed message.
pub async fn voice(State(st): State<AppState>, pcm: Bytes) -> ApiResult {
    // Made-up names are one word. "Smart Glasses" Whisper can spell by itself,
    // and ordinary words in the hint only make other mistakes likelier.
    let names: Vec<String> = sqlx::query_scalar(
        "SELECT name FROM projects WHERE archived = 0 AND name NOT LIKE '% %' ORDER BY id LIMIT 40",
    )
    .fetch_all(&st.pool)
    .await?;
    let text = st.assistant.voice.transcribe(&st.cfg, &pcm, &names).await?;
    Ok(Json(json!({ "text": text })))
}

pub async fn chats(State(st): State<AppState>) -> ApiResult {
    Ok(Json(
        json!({ "chats": store::recent(&st.assistant.chats).await? }),
    ))
}

pub async fn open_chat(State(st): State<AppState>, Path(id): Path<i64>) -> ApiResult {
    let links = st.links().await?;
    let items = store::items(&st.assistant.chats, id, |md| assistant::to_html(md, &links)).await?;
    if items.is_empty() {
        return Err(crate::service::missing("conversation").into());
    }
    Ok(Json(json!({ "id": id, "items": items })))
}

pub async fn delete_chat(State(st): State<AppState>, Path(id): Path<i64>) -> ApiResult {
    store::delete(&st.assistant.chats, id).await?;
    Ok(Json(json!({ "ok": true })))
}

pub async fn undo(State(st): State<AppState>, Path(step): Path<i64>) -> ApiResult {
    let chats = &st.assistant.chats;
    let what = store::take_undo(chats, step).await?;
    match tools::undo(&st, what).await {
        Ok(warning) => Ok(Json(json!({ "ok": true, "warning": warning }))),
        Err(e) => {
            store::release_undo(chats, step).await?;
            Err(e.into())
        }
    }
}
