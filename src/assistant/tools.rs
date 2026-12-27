//! What the model can do: look things up, and change what the UI can change.
//!
//! Local models get types and dates wrong now and then, so arguments are read
//! leniently and every refusal says what to do instead. Each change comes with
//! the step that reverts it, which is what the Undo button runs.

use std::collections::BTreeMap;
use std::sync::LazyLock;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use chrono::{DateTime, Datelike, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::Row;
use sqlx::sqlite::SqliteRow;
use tokio::io::AsyncReadExt;

use super::notes as reading;
use super::provider::ToolCall;
use crate::expenses::{Month, report};
use crate::model::{AREAS, area_label};
use crate::service::{
    self, boards, files, focus, library::ItemPatch, notes, tasks::NewTask, tasks::TaskPatch,
};
use crate::sync::notes::read_markdown;
use crate::text::match_key;
use crate::time::{today, weekday_name};
use crate::web::AppState;
use crate::web::queries::{self, TaskFilter, TaskView};

/// Pictures shown to the model at once, and how big. At this size it reads a page
/// of small print without mistakes; a bigger one only takes longer.
pub const PICTURES: usize = 8;
pub const PICTURE_SIDE: u32 = 1280;
/// How much of a text file on a card is read.
const MAX_FILE_CHARS: usize = 12_000;

static SPECS: LazyLock<Value> = LazyLock::new(|| {
    let tool = |name: &str, description: &str, properties: Value, required: Value| {
        json!({ "type": "function", "function": { "name": name, "description": description,
            "parameters": { "type": "object", "properties": properties, "required": required } } })
    };
    let s = |d: &str| json!({ "type": "string", "description": d });
    let choice = |d: &str, e: Value| json!({ "type": "string", "enum": e, "description": d });
    let day = "YYYY-MM-DD, today, tomorrow or a weekday name";
    json!([
        tool(
            "search_notes",
            "Full-text search over all notes, including what is said in their recordings. Use short keywords, not a sentence.",
            json!({ "query": s("keywords") }),
            json!(["query"])
        ),
        tool(
            "read_note",
            "Read a note, with the transcripts of its recordings. A long one comes in parts.",
            json!({
                "note": s("slug or exact title"),
                "part": { "type": "integer", "description": "of a long note: which part" },
                "about": s("of a long note: keywords, to get the part that says most about them"),
            }),
            json!(["note"])
        ),
        tool(
            "look_at_pictures",
            "See the pictures in a note or on a task, also the first page of a PDF.",
            json!({
                "note": s("slug or exact title"),
                "task": { "type": "integer", "description": "or the id of a task" },
            }),
            json!([])
        ),
        tool(
            "list_tasks",
            "List tasks with their ids.",
            json!({
                "view": choice("open = everything not done, with future due dates (coming up, this week); today = only due today, overdue or in progress; archived = put away from the boards",
                    json!(["today", "open", "inbox", "done", "archived"])),
                "belongs_to": s("only this project or area"),
                "query": s("only tasks containing this text"),
            }),
            json!(["view"])
        ),
        tool(
            "read_task",
            "Everything about one task: its checklist, comments, history, files and time spent.",
            json!({ "id": { "type": "integer", "description": "from list_tasks" } }),
            json!(["id"])
        ),
        tool(
            "create_task",
            "Create one task.",
            json!({
                "title": s("short and actionable"),
                "belongs_to": s("project or area name, not a path; leave out for the inbox"),
                "due_date": s(day), "due_time": s("HH:MM, 24 h"), "notes": s("details"),
                "column": s("project cards only: name of the board column"),
                "sprint": s("project cards only: sprint name, or current"),
                "labels": s("project cards only: label names, separated by commas"),
                "points": { "type": "number", "description": "estimated effort" },
                "checklist": s("steps, one per line"),
            }),
            json!(["title"])
        ),
        tool(
            "update_task",
            "Change a task: only the fields given. An empty string clears a field.",
            json!({
                "id": { "type": "integer", "description": "from list_tasks" },
                "title": s("new title"),
                "status": choice("done completes it", json!(["todo", "doing", "done"])),
                "belongs_to": s("project or area name, or inbox"),
                "due_date": s(day), "due_time": s("HH:MM, 24 h"), "notes": s("details"),
                "column": s("project cards only: board column to move it to"),
                "sprint": s("project cards only: sprint name, current, or backlog"),
                "labels": s("project cards only: every label it should have, separated by commas"),
                "points": { "type": "number", "description": "estimated effort" },
                "blocked_by": s("what it is waiting for; empty when it can go on"),
            }),
            json!(["id"])
        ),
        tool(
            "delete_task",
            "Delete a task that is no longer wanted. To finish one, use update_task.",
            json!({ "id": { "type": "integer" } }),
            json!(["id"])
        ),
        tool(
            "read_board",
            "A project's Kanban board: its columns with their cards, sprints, labels and what is blocked.",
            json!({ "project": s("project name") }),
            json!(["project"])
        ),
        tool(
            "read_focus",
            "The focus timer (pomodoros): what is running now, and time spent per day and per task.",
            json!({ "from": s("first day, YYYY-MM-DD; leave out for the last seven days"), "to": s("last day, YYYY-MM-DD") }),
            json!([])
        ),
        tool(
            "read_expenses",
            "Spending of one month: total, income, every category with its usual level and budget, where money could be saved, and regular payments.",
            json!({ "month": s("YYYY-MM; leave out for the newest") }),
            json!([])
        ),
        tool(
            "search_payments",
            "Find single payments and their exact sum, in total and per month. For questions about a shop, a category or a period.",
            json!({
                "query": s("shop or text in the description"),
                "category": s("only this category"),
                "from": s("first day, YYYY-MM-DD; leave out for a year ago"),
                "to": s("last day, YYYY-MM-DD"),
            }),
            json!([])
        ),
        tool(
            "list_events",
            "Calendar appointments (read-only).",
            json!({ "from": s(day), "to": s("last day, same format") }),
            json!(["from"])
        ),
        tool(
            "write_note",
            "Write a new note, or change one that was written in AndreiOS. Notes from Apple Notes are read-only.",
            json!({
                "title": s("title"), "markdown": s("the text, in Markdown"),
                "folder": s("for a new note, e.g. Learning/Rust"),
                "note": s("slug of the note to change; leave out for a new one"),
                "append": { "type": "boolean", "description": "add to the end instead of replacing the text" },
            }),
            json!(["markdown"])
        ),
        tool(
            "list_library",
            "Films, TV shows and books, with ids, scores and status. A search that finds only a few also tells what they are about and what Andrei thought of them.",
            json!({
                "kind": choice("only this kind", json!(["film", "tv", "book"])),
                "status": choice("only this status", json!(["want", "in_progress", "finished"])),
                "query": s("only titles, people or genres containing this"),
            }),
            json!([])
        ),
        tool(
            "save_library_item",
            "Add a title to the library, or change one: only the fields given.",
            json!({
                "id": { "type": "integer", "description": "from list_library, to change that title" },
                "title": s("to add a title"),
                "kind": choice("needed to add a title", json!(["film", "tv", "book"])),
                "status": choice("want, in progress or finished", json!(["want", "in_progress", "finished"])),
                "score": { "type": "number", "description": "0 to 10" },
                "summary": s("what the user thought of it"),
            }),
            json!([])
        ),
    ])
});

/// What this model can use. Without eyes, pictures are not offered.
pub fn specs(vision: bool) -> Value {
    let mut all = SPECS.clone();
    if let Some(list) = all.as_array_mut().filter(|_| !vision) {
        list.retain(|t| t["function"]["name"] != "look_at_pictures");
    }
    all
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "do", rename_all = "snake_case")]
pub enum Undo {
    DeleteTask {
        id: i64,
    },
    RestoreTask {
        id: i64,
    },
    PatchTask {
        id: i64,
        patch: Box<TaskPatch>,
    },
    DeleteNote {
        slug: String,
    },
    RewriteNote {
        slug: String,
        title: String,
        markdown: String,
    },
    DeleteItem {
        id: i64,
    },
    PatchItem {
        id: i64,
        patch: ItemPatch,
    },
}

