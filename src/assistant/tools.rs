//! What the model can do: look things up, and change what the UI can change.
//!
//! Local models get types and dates wrong now and then, so arguments are read
//! leniently and every refusal says what to do instead. Each change comes with
//! the step that reverts it, which is what the Undo button runs.

use std::sync::LazyLock;

use chrono::{Datelike, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::Row;

use super::provider::ToolCall;
use crate::expenses::{Month, report};
use crate::model::{AREAS, area_label};
use crate::service::{self, boards, library::ItemPatch, notes, tasks::NewTask, tasks::TaskPatch};
use crate::sync::notes::read_markdown;
use crate::text::match_key;
use crate::time::{today, weekday_name};
use crate::web::AppState;
use crate::web::queries::{self, TaskFilter, TaskView};

/// Longest note text handed to the model at once.
const MAX_NOTE_CHARS: usize = 16_000;

pub static SPECS: LazyLock<Value> = LazyLock::new(|| {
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
            "Full-text search over all notes. Use short keywords, not a sentence.",
            json!({ "query": s("keywords") }),
            json!(["query"])
        ),
        tool(
            "read_note",
            "Read one whole note.",
            json!({ "note": s("slug or exact title") }),
            json!(["note"])
        ),
        tool(
            "list_tasks",
            "List tasks with their ids.",
            json!({
                "view": choice("open = everything not done, with future due dates (coming up, this week); today = only due today, overdue or in progress",
                    json!(["today", "open", "inbox", "done"])),
                "belongs_to": s("only this project or area"),
                "query": s("only tasks containing this text"),
            }),
            json!(["view"])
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
            "Films, TV shows and books, with ids, scores and status.",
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
}

impl Outcome {
    fn read(label: impl Into<String>, result: Value) -> Self {
        Self {
            result,
            label: label.into(),
            href: None,
            undo: None,
        }
    }
    fn change(label: String, href: String, result: Value, undo: Undo) -> Self {
        Self {
            result,
            label,
            href: Some(href),
            undo: Some(undo),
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
    if !t.focus_label().is_empty() {
        v["focus_sessions"] = json!(t.focus_label());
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
            let want = a
                .filled("note")
                .or_else(|| a.filled("slug"))
                .unwrap_or_default();
            let r = sqlx::query(
                "SELECT id, apple_id, slug, title, folder_path, rel_path, modified_at FROM notes
                  WHERE slug = ?1 OR title_key = ?2 ORDER BY slug = ?1 DESC LIMIT 1",
            )
            .bind(&want)
            .bind(match_key(&want))
            .fetch_optional(pool)
            .await?
            .ok_or_else(|| service::missing("note"))?;
            let title: String = r.get("title");
            let slug: String = r.get("slug");
            let mut text =
                read_markdown(&st.cfg.content_dir().join(r.get::<String, _>("rel_path")));
            let recordings: Vec<String> = sqlx::query_scalar(
                "SELECT transcript FROM attachments WHERE note_id = ? AND transcript IS NOT NULL",
            )
            .bind(r.get::<i64, _>("id"))
            .fetch_all(pool)
            .await?;
            for t in recordings {
                text.push_str("\n\nTranscript of a recording in this note:\n");
                text.push_str(&t);
            }
            let cut = text.char_indices().nth(MAX_NOTE_CHARS).map(|(i, _)| i);
            if let Some(i) = cut {
                text.truncate(i);
            }
            let mut o = Outcome::read(
                format!("Read “{title}”"),
                json!({ "slug": slug, "title": title, "folder": r.get::<String, _>("folder_path"),
                    "modified": r.get::<String, _>("modified_at"),
                    "can_be_changed": r.get::<Option<String>, _>("apple_id").is_none(),
                    "text": text, "cut_short": cut.is_some() }),
            );
            o.href = Some(format!("/wiki/{slug}"));
            o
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
            let sprints: Vec<Value> = sprints
                .iter()
                .filter(|s| s.closed_at.is_none())
                .map(|s| {
                    let mine: Vec<&TaskView> = cards.iter().filter(|c| c.sprint_id == Some(s.id)).collect();
                    json!({ "name": s.name, "goal": s.goal, "from": s.starts_on, "to": s.ends_on, "cards": mine.len(),
                        "done": mine.iter().filter(|c| c.status == "done").count(),
                        "current": s.starts_on <= day.to_string() })
                })
                .collect();
            let mut o = Outcome::read(
                format!("Looked at the {name} board"),
                json!({ "project": name, "columns": columns, "open_sprints": sprints }),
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
                "SELECT id, kind, title, year, creator, genres, status, COALESCE(user_score, note_score) AS score
                   FROM library_items
                  WHERE (?1 IS NULL OR kind = ?1) AND (?2 IS NULL OR status = ?2)
                    AND (?3 IS NULL OR title LIKE ?3 OR creator LIKE ?3 OR genres LIKE ?3)
                  ORDER BY score DESC, title LIMIT 80",
            )
            .bind(&kind)
            .bind(a.filled("status"))
            .bind(like)
            .fetch_all(pool)
            .await?;
            let text = |r: &sqlx::sqlite::SqliteRow, k: &str| r.get::<Option<String>, _>(k);
            let items: Vec<Value> = rows
                .iter()
                .map(|r| {
                    json!({ "id": r.get::<i64, _>("id"), "kind": text(r, "kind"), "title": text(r, "title"),
                        "year": text(r, "year"), "by": text(r, "creator"), "genres": text(r, "genres"),
                        "status": text(r, "status"), "score": r.get::<Option<f64>, _>("score") })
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
        assert_eq!(names.len(), 13);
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
}
