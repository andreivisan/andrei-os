//! JSON API for the UI. Handlers only translate HTTP; the rules are in
//! `service`, shared with the assistant.

use axum::Json;
use axum::extract::{Path, Query, State};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::Row;

use super::error::ApiError;
use super::queries::TaskFilter;
use super::{AppState, queries};
use crate::service::library::ItemPatch;
use crate::service::tasks::{NewTask, TaskPatch};
use crate::service::{self, invalid, missing};
use crate::sync::library::fetch_metadata;

type ApiResult = Result<Json<Value>, ApiError>;

fn ok() -> ApiResult {
    Ok(Json(json!({ "ok": true })))
}

// ------------------------------------------------------------------ tasks

pub async fn create_task(State(st): State<AppState>, Json(t): Json<NewTask>) -> ApiResult {
    let id = service::tasks::create(&st.pool, t).await?;
    Ok(Json(json!({ "id": id })))
}

pub async fn update_task(
    State(st): State<AppState>,
    Path(id): Path<i64>,
    Json(p): Json<TaskPatch>,
) -> ApiResult {
    let warning = service::tasks::update(&st.pool, id, p).await?;
    Ok(Json(json!({ "ok": true, "warning": warning })))
}

pub async fn delete_task(State(st): State<AppState>, Path(id): Path<i64>) -> ApiResult {
    service::tasks::delete(&st.pool, id).await?;
    ok()
}

pub async fn restore_task(State(st): State<AppState>, Path(id): Path<i64>) -> ApiResult {
    service::tasks::restore(&st.pool, id).await?;
    ok()
}

// ------------------------------------------------------------------ notes written in AndreiOS

#[derive(Deserialize)]
pub struct NoteBody {
    title: String,
    markdown: String,
    #[serde(default)]
    folder: String,
}

pub async fn create_note(State(st): State<AppState>, Json(n): Json<NoteBody>) -> ApiResult {
    let slug = service::notes::create(&st.cfg, &st.pool, &n.title, &n.folder, &n.markdown).await?;
    Ok(Json(json!({ "slug": slug })))
}

pub async fn get_note(State(st): State<AppState>, Path(slug): Path<String>) -> ApiResult {
    let n = service::notes::get(&st.cfg, &st.pool, &slug).await?;
    Ok(Json(
        json!({ "title": n.title, "markdown": n.markdown, "folder": n.folder }),
    ))
}

pub async fn update_note(
    State(st): State<AppState>,
    Path(slug): Path<String>,
    Json(n): Json<NoteBody>,
) -> ApiResult {
    service::notes::update(&st.cfg, &st.pool, &slug, &n.title, &n.markdown).await?;
    Ok(Json(json!({ "slug": slug })))
}

pub async fn delete_note(State(st): State<AppState>, Path(slug): Path<String>) -> ApiResult {
    service::notes::delete(&st.cfg, &st.pool, &slug).await?;
    ok()
}

// ------------------------------------------------------------------ search

#[derive(Deserialize)]
pub struct SearchQ {
    q: String,
    /// Also search tasks and the library (the command palette does).
    #[serde(default)]
    all: bool,
    /// Only tasks, to choose one: without a text, today's and the next ones.
    #[serde(default)]
    tasks: bool,
}