pub async fn undo(st: &AppState, u: Undo) -> anyhow::Result<Option<String>> {
    match u {
        Undo::DeleteTask { id } => service::tasks::delete(&st.pool, id).await?,
        Undo::RestoreTask { id } => service::tasks::restore(&st.pool, id).await?,
        Undo::PatchTask { id, patch } => {
            return service::tasks::update(&st.pool, id, *patch).await;
        }
        Undo::DeleteNote { slug } => notes::delete(&st.cfg, &st.pool, &slug).await?,
        Undo::RewriteNote {
            slug,
            title,
            markdown,
        } => notes::update(&st.cfg, &st.pool, &slug, &title, &markdown).await?,
        Undo::DeleteItem { id } => service::library::delete(&st.pool, id).await?,
        Undo::PatchItem { id, patch } => {
            service::library::update(&st.pool, id, patch).await?;
        }
    }
    Ok(None)
}

pub struct Outcome {
    /// For the model.
    pub result: Value,
    /// For the person: what happened, in a few words.
    pub label: String,
    pub href: Option<String>,
    pub undo: Option<Undo>,
    /// JPEGs for the model to look at, as base64.
    pub pictures: Vec<String>,
}

impl Outcome {
    fn read(label: impl Into<String>, result: Value) -> Self {
        Self {
            result,
            label: label.into(),
            href: None,
            undo: None,
            pictures: vec![],
        }
    }
    fn change(label: String, href: String, result: Value, undo: Undo) -> Self {
        Self {
            result,
            label,
            href: Some(href),
            undo: Some(undo),
            pictures: vec![],
        }
    }
}

/// A failed call is a result too: the model reads the message and can retry.
pub async fn run(st: &AppState, call: &ToolCall) -> Result<Outcome, String> {
    if !call.arguments.is_object() {
        return Err("the arguments were not valid JSON".into());
    }
    dispatch(st, call.name.as_str(), Args(&call.arguments))
        .await
        .map_err(|e| {
            if e.downcast_ref::<service::Refused>().is_none() {
                tracing::error!("tool {}: {e:#}", call.name);
            }
            e.to_string()
        })
}

struct Args<'a>(&'a Value);

impl Args<'_> {
    /// The field as text, None when absent. Numbers count as text.
    fn text(&self, k: &str) -> Option<String> {
        match &self.0[k] {
            Value::String(s) => Some(s.trim().to_string()),
            Value::Number(n) => Some(n.to_string()),
            _ => None,
        }
    }
    fn filled(&self, k: &str) -> Option<String> {
        self.text(k)
            .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("null"))
    }
    fn need(&self, k: &str) -> anyhow::Result<String> {
        self.filled(k)
            .ok_or_else(|| service::invalid(format!("{k} is required")))
    }
    /// "a, b", one per line, or a real list. None when absent.
    fn list(&self, k: &str) -> Option<Vec<String>> {
        let parts: Vec<String> = match &self.0[k] {
            Value::String(s) if s.contains('\n') => s.lines().map(str::to_string).collect(),
            Value::String(s) => s.split(',').map(str::to_string).collect(),
            Value::Array(v) => v
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect(),
            _ => return None,
        };
        let clean = |s: &String| {
            s.trim()
                .trim_start_matches(['-', '*', '•'])
                .trim()
                .to_string()
        };
        Some(parts.iter().map(clean).filter(|s| !s.is_empty()).collect())
    }
    fn number(&self, k: &str) -> Option<f64> {
        self.filled(k)?.replace(',', ".").parse().ok()
    }
    fn id(&self) -> anyhow::Result<i64> {
        self.filled("id")
            .and_then(|s| s.trim_start_matches('#').parse().ok())
            .ok_or_else(|| service::invalid("id must be a number from a list tool"))
    }
}

/// "2026-12-25", "tomorrow", "next friday" -> a date after `today`.
fn parse_day(s: &str, today: NaiveDate) -> anyhow::Result<NaiveDate> {
    let l = s.trim().to_lowercase();
    if let Ok(d) = NaiveDate::parse_from_str(l.get(..10).unwrap_or(&l), "%Y-%m-%d") {
        return Ok(d);
    }
    let after = |n: i64| today + chrono::Duration::days(n);
    match l.as_str() {
        "today" | "tonight" => return Ok(today),
        "tomorrow" => return Ok(after(1)),
        "yesterday" => return Ok(after(-1)),
        _ => {}
    }
    let name = l.strip_prefix("next ").unwrap_or(&l);
    if name.len() >= 3
        && let Some(d) = (1..=7)
            .map(after)
            .find(|d| weekday_name(*d).starts_with(name))
    {
        return Ok(d);
    }
    Err(service::invalid(format!(
        "cannot read the date {s:?}: use YYYY-MM-DD"
    )))
}

/// Dates go back to the model with their weekday, so it never has to work it out.
fn spoken(d: NaiveDate) -> String {
    d.format("%Y-%m-%d (%A)").to_string()
}

enum Place {
    Inbox,
    Project(i64, String, String),
    Area(&'static str),
}

impl Place {
    fn name(&self) -> &str {
        match self {
            Place::Inbox => "Inbox",
            Place::Project(_, name, _) => name,
            Place::Area(a) => area_label(a),
        }
    }
    fn href(&self) -> String {
        match self {
            Place::Inbox => "/tasks?view=inbox".into(),
            Place::Project(_, _, slug) => format!("/projects/{slug}"),
            Place::Area(a) => format!("/area/{a}"),
        }
    }
}

async fn place(st: &AppState, name: &str) -> anyhow::Result<Place> {
    // a folder path ("Projects/Hud/HudAgents") means its last part
    let k = match_key(
        name.trim_end_matches('/')
            .rsplit('/')
            .next()
            .unwrap_or(name),
    );
    if matches!(k.as_str(), "" | "inbox" | "none") {
        return Ok(Place::Inbox);
    }
    let projects = queries::projects(&st.pool).await?;
    if let Some(p) = projects
        .iter()
        .find(|p| match_key(&p.name) == k || match_key(&p.slug) == k)
    {
        return Ok(Place::Project(p.id, p.name.clone(), p.slug.clone()));
    }
    if let Some((key, _)) = AREAS.iter().find(|(a, _)| *a == k && *a != "projects") {
        return Ok(Place::Area(key));
    }
    let known: Vec<&str> = projects
        .iter()
        .map(|p| p.name.as_str())
        .chain(AREAS.iter().map(|(_, l)| *l).filter(|l| *l != "Projects"))
        .collect();
    Err(service::invalid(format!(
        "no project or area called {name:?}. There are: {}",
        known.join(", ")
    )))
}

fn task_json(t: &TaskView) -> Value {
    let mut v =
        json!({ "id": t.id, "title": t.title, "status": t.status, "belongs_to": t.context });
    if let Some(d) = &t.due_date {
        v["due"] = NaiveDate::parse_from_str(d, "%Y-%m-%d").map_or(json!(d), |d| json!(spoken(d)));
        v["overdue"] = json!(t.overdue);
    }
    if let Some(time) = &t.due_time {
        v["time"] = json!(time);
    }
    if !t.notes.is_empty() {
        v["notes"] = json!(t.notes);
    }
    if !t.labels.is_empty() {
        v["labels"] = t.labels.iter().map(|l| l.name.as_str()).collect();
    }
    if let Some(p) = t.points {
        v["points"] = json!(p);
    }
    if let Some(b) = &t.blocked {
        v["blocked_by"] = json!(b);
    }
    if t.spent > 0 {
        v["time_spent"] = json!(focus::spent(t.spent));
    }
    if t.pomodoros.is_some() {
        v["focus_sessions"] = json!(t.plan_label());
    }
    if t.files > 0 {
        v["files"] = json!(t.files);
    }
    if t.checks > 0 {
        v["checklist"] = json!(format!("{} of {} done", t.checks_done, t.checks));
    }
    v
}

/// What a card has on its project's board, looked up by name.
#[derive(Default)]
struct OnBoard {
    column: Option<(i64, String)>,
    sprint: Option<Option<i64>>,
    labels: Option<Vec<i64>>,
}

async fn on_board(st: &AppState, project: Option<i64>, a: &Args<'_>) -> anyhow::Result<OnBoard> {
    let (column, sprint, labels) = (a.filled("column"), a.text("sprint"), a.list("labels"));
    let mut out = OnBoard::default();
    if column.is_none() && sprint.is_none() && labels.is_none() {
        return Ok(out);
    }
    let project = project.ok_or_else(|| {
        service::invalid("only tasks of a project have a column, a sprint or labels: set belongs_to to a project")
    })?;
    let (board, columns) = {
        let mut conn = st.pool.acquire().await?;
        let board = boards::root(&mut conn, project).await?;
        (board, boards::columns(&mut conn, board).await?)
    };
    let unknown = |what: &str, name: &str, known: Vec<&str>| {
        service::invalid(format!(
            "no {what} called {name:?}. There are: {}",
            known.join(", ")
        ))
    };
    if let Some(name) = column {
        let found = columns
            .iter()
            .find(|c| match_key(&c.name) == match_key(&name));
        let c = found.ok_or_else(|| {
            unknown(
                "column",
                &name,
                columns.iter().map(|c| c.name.as_str()).collect(),
            )
        })?;
        out.column = Some((c.id, c.name.clone()));
    }
    if let Some(name) = sprint {
        let open: Vec<boards::Sprint> = boards::sprints(&st.pool, board)
            .await?
            .into_iter()
            .filter(|s| s.closed_at.is_none())
            .collect();
        let day = today(st.cfg.tz).to_string();
        out.sprint = Some(match match_key(&name).as_str() {
            "" | "backlog" | "none" => None,
            key => {
                let current =
                    matches!(key, "current" | "currentsprint" | "active" | "now" | "this");
                let found = open.iter().find(|s| {
                    if current {
                        s.starts_on <= day
                    } else {
                        match_key(&s.name) == key
                    }
                });
                let names = open.iter().map(|s| s.name.as_str()).collect();
                Some(
                    found
                        .ok_or_else(|| unknown("open sprint", &name, names))?
                        .id,
                )
            }
        });
    }
    if let Some(names) = labels {
        let mut ids = vec![];
        for name in names {
            ids.push(
                boards::add_label(&st.pool, project, boards::LabelBody { name, color: None })
                    .await?,
            );
        }
        out.labels = Some(ids);
    }
    Ok(out)
}

async fn one_task(st: &AppState, id: i64, day: NaiveDate) -> anyhow::Result<TaskView> {
    let f = TaskFilter {
        id: Some(id),
        include_done: true,
        ..Default::default()
    };
    queries::tasks(&st.pool, &f, day)
        .await?
        .pop()
        .ok_or_else(|| service::missing("task"))
}

/// A task, archived or not.
async fn any_task(st: &AppState, id: i64, day: NaiveDate) -> anyhow::Result<(TaskView, bool)> {
    for archived in [false, true] {
        let f = TaskFilter {
            id: Some(id),
            include_done: true,
            archived,
            ..Default::default()
        };
        if let Some(t) = queries::tasks(&st.pool, &f, day).await?.pop() {
            return Ok((t, archived));
        }
    }
    Err(service::missing("task"))
}

async fn one_note(st: &AppState, want: &str) -> anyhow::Result<SqliteRow> {
    // as it was written first: a title may well contain a slash
    for name in [want, reading::plain_name(want)] {
        let found = sqlx::query(
            "SELECT id, apple_id, slug, title, folder_path, rel_path, modified_at FROM notes
              WHERE slug = ?1 OR title_key = ?2 ORDER BY slug = ?1 DESC LIMIT 1",
        )
        .bind(name)
        .bind(match_key(name))
        .fetch_optional(&st.pool)
        .await?;
        if let Some(r) = found {
            return Ok(r);
        }
    }
    Err(service::missing("note"))
}

/// The beginning of a text file on a card, which can be as big as it likes.
async fn start_of(path: &std::path::Path) -> Option<String> {
    let mut bytes = vec![];
    let file = tokio::fs::File::open(path).await.ok()?;
    file.take(MAX_FILE_CHARS as u64)
        .read_to_end(&mut bytes)
        .await
        .ok()?;
    let mut text = String::from_utf8_lossy(&bytes).into_owned();
    if bytes.len() == MAX_FILE_CHARS {
        text.push_str("… (the file goes on)");
    }
    Some(text)
}

async fn dispatch(st: &AppState, name: &str, a: Args<'_>) -> anyhow::Result<Outcome> {
    let pool = &st.pool;
    let day = today(st.cfg.tz);
    Ok(match name {
        "search_notes" => {
            let q = a.need("query")?;
            let hits = queries::search_notes(pool, &q, 8, true).await?;
            let found: Vec<Value> = hits
                .iter()
                .map(|h| {
                    json!({ "slug": h.slug, "title": h.title, "folder": h.folder,
                        "excerpt": h.snippet.replace(['\u{1}', '\u{2}'], "") })
                })
                .collect();
            Outcome::read(
                format!("Searched notes for “{q}”"),
                if found.is_empty() {
                    json!("Nothing found. Try other or fewer keywords.")
                } else {
                    json!(found)
                },
            )
        }

        "read_note" => {
            let want = a.filled("note").or_else(|| a.filled("slug"));
            let r = one_note(st, &want.unwrap_or_default()).await?;
            let title: String = r.get("title");
            let slug: String = r.get("slug");
            let text = read_markdown(&st.cfg.content_dir().join(r.get::<String, _>("rel_path")));
            let text =
                reading::with_transcripts(text, &reading::recordings(pool, r.get("id")).await?);
            let parts = reading::parts(&text);
            let part = match (a.number("part"), a.filled("about")) {
                (Some(n), _) if n >= 1.0 && n <= parts.len() as f64 => n as usize - 1,
                (Some(_), _) => {
                    return Err(service::invalid(format!(
                        "this note has {} part(s)",
                        parts.len()
                    )));
                }
                (None, Some(about)) => reading::part_about(&parts, &about).unwrap_or(0),
                (None, None) => 0,
            };
            let mut v = json!({ "slug": slug, "title": title, "folder": r.get::<String, _>("folder_path"),
                "modified": r.get::<String, _>("modified_at"),
                "can_be_changed": r.get::<Option<String>, _>("apple_id").is_none(),
                "text": parts[part] });
            let mut label = format!("Read “{title}”");
            if parts.len() > 1 {
                v["part"] = json!(format!(
                    "{} of {}. For the rest, call read_note again with part or about; do not go through all of them.",
                    part + 1,
                    parts.len()
                ));
                if a.filled("part").is_none() {
                    v["outline"] = json!(reading::outline(&parts));
                }
                label += &format!(", part {} of {}", part + 1, parts.len());
            }
            let mut o = Outcome::read(label, v);
            o.href = Some(format!("/wiki/{slug}"));
            o
        }

        "look_at_pictures" => {
            let (what, href, from) = if a.filled("task").is_some() {
                let id = a.number("task").map(|n| n as i64).unwrap_or_default();
                let t = any_task(st, id, day).await?.0;
                let seen = files::list(pool, id).await?;
                let from: Vec<_> = seen
                    .iter()
                    .filter(|f| f.width.is_some())
                    .filter_map(|f| {
                        let path = files::path(&st.cfg, &f.hash, files::Size::Original)?;
                        Some((f.name.clone(), path))
                    })
                    .collect();
                (t.title, t.context_href, from)
            } else {
                let r = one_note(st, &a.need("note")?).await?;
                let rows: Vec<(Option<String>, String)> = sqlx::query_as(
                    "SELECT title, media_path FROM attachments
                      WHERE note_id = ? AND kind = 'image' AND media_path IS NOT NULL ORDER BY id",
                )
                .bind(r.get::<i64, _>("id"))
                .fetch_all(pool)
                .await?;
                let from = rows
                    .into_iter()
                    .map(|(title, path)| {
                        let file = path.trim_start_matches("/media/");
                        (title.unwrap_or_default(), st.cfg.media_dir().join(file))
                    })
                    .collect();
                let slug: String = r.get("slug");
                (r.get("title"), format!("/wiki/{slug}"), from)
            };
            if from.is_empty() {
                return Err(service::invalid(format!("“{what}” has no pictures")));
            }
            let shown = &from[..from.len().min(PICTURES)];
            let made = futures_util::future::join_all(
                shown
                    .iter()
                    .map(|(_, path)| files::as_jpeg(path, PICTURE_SIDE)),
            )
            .await;
            let (mut names, mut pictures) = (vec![], vec![]);
            for ((name, _), jpeg) in shown.iter().zip(made) {
                match jpeg {
                    Ok(bytes) => {
                        names.push(name.as_str());
                        pictures.push(STANDARD.encode(bytes));
                    }
                    Err(e) => tracing::warn!("a picture of “{what}”: {e:#}"),
                }
            }
            if pictures.is_empty() {
                return Err(service::invalid("these pictures could not be read"));
            }
            let mut o = Outcome::read(
                match pictures.len() {
                    1 => format!("Looked at the picture in “{what}”"),
                    n => format!("Looked at {n} pictures in “{what}”"),
                },
                json!({ "pictures": names, "not_shown": from.len() - pictures.len(),
                    "where": "in the next message" }),
            );
            o.href = Some(href);
            o.pictures = pictures;
            o
        }

        "read_task" => {
            let id = a.id()?;
            let (t, archived) = any_task(st, id, day).await?;
            let when = |at: &str| {
                DateTime::parse_from_rfc3339(at)
                    .map(|t| {
                        t.with_timezone(&st.cfg.tz)
                            .format("%Y-%m-%d %H:%M")
                            .to_string()
                    })
                    .unwrap_or_default()
            };
            let mut v = task_json(&t);
            v["archived"] = json!(archived);
            let (created, completed): (String, Option<String>) =
                sqlx::query_as("SELECT created_at, completed_at FROM tasks WHERE id = ?")
                    .bind(id)
                    .fetch_one(pool)
                    .await?;
            let seconds = focus::spent_on(pool, id, Utc::now().timestamp_millis()).await?;
            v["created"] = json!(when(&created));
            if t.status == "done" {
                v["completed"] = json!(completed.as_deref().map(when));
            }
            if seconds > 0 {
                v["time_spent"] = json!(focus::spent(seconds));
            }
            let steps: Vec<(String, bool)> = sqlx::query_as(
                "SELECT text, done FROM checklist_items WHERE task_id = ? ORDER BY id",
            )
            .bind(id)
            .fetch_all(pool)
            .await?;
            if !steps.is_empty() {
                v["checklist"] = steps
                    .iter()
                    .map(|(text, done)| json!({ "step": text, "done": done }))
                    .collect();
            }
            let log: Vec<(String, String, String)> = sqlx::query_as(
                "SELECT at, kind, body FROM (SELECT * FROM task_log WHERE task_id = ? ORDER BY id DESC LIMIT 60) ORDER BY id",
            )
            .bind(id)
            .fetch_all(pool)
            .await?;
            for (kind, name) in [("comment", "comments"), ("moved", "history")] {
                let lines: Vec<String> = log
                    .iter()
                    .filter(|(_, k, _)| k == kind)
                    .map(|(at, _, body)| format!("{}: {body}", when(at)))
                    .collect();
                if !lines.is_empty() {
                    v[name] = json!(lines);
                }
            }
            let mut attached = vec![];
            for f in files::list(pool, id).await? {
                let mut file = json!({ "name": f.name, "type": f.mime });
                if f.mime == "text/plain"
                    && let Some(path) = files::path(&st.cfg, &f.hash, files::Size::Original)
                {
                    file["text"] = json!(start_of(&path).await);
                } else if f.width.is_some() {
                    file["to_see_it"] = json!("look_at_pictures");
                }
                attached.push(file);
            }
            if !attached.is_empty() {
                v["files"] = json!(attached);
            }
            let mut o = Outcome::read(format!("Read “{}”", t.title), v);
            o.href = Some(t.context_href);
            o
        }

        "read_focus" => {
            let to = match a.filled("to") {
                Some(d) => parse_day(&d, day)?,
                None => day,
            };
            let from = match a.filled("from") {
                Some(d) => parse_day(&d, day)?,
                None => to - chrono::Duration::days(6),
            };
            let rows: Vec<(String, i64, bool, Option<String>)> = sqlx::query_as(
                "SELECT l.ended_at, l.seconds, l.finished, t.title
                   FROM focus_log l LEFT JOIN tasks t ON t.id = l.task_id
                  WHERE l.ended_at >= ? AND l.ended_at < ? ORDER BY l.ended_at",
            )
            // a day more on both sides: these are in UTC
            .bind((from - chrono::Duration::days(1)).to_string())
            .bind((to + chrono::Duration::days(2)).to_string())
            .fetch_all(pool)
            .await?;
            let mut days: BTreeMap<String, (i64, i64)> = BTreeMap::new();
            let mut tasks: BTreeMap<String, (i64, i64)> = BTreeMap::new();
            let mut total = 0;
            for (ended, seconds, finished, task) in rows {
                let Ok(at) = DateTime::parse_from_rfc3339(&ended) else {
                    continue;
                };
                let on = at.with_timezone(&st.cfg.tz).date_naive();
                if on < from || on > to {
                    continue;
                }
                total += seconds;
                let task = task.unwrap_or_else(|| "no task".into());
                for sum in [
                    days.entry(on.to_string()).or_default(),
                    tasks.entry(task).or_default(),
                ] {
                    sum.0 += seconds;
                    sum.1 += i64::from(finished);
                }
            }
            let list = |m: &BTreeMap<String, (i64, i64)>| -> Value {
                m.iter()
                    .map(|(k, (s, n))| json!({ "of": k, "time": focus::spent(*s), "finished_sessions": n }))
                    .collect()
            };
            let now = focus::timer(pool, st.cfg.tz, Utc::now().timestamp_millis()).await?;
            Outcome::read(
                "Looked at the focus timer",
                json!({ "from": from.to_string(), "to": to.to_string(), "total": focus::spent(total),
                    "per_day": list(&days), "per_task": list(&tasks),
                    "timer_now": now.phase.map(|p| json!({
                        "phase": if p == "focus" { "focus" } else { "break" }, "running": now.running,
                        "minutes_left": now.left.max(0) / 60_000, "task": now.task.map(|t| t.title) })) }),
            )
        }

        "list_tasks" => {
            let view = a.filled("view").unwrap_or_else(|| "open".into());
            let at = match a.filled("belongs_to") {
                Some(n) => Some(place(st, &n).await?),
                None => None,
            };
            let q = a.filled("query");
            let mut f = TaskFilter {
                q: q.clone(),
                limit: Some(60),
                ..Default::default()
            };
            match view.as_str() {
                "today" => f.today = Some(day),
                "inbox" => f.inbox = true,
                "done" => f.status = Some("done".into()),
                "archived" => (f.archived, f.include_done) = (true, true),
                _ => {}
            }
            match &at {
                Some(Place::Project(id, ..)) => {
                    let all = queries::projects(pool).await?;
                    f.project_ids = Some(queries::project_family(&all, *id));
                }
                Some(Place::Area(k)) => f.area = Some(k.to_string()),
                Some(Place::Inbox) => f.inbox = true,
                None => {}
            }
            let list = queries::tasks(pool, &f, day).await?;
            let mut label = match view.as_str() {
                "today" => "Looked at today’s tasks".to_string(),
                "inbox" => "Looked at the inbox".to_string(),
                "done" => "Looked at finished tasks".to_string(),
                "archived" => "Looked at archived tasks".to_string(),
                _ => "Looked at open tasks".to_string(),
            };
            if let Some(p) = &at {
                label += &format!(" in {}", p.name());
            }
            if let Some(q) = q {
                label += &format!(" matching “{q}”");
            }
            let result = if list.is_empty() {
                json!("No tasks match.")
            } else {
                list.iter().map(task_json).collect()
            };
            Outcome::read(label, result)
        }

        "create_task" => {
            let title = a.need("title")?;
            let at = place(st, &a.text("belongs_to").unwrap_or_default()).await?;
            let due = match a.filled("due_date") {
                Some(d) => Some(parse_day(&d, day)?),
                None => None,
            };
            let project = if let Place::Project(id, ..) = &at {
                Some(*id)
            } else {
                None
            };
            let card = on_board(st, project, &a).await?;
            let id = service::tasks::create(
                pool,
                NewTask {
                    title,
                    notes: a.filled("notes").unwrap_or_default(),
                    project_id: project,
                    area: if let Place::Area(k) = &at {
                        Some(k.to_string())
                    } else {
                        None
                    },
                    status: a.filled("status"),
                    due_date: due.map(|d| d.to_string()),
                    due_time: a.filled("due_time"),
                    column_id: card.column.map(|c| c.0),
                    sprint_id: card.sprint.flatten(),
                    points: a.number("points"),
                    pomodoros: None,
                    labels: card.labels.unwrap_or_default(),
                    checklist: a.list("checklist").unwrap_or_default(),
                },
            )
            .await?;
            let t = one_task(st, id, day).await?;
            Outcome::change(
                format!("Added “{}” to {}", t.title, at.name()),
                at.href(),
                json!({ "created": task_json(&t) }),
                Undo::DeleteTask { id },
            )
        }

        "update_task" => {
            let id = a.id()?;
            let before = service::tasks::snapshot(pool, id).await?;
            let old = one_task(st, id, day).await?;
            let mut p = TaskPatch {
                title: a.filled("title"),
                notes: a.text("notes"),
                status: a.filled("status").filter(|s| *s != old.status),
                due_time: a.text("due_time").map(Some),
                blocked: a.text("blocked_by").map(Some),
                points: a.text("points").map(|_| a.number("points")),
                ..Default::default()
            };
            if let Some(d) = a.text("due_date") {
                p.due_date = Some(match a.filled("due_date") {
                    Some(_) => Some(parse_day(&d, day)?.to_string()),
                    None => None,
                });
            }
            if let Some(n) = a.text("belongs_to") {
                match place(st, &n).await? {
                    Place::Inbox => (p.project_id, p.area) = (Some(None), Some(None)),
                    Place::Project(pid, ..) => p.project_id = Some(Some(pid)),
                    Place::Area(k) => p.area = Some(Some(k.to_string())),
                }
            }
            let project = match (p.project_id, &p.area) {
                (_, Some(Some(_))) => None,
                (Some(new), _) => new,
                _ => old.project_id,
            };
            let card = on_board(st, project, &a).await?;
            (p.sprint_id, p.labels) = (card.sprint, card.labels);
            let moved = card.column.map(|(id, name)| {
                p.column_id = Some(Some(id));
                p.status = None; // the column decides
                name
            });
            let status = p.status.clone();
            let warning = service::tasks::update(pool, id, p).await?;
            let t = one_task(st, id, day).await?;
            let verb = match status.as_deref() {
                Some("done") => "Completed",
                Some("doing") => "Started",
                Some(_) => "Reopened",
                None => "Updated",
            };
            Outcome::change(
                match moved {
                    Some(column) => format!("Moved “{}” to {column}", t.title),
                    None => format!("{verb} “{}”", t.title),
                },
                t.context_href.clone(),
                json!({ "updated": task_json(&t), "warning": warning }),
                Undo::PatchTask {
                    id,
                    patch: Box::new(before),
                },
            )
        }

        "delete_task" => {
            let id = a.id()?;
            let t = one_task(st, id, day).await?;
            service::tasks::delete(pool, id).await?;
            Outcome::change(
                format!("Deleted “{}”", t.title),
                t.context_href,
                json!({ "deleted": t.title }),
                Undo::RestoreTask { id },
            )
        }

        "read_board" => {
            let Place::Project(id, name, slug) = place(st, &a.need("project")?).await? else {
                return Err(service::invalid("only projects have a board"));
            };
            let (board, columns) = {
                let mut conn = pool.acquire().await?;
                let board = boards::root(&mut conn, id).await?;
                (board, boards::columns(&mut conn, board).await?)
            };
            let sprints = boards::sprints(pool, board).await?;
            let all = queries::projects(pool).await?;
            let f = TaskFilter {
                project_ids: Some(queries::project_family(&all, id)),
                include_done: true,
                by_position: true,
                ..Default::default()
            };
            let cards = queries::tasks(pool, &f, day).await?;
            let sprint_of = |c: &TaskView| sprints.iter().find(|s| Some(s.id) == c.sprint_id);
            let columns: Vec<Value> = columns
                .iter()
                .map(|col| {
                    let here: Vec<&TaskView> = cards
                        .iter()
                        .filter(|c| boards::column_for(&columns, &c.status, c.column_id).is_some_and(|x| x.id == col.id))
                        .collect();
                    // finished work adds up: its newest few are enough
                    let shown = if col.status == "done" { 8 } else { 60 };
                    let list: Vec<Value> = here[here.len().saturating_sub(shown)..]
                        .iter()
                        .map(|c| {
                            let mut v = task_json(c);
                            if let Some(s) = sprint_of(c) {
                                v["sprint"] = json!(s.name);
                            }
                            v
                        })
                        .collect();
                    json!({ "column": col.name, "means": col.status, "limit": col.wip_limit, "count": here.len(), "cards": list })
                })
                .collect();
            let (open, closed): (Vec<_>, Vec<_>) =
                sprints.iter().partition(|s| s.closed_at.is_none());
            let sprint_json = |s: &&boards::Sprint| {
                let mine: Vec<&TaskView> =
                    cards.iter().filter(|c| c.sprint_id == Some(s.id)).collect();
                json!({ "name": s.name, "goal": s.goal, "from": s.starts_on, "to": s.ends_on, "cards": mine.len(),
                        "done": mine.iter().filter(|c| c.status == "done").count(),
                        "current": s.closed_at.is_none() && s.starts_on <= day.to_string() })
            };
            let open: Vec<Value> = open.iter().map(sprint_json).collect();
            // by date, so these are the latest
            let closed: Vec<Value> = closed[closed.len().saturating_sub(6)..]
                .iter()
                .map(sprint_json)
                .collect();
            let mut o = Outcome::read(
                format!("Looked at the {name} board"),
                json!({ "project": name, "columns": columns, "open_sprints": open, "closed_sprints": closed }),
            );
            o.href = Some(format!("/projects/{slug}"));
            o
        }

        "read_expenses" => {
            let month = match a.filled("month") {
                Some(m) => Some(
                    Month::parse(&m).ok_or_else(|| service::invalid("month must be YYYY-MM"))?,
                ),
                None => None,
            };
            let Some(r) = report::load(pool, None, month, day).await? else {
                return Ok(Outcome::read(
                    "Looked at the expenses",
                    json!("No expenses yet. They are uploaded on the Expenses page."),
                ));
            };
            let money = |c: i64| (c as f64 / 100.0).round();
            let categories: Vec<Value> = r
                .rows
                .iter()
                .map(|x| {
                    json!({ "category": x.category.name, "spent": money(x.now), "usual": x.usual.map(money),
                        "budget": x.category.budget.map(money) })
                })
                .collect();
            let mut o = Outcome::read(
                format!("Looked at the expenses of {}", r.month.long()),
                json!({ "month": r.month.long(), "month_is_over": r.month < Month::of(day), "currency": r.currency,
                    "spent": money(r.spent), "usual_per_month": r.usual.map(money), "usual_by_this_day": r.usual_by_today.map(money),
                    "income": money(r.income), "categories": categories,
                    "where_to_save": r.tips.iter().map(|t| format!("{}. {}", t.title, t.detail)).collect::<Vec<_>>(),
                    "regular_payments": r.regular.iter().map(|p| json!({ "to": p.name, "amount": p.amount as f64 / 100.0,
                        "every": if p.yearly { "year" } else { "month" } })).collect::<Vec<_>>(),
                    "spent_per_month": r.window.iter().zip(&r.totals).map(|(m, t)| json!({ "month": m.to_string(), "spent": money(*t) })).collect::<Vec<_>>() }),
            );
            o.href = Some(format!("/expenses?month={}", r.month));
            o
        }

        "search_payments" => {
            let to = match a.filled("to") {
                Some(d) => parse_day(&d, day)?,
                None => day,
            };
            let from = match a.filled("from") {
                Some(d) => parse_day(&d, day)?,
                None => Month::of(to).plus(-11).first_day(),
            };
            let (query, category) = (
                a.filled("query").unwrap_or_default(),
                a.filled("category").unwrap_or_default(),
            );
            let found = report::search(pool, &query, &category, from, to).await?;
            let what = [query, category]
                .into_iter()
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join(", ");
            Outcome::read(
                if what.is_empty() {
                    "Looked through the payments".into()
                } else {
                    format!("Looked for payments: {what}")
                },
                if found.is_empty() {
                    json!("No payments match. Categories are listed by read_expenses.")
                } else {
                    json!({ "from": from.to_string(), "to": to.to_string(), "found": found })
                },
            )
        }

        "list_events" => {
            let from = parse_day(&a.filled("from").unwrap_or_else(|| "today".into()), day)?;
            let to = match a.filled("to") {
                Some(t) => parse_day(&t, from)?,
                None => from,
            };
            let now = Utc::now().with_timezone(&st.cfg.tz).naive_local();
            let list = queries::events_between(pool, from, to, now, 60).await?;
            let label = if from == to {
                format!("Checked the calendar for {}", from.format("%a %-d %b"))
            } else {
                format!(
                    "Checked the calendar, {} to {}",
                    from.format("%-d %b"),
                    to.format("%-d %b")
                )
            };
            let events: Vec<Value> = list
                .iter()
                .map(|e| {
                    json!({ "day": e.day, "time": e.time, "title": e.title,
                        "calendar": e.calendar, "location": e.location })
                })
                .collect();
            Outcome::read(
                label,
                if events.is_empty() {
                    json!("No appointments.")
                } else {
                    json!(events)
                },
            )
        }

        "write_note" => {
            let text = a.need("markdown")?;
            match a.filled("note") {
                None => {
                    let title = a.need("title")?;
                    let folder = a.filled("folder").unwrap_or_default();
                    let slug = notes::create(&st.cfg, pool, &title, &folder, &text).await?;
                    Outcome::change(
                        format!("Wrote the note “{title}”"),
                        format!("/wiki/{slug}"),
                        json!({ "created": slug }),
                        Undo::DeleteNote { slug },
                    )
                }
                Some(slug) => {
                    let old = notes::get(&st.cfg, pool, &slug).await?;
                    let title = a.filled("title").unwrap_or_else(|| old.title.clone());
                    let append = matches!(&a.0["append"], Value::Bool(true))
                        || a.filled("append").as_deref() == Some("true");
                    let text = if append {
                        format!("{}\n\n{text}", old.markdown.trim_end())
                    } else {
                        text
                    };
                    notes::update(&st.cfg, pool, &slug, &title, &text).await?;
                    Outcome::change(
                        format!("Updated the note “{title}”"),
                        format!("/wiki/{slug}"),
                        json!({ "updated": slug }),
                        Undo::RewriteNote {
                            slug,
                            title: old.title,
                            markdown: old.markdown,
                        },
                    )
                }
            }
        }

        "list_library" => {
            let kind = a.filled("kind");
            let like = a.filled("query").map(|q| format!("%{q}%"));
            let rows = sqlx::query(
                "SELECT i.id, i.kind, i.title, i.year, i.creator, i.genres, i.status, i.runtime, i.overview,
                        i.summary, n.title AS note, COALESCE(i.user_score, i.note_score) AS score
                   FROM library_items i LEFT JOIN notes n ON n.id = i.note_id
                  WHERE (?1 IS NULL OR i.kind = ?1) AND (?2 IS NULL OR i.status = ?2)
                    AND (?3 IS NULL OR i.title LIKE ?3 OR i.creator LIKE ?3 OR i.genres LIKE ?3)
                  ORDER BY score DESC, i.title LIMIT 80",
            )
            .bind(&kind)
            .bind(a.filled("status"))
            .bind(like)
            .fetch_all(pool)
            .await?;
            let text = |r: &SqliteRow, k: &str| r.get::<Option<String>, _>(k);
            let items: Vec<Value> = rows
                .iter()
                .map(|r| {
                    let mut v = json!({ "id": r.get::<i64, _>("id"), "kind": text(r, "kind"), "title": text(r, "title"),
                        "year": text(r, "year"), "by": text(r, "creator"), "genres": text(r, "genres"),
                        "status": text(r, "status"), "score": r.get::<Option<f64>, _>("score") });
                    if rows.len() <= 5 {
                        v["about"] = json!(text(r, "overview"));
                        v["runtime"] = json!(text(r, "runtime"));
                        v["what_andrei_thought"] = json!(text(r, "summary"));
                        // there it may say more
                        v["note"] = json!(text(r, "note"));
                    }
                    v
                })
                .collect();
            Outcome::read(
                match kind.as_deref() {
                    Some("film") => "Looked through the films",
                    Some("tv") => "Looked through the TV shows",
                    Some("book") => "Looked through the books",
                    _ => "Looked through the library",
                },
                if items.is_empty() {
                    json!("No titles match.")
                } else {
                    json!(items)
                },
            )
        }

        "save_library_item" => {
            let mut patch = ItemPatch {
                status: a.filled("status").map(Some),
                summary: a.filled("summary").map(Some),
                ..Default::default()
            };
            if a.filled("score").is_some() {
                let score = a.number("score");
                patch.user_score = Some(Some(
                    score.ok_or_else(|| service::invalid("score must be a number"))?,
                ));
            }
            let (id, new) = match a.filled("id") {
                Some(_) => (a.id()?, false),
                None => service::library::create(pool, &a.need("kind")?, &a.need("title")?).await?,
            };
            let before = service::library::snapshot(pool, id).await?;
            if let Err(e) = service::library::update(pool, id, patch).await {
                if new {
                    service::library::delete(pool, id).await?;
                }
                return Err(e);
            }
            if new {
                // poster and details arrive on their own; don't hold up the answer
                let (cfg, pool) = (st.cfg.clone(), pool.clone());
                tokio::spawn(async move {
                    if let Err(e) = crate::sync::library::fetch_metadata(&cfg, &pool, 5).await {
                        tracing::warn!("library metadata: {e:#}");
                    }
                });
            }
            let title: String = sqlx::query_scalar("SELECT title FROM library_items WHERE id = ?")
                .bind(id)
                .fetch_one(pool)
                .await?;
            Outcome::change(
                if new {
                    format!("Added “{title}” to the library")
                } else {
                    format!("Updated “{title}”")
                },
                format!("/library/{id}"),
                json!({ "saved": title, "id": id, "was_new": new }),
                if new {
                    Undo::DeleteItem { id }
                } else {
                    Undo::PatchItem { id, patch: before }
                },
            )
        }

        other => {
            return Err(service::invalid(format!(
                "there is no tool called {other:?}"
            )));
        }
    })
}

/// Weekday and date for the system prompt.
pub fn today_line(day: NaiveDate) -> String {
    let week: Vec<String> = (1..=7)
        .map(|n| day + chrono::Duration::days(n))
        .map(|d| format!("{} {}", d.format("%a"), d.day()))
        .collect();
    format!("Today is {}. Next days: {}.", spoken(day), week.join(", "))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn days() {
        let thu = NaiveDate::from_ymd_opt(2026, 12, 24).unwrap();
        let ok = |s: &str| parse_day(s, thu).unwrap().to_string();
        assert_eq!(ok("2027-01-02"), "2027-01-02");
        assert_eq!(ok("2027-01-02T09:00"), "2027-01-02");
        assert_eq!(ok("Tomorrow"), "2026-12-25");
        assert_eq!(ok("next Monday"), "2026-12-28");
        assert_eq!(ok("thu"), "2026-12-31");
        assert!(parse_day("soon", thu).is_err());
        assert!(parse_day("mâine", thu).is_err());
    }

    #[test]
    fn every_tool_in_the_list_exists() {
        let names: Vec<&str> = SPECS
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["function"]["name"].as_str().unwrap())
            .collect();
        assert_eq!(names.len(), 16);
        let src = include_str!("tools.rs");
        for n in names {
            assert!(
                src.contains(&format!("\"{n}\" => {{")),
                "{n} has no handler"
            );
        }
    }