pub async fn search(State(st): State<AppState>, Query(q): Query<SearchQ>) -> ApiResult {
    let text = q.q.trim();
    if q.tasks {
        let f = TaskFilter {
            q: Some(text.to_string()),
            limit: Some(12),
            ..Default::default()
        };
        let found = queries::tasks(&st.pool, &f, crate::time::today(st.cfg.tz)).await?;
        return Ok(Json(json!({ "tasks": found })));
    }
    if text.is_empty() {
        return Ok(Json(json!({ "results": [], "tasks": [], "titles": [] })));
    }
    let notes = queries::search_notes(&st.pool, text, if q.all { 6 } else { 10 }, false).await?;
    if !q.all {
        return Ok(Json(json!({ "results": notes })));
    }
    let tasks = queries::tasks(
        &st.pool,
        &TaskFilter {
            q: Some(text.to_string()),
            limit: Some(5),
            ..Default::default()
        },
        crate::time::today(st.cfg.tz),
    )
    .await?;
    let titles: Vec<Value> = sqlx::query(
        "SELECT id, title, year FROM library_items WHERE instr(lower(title), lower(?)) > 0 ORDER BY title LIMIT 5",
    )
    .bind(text)
    .fetch_all(&st.pool)
    .await?
    .iter()
    .map(|r| {
        json!({ "id": r.get::<i64, _>("id"), "title": r.get::<String, _>("title"),
            "year": r.get::<Option<String>, _>("year") })
    })
    .collect();
    Ok(Json(
        json!({ "results": notes, "tasks": tasks, "titles": titles }),
    ))
}

// ------------------------------------------------------------------ misc

pub async fn sync_now(State(st): State<AppState>) -> ApiResult {
    let r = st.run_sync(true).await;
    Ok(Json(serde_json::to_value(r)?))
}

#[derive(Deserialize)]
pub struct Focus {
    value: String,
}

/// value: "note:<slug>" | "category:<key>" | "" (automatic)
pub async fn set_focus(State(st): State<AppState>, Json(f): Json<Focus>) -> ApiResult {
    let v = f.value.trim();
    if v.is_empty() {
        sqlx::query("DELETE FROM settings WHERE key = 'learning_focus'")
            .execute(&st.pool)
            .await?;
    } else if v.starts_with("note:") || v.starts_with("category:") {
        queries::set_setting(&st.pool, "learning_focus", v).await?;
    } else {
        return Err(invalid("invalid focus").into());
    }
    ok()
}

// ------------------------------------------------------------------ library

#[derive(Deserialize)]
pub struct NewItem {
    kind: String,
    title: String,
}

pub async fn create_library_item(State(st): State<AppState>, Json(i): Json<NewItem>) -> ApiResult {
    let (id, new) = service::library::create(&st.pool, &i.kind, &i.title).await?;
    if new {
        // fetch metadata right away so the title page has a poster
        let _ = fetch_metadata(&st.cfg, &st.pool, 5).await;
    }
    Ok(Json(json!({ "id": id, "existing": !new })))
}

pub async fn update_library_item(
    State(st): State<AppState>,
    Path(id): Path<i64>,
    Json(p): Json<ItemPatch>,
) -> ApiResult {
    let mut warning = None;
    if service::library::update(&st.pool, id, p).await? {
        warning = fetch_metadata(&st.cfg, &st.pool, 5)
            .await?
            .1
            .into_iter()
            .next();
    }
    Ok(Json(json!({ "ok": true, "warning": warning })))
}

pub async fn delete_library_item(State(st): State<AppState>, Path(id): Path<i64>) -> ApiResult {
    service::library::delete(&st.pool, id).await?;
    ok()
}

// ------------------------------------------------------------------ project notes

#[derive(Deserialize)]
pub struct Pin {
    slug: String,
}

pub async fn pin_note(
    State(st): State<AppState>,
    Path(id): Path<i64>,
    Json(p): Json<Pin>,
) -> ApiResult {
    let note: Option<i64> = sqlx::query_scalar("SELECT id FROM notes WHERE slug = ?")
        .bind(&p.slug)
        .fetch_optional(&st.pool)
        .await?;
    sqlx::query("INSERT OR IGNORE INTO project_notes (project_id, note_id) VALUES (?,?)")
        .bind(id)
        .bind(note.ok_or_else(|| missing("note"))?)
        .execute(&st.pool)
        .await?;
    ok()
}

pub async fn unpin_note(
    State(st): State<AppState>,
    Path((id, note_id)): Path<(i64, i64)>,
) -> ApiResult {
    sqlx::query("DELETE FROM project_notes WHERE project_id = ? AND note_id = ?")
        .bind(id)
        .bind(note_id)
        .execute(&st.pool)
        .await?;
    ok()
}