    #[tokio::test]
    async fn change_and_undo_round_trips() {
        let (_dir, st) = AppState::for_tests().await;
        sqlx::query("INSERT INTO projects (id, slug, name, folder_path, tag_key) VALUES (1,'hud-agents','HudAgents','Projects/HudAgents','hudagents')")
            .execute(&st.pool)
            .await
            .unwrap();
        let call = |name: &str, arguments: Value| ToolCall {
            id: "c".into(),
            name: name.into(),
            arguments,
        };

        let made = run(&st, &call("create_task", json!({ "title": "Solder", "belongs_to": "Projects/hud agents", "due_date": "tomorrow" })))
            .await
            .ok()
            .unwrap();
        let id = made.result["created"]["id"].as_i64().unwrap();
        assert_eq!(made.result["created"]["belongs_to"], "HudAgents");

        // ids arrive as strings often enough
        let done = run(
            &st,
            &call(
                "update_task",
                json!({ "id": id.to_string(), "status": "done", "due_date": "" }),
            ),
        )
        .await
        .ok()
        .unwrap();
        assert_eq!(done.label, "Completed “Solder”");
        undo(&st, done.undo.unwrap()).await.unwrap();
        let back = service::tasks::snapshot(&st.pool, id).await.unwrap();
        assert_eq!(back.status.as_deref(), Some("todo"));
        assert!(matches!(back.due_date, Some(Some(_))));

        undo(&st, made.undo.unwrap()).await.unwrap();
        assert!(service::tasks::snapshot(&st.pool, id).await.is_err());

        // refusals explain themselves
        let e = run(
            &st,
            &call("create_task", json!({ "title": "x", "belongs_to": "Nope" })),
        )
        .await
        .err()
        .unwrap();
        assert!(e.contains("HudAgents"), "{e}");
        let e = run(&st, &call("list_tasks", Value::String("{broken".into())))
            .await
            .err()
            .unwrap();
        assert!(e.contains("JSON"));

        // a rejected edit must not leave a half-made title behind
        let e = run(
            &st,
            &call(
                "save_library_item",
                json!({ "title": "Dune", "kind": "book", "score": 50 }),
            ),
        )
        .await;
        assert!(e.is_err());
        let n: i64 = sqlx::query_scalar("SELECT count(*) FROM library_items")
            .fetch_one(&st.pool)
            .await
            .unwrap();
        assert_eq!(n, 0);
    }

    #[tokio::test]
    async fn cards_and_spending() {
        let (_dir, st) = AppState::for_tests().await;
        sqlx::query("INSERT INTO projects (id, slug, name, folder_path, tag_key) VALUES (1,'hud','Hud','Projects/Hud','hud')")
            .execute(&st.pool)
            .await
            .unwrap();
        let st = &st;
        let call = |name: &'static str, arguments: Value| async move {
            run(
                st,
                &ToolCall {
                    id: "c".into(),
                    name: name.into(),
                    arguments,
                },
            )
            .await
            .map_err(|e| e.to_string())
        };
        let made = call(
            "create_task",
            json!({ "title": "Lens", "belongs_to": "Hud", "column": "doing", "labels": "Optics, Urgent", "points": "3", "checklist": "- ask\n- pay" }),
        )
        .await
        .ok()
        .unwrap();
        let t = &made.result["created"];
        assert_eq!(
            (&t["status"], &t["points"], &t["checklist"]),
            (&json!("doing"), &json!(3.0), &json!("0 of 2 done"))
        );
        assert_eq!(t["labels"], json!(["Optics", "Urgent"]));

        let id = &t["id"];
        let moved = call(
            "update_task",
            json!({ "id": id, "column": "Done", "status": "todo", "blocked_by": "customs" }),
        )
        .await
        .ok()
        .unwrap();
        assert_eq!(moved.label, "Moved “Lens” to Done");
        assert_eq!(moved.result["updated"]["status"], "done"); // the column decides
        undo(st, moved.undo.unwrap()).await.unwrap();
        let board = call("read_board", json!({ "project": "hud" }))
            .await
            .ok()
            .unwrap()
            .result;
        assert_eq!(board["columns"][1]["cards"][0]["title"], "Lens");
        assert!(board["columns"][1]["cards"][0].get("blocked_by").is_none());

        // refusals name what there is
        let e = call("update_task", json!({ "id": id, "column": "Shipping" }))
            .await
            .err()
            .unwrap();
        assert!(e.contains("Doing"), "{e}");
        let e = call("create_task", json!({ "title": "x", "sprint": "current" }))
            .await
            .err()
            .unwrap();
        assert!(e.contains("project"), "{e}");

        let none = call("read_expenses", json!({})).await.ok().unwrap().result;
        assert!(none.as_str().unwrap().contains("No expenses yet"));
        for (day, amount) in [("2026-01-04", 12.5), ("2026-02-04", 30.0)] {
            let e =
                json!({ "day": day, "amount": amount, "description": "Cafe", "category": "Food" });
            service::expenses::create(&st.pool, serde_json::from_value(e).unwrap())
                .await
                .unwrap();
        }
        let r = call("read_expenses", json!({ "month": "2026-02" }))
            .await
            .ok()
            .unwrap()
            .result;
        assert_eq!(
            (&r["spent"], &r["categories"][0]["category"]),
            (&json!(30.0), &json!("Food"))
        );
        let r = call(
            "search_payments",
            json!({ "query": "cafe", "from": "2026-01-01", "to": "2026-12-31" }),
        )
        .await
        .ok()
        .unwrap()
        .result;
        assert_eq!(r["found"][0]["total"], 42.5);
    }

    #[tokio::test]
    async fn recordings_and_long_notes_are_within_reach() {
        let (_dir, st) = AppState::for_tests().await;
        let st = &st;
        let call = |name: &'static str, arguments: Value| async move {
            run(
                st,
                &ToolCall {
                    id: "c".into(),
                    name: name.into(),
                    arguments,
                },
            )
            .await
        };
        let long = format!(
            "{}\n\nThe end is about pinning.",
            "Filler line.\n".repeat(3000)
        );
        for (title, text) in [
            ("Seneca", "![New Recording](/media/a.m4a)"),
            ("Long", &long),
        ] {
            call("write_note", json!({ "title": title, "markdown": text }))
                .await
                .ok()
                .unwrap();
        }
        sqlx::query("INSERT INTO attachments (apple_id, note_id, kind, uti, media_path, title, transcript, transcript_source)
                     SELECT 'a', id, 'audio', 'x', '/media/a.m4a', 'New Recording', 'We learn how to die', 'whisper' FROM notes WHERE slug = 'seneca'")
            .execute(&st.pool)
            .await
            .unwrap();
        let found = async || {
            call("search_notes", json!({ "query": "learn die" }))
                .await
                .ok()
                .unwrap()
                .result
        };
        assert!(found().await.is_string(), "not in the index yet");
        crate::sync::notes::reindex_if_old(&st.cfg, &st.pool)
            .await
            .unwrap();
        assert_eq!(found().await[0]["slug"], "seneca");

        let r = call("read_note", json!({ "note": "Seneca (1 recording)" }))
            .await
            .ok()
            .unwrap()
            .result;
        assert_eq!(
            r["text"].as_str().unwrap().trim(),
            "[Recording “New Recording”, transcript: We learn how to die]"
        );
        assert!(r.get("part").is_none());
        let first = call("read_note", json!({ "note": "long" }))
            .await
            .ok()
            .unwrap();
        assert_eq!(first.label, "Read “Long”, part 1 of 3");
        let about = call("read_note", json!({ "note": "long", "about": "pinning" }))
            .await
            .ok()
            .unwrap();
        assert_eq!(about.label, "Read “Long”, part 3 of 3");
        assert!(about.result["text"].as_str().unwrap().contains("pinning"));
        assert!(
            call("read_note", json!({ "note": "long", "part": 4 }))
                .await
                .is_err()
        );
        assert!(
            call("look_at_pictures", json!({ "note": "long" }))
                .await
                .is_err()
        );

        let index = reading::index(&st.pool).await.unwrap();
        assert_eq!(index, "\n- no folder: Long; Seneca (1 recording)");
        let page = reading::describe_page(&st.pool, "Seneca (/wiki/seneca)".into())
            .await
            .unwrap();
        assert!(
            page.starts_with("the note “Seneca” (1 recording)."),
            "{page}"
        );
        for other in ["Tasks (/tasks)", "Wiki (/wiki)", "All (/wiki/special/all)"] {
            let same = reading::describe_page(&st.pool, other.into())
                .await
                .unwrap();
            assert_eq!(same, other);
        }
    }

    #[tokio::test]
    async fn one_task_in_full_and_the_focus_timer() {
        let (_dir, st) = AppState::for_tests().await;
        let st = &st;
        let call = |name: &'static str, arguments: Value| async move {
            run(
                st,
                &ToolCall {
                    id: "c".into(),
                    name: name.into(),
                    arguments,
                },
            )
            .await
        };
        let made = call(
            "create_task",
            json!({ "title": "Lens", "checklist": "ask\npay" }),
        )
        .await
        .ok()
        .unwrap();
        let id = made.result["created"]["id"].as_i64().unwrap();
        for sql in [
            "INSERT INTO task_log (task_id, kind, body) VALUES (?, 'comment', 'Ships on Friday')",
            "INSERT INTO focus_log (task_id, ended_at, seconds, finished) VALUES (?, strftime('%Y-%m-%dT%H:%M:%SZ','now'), 1500, 1)",
            "UPDATE tasks SET archived_at = '2026-01-01T00:00:00Z' WHERE id = ?",
        ] {
            sqlx::query(sql).bind(id).execute(&st.pool).await.unwrap();
        }
        let t = call("read_task", json!({ "id": id }))
            .await
            .ok()
            .unwrap()
            .result;
        assert_eq!(t["archived"], true);
        assert_eq!(t["checklist"][1], json!({ "step": "pay", "done": false }));
        assert!(
            t["comments"][0]
                .as_str()
                .unwrap()
                .ends_with(": Ships on Friday")
        );
        assert_eq!(t["time_spent"], "25 min");
        let list = call("list_tasks", json!({ "view": "archived" }))
            .await
            .ok()
            .unwrap();
        assert_eq!(list.result[0]["title"], "Lens");

        let f = call("read_focus", json!({})).await.ok().unwrap().result;
        assert_eq!(
            (&f["total"], &f["timer_now"]),
            (&json!("25 min"), &Value::Null)
        );
        assert_eq!(
            f["per_task"][0],
            json!({ "of": "Lens", "time": "25 min", "finished_sessions": 1 })
        );
    }

    #[test]
    fn pictures_are_only_offered_to_models_that_see() {
        let has = |vision| specs(vision).to_string().contains("look_at_pictures");
        assert!(has(true) && !has(false));
    }
}
