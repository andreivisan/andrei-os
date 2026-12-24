//! A project's pages (board, backlog, progress, notes) and the JSON API behind
//! them.

use askama::Template;
use axum::Json;
use axum::extract::{Path, Query, State};
use chrono::{Duration, NaiveDate};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::Row;

use super::AppState;
use super::error::{ApiError, not_found};
use super::pages::{Layout, PageResult, html, layout};
use super::queries::{self, NoteCard, ProjectView, TaskFilter, TaskView, project_family};
use crate::service::boards::{
    self, CheckPatch, ColumnPatch, Label, LabelBody, NewColumn, Sprint, SprintBody,
};
use crate::service::{self, files, focus, invalid};
use crate::time::today;

// ------------------------------------------------------------------ pages

pub struct ColumnView {
    pub id: i64,
    pub name: String,
    pub status: String,
    pub limit: Option<i64>,
    pub cards: Vec<TaskView>,
    /// Finished long ago, so not among `cards`.
    pub older: usize,
    pub points: String,
}

/// A "done" column shows this many of its cards, the last ones finished.
const DONE_SHOWN: usize = 40;

impl ColumnView {
    pub fn total(&self) -> usize {
        self.cards.len() + self.older
    }
    pub fn over(&self) -> bool {
        self.limit.is_some_and(|l| self.total() as i64 > l)
    }
    /// Keep the page small however many years of work are in here.
    fn trim(&mut self) {
        if self.status != "done" || self.cards.len() <= DONE_SHOWN + DONE_SHOWN / 4 {
            return;
        }
        let mut days: Vec<Option<String>> =
            self.cards.iter().map(|c| c.completed_at.clone()).collect();
        days.sort_unstable_by(|a, b| b.cmp(a));
        let oldest = days.swap_remove(DONE_SHOWN - 1);
        let all = self.cards.len();
        self.cards.retain(|c| c.completed_at >= oldest);
        self.older = all - self.cards.len();
    }
}

pub struct SprintView {
    pub sprint: Sprint,
    /// "14 – 27 Dec"
    pub dates: String,
    /// "3 days left"
    pub when: String,
    pub active: bool,
    pub cards: Vec<TaskView>,
    pub done: usize,
    pub percent: i64,
    pub points: String,
}

/// A chart's column. `parts` are (height in %, colour slot), bottom first.
pub struct Bar {
    pub label: String,
    pub value: String,
    pub height: f64,
}

pub struct Burndown {
    pub title: String,
    /// Points of the lines, in a 100 x 100 box, y down.
    pub actual: String,
    pub area: String,
    pub ideal: String,
    pub days: Vec<BurnDay>,
    pub ticks: Vec<(f64, String)>,
    pub unit: &'static str,
    pub dot: Option<(f64, f64, String)>,
}

pub struct BurnDay {
    pub label: String,
    pub left: Option<String>,
    pub ideal: String,
    pub tick: bool,
}

pub struct Progress {
    pub open: usize,
    pub blocked: Vec<TaskView>,
    pub finished: i64,
    pub finished_before: i64,
    /// Focused in the last seven days.
    pub focused: String,
    pub sessions: i64,
    pub cycle: Option<String>,
    pub weeks: Vec<Bar>,
    pub weeks_max: String,
    pub velocity: Vec<Bar>,
    pub velocity_max: String,
    pub burndown: Option<Burndown>,
}

#[derive(Template)]
#[template(path = "project.html")]
pub struct ProjectTpl {
    layout: Layout,
    view: &'static str,
    project: ProjectView,
    this_project: Option<i64>,
    parent: Option<ProjectView>,
    children: Vec<ProjectView>,
    columns: Vec<ColumnView>,
    labels: Vec<Label>,
    /// Sprints that are not finished, for the board's filter.
    open_sprints: Vec<Sprint>,
    sprint: String,
    active: Option<SprintView>,
    sprints: Vec<SprintView>,
    backlog: Vec<TaskView>,
    archived: Vec<TaskView>,
    closed: Vec<Sprint>,
    progress: Option<Progress>,
    own_notes: Vec<NoteCard>,
    related: Vec<NoteCard>,
}

#[derive(Deserialize)]
pub struct ProjectQ {
    view: Option<String>,
    sprint: Option<String>,
    /// Also the cards finished long ago.
    #[serde(default)]
    all: bool,
}

pub async fn project(
    State(st): State<AppState>,
    Path(slug): Path<String>,
    Query(q): Query<ProjectQ>,
) -> PageResult {
    let lay = layout(&st, "projects", "").await?;
    let project = lay
        .projects
        .iter()
        .find(|p| p.slug == slug)
        .cloned()
        .ok_or_else(|| not_found("Project"))?;
    let family = project_family(&lay.projects, project.id);
    let day = today(st.cfg.tz);
    let view = match q.view.as_deref() {
        Some("backlog") => "backlog",
        Some("progress") => "progress",
        Some("notes") => "notes",
        _ => "board",
    };
    let (board, columns) = {
        let mut conn = st.pool.acquire().await?;
        let board = boards::root(&mut conn, project.id).await?;
        (board, boards::columns(&mut conn, board).await?)
    };
    let all_sprints = boards::sprints(&st.pool, board).await?;
    let cards = if view == "notes" {
        vec![]
    } else {
        let f = TaskFilter {
            project_ids: Some(family.clone()),
            include_done: true,
            by_position: true,
            ..Default::default()
        };
        queries::tasks(&st.pool, &f, day).await?
    };
    let open: Vec<&Sprint> = all_sprints
        .iter()
        .filter(|s| s.closed_at.is_none())
        .collect();
    let mut t = ProjectTpl {
        view,
        this_project: Some(project.id),
        parent: project
            .parent_id
            .and_then(|pid| lay.projects.iter().find(|p| p.id == pid).cloned()),
        children: lay
            .projects
            .iter()
            .filter(|p| p.parent_id == Some(project.id))
            .cloned()
            .collect(),
        columns: vec![],
        labels: boards::labels(&st.pool, board).await?,
        open_sprints: open.iter().map(|s| (*s).clone()).collect(),
        sprint: q.sprint.unwrap_or_default(),
        active: open
            .iter()
            .map(|s| sprint_view(s, &cards, day))
            .find(|s| s.active),
        sprints: vec![],
        backlog: vec![],
        archived: vec![],
        closed: vec![],
        progress: None,
        own_notes: vec![],
        related: vec![],
        layout: Layout {
            title: project.name.clone(),
            project: project.id,
            ..lay
        },
        project,
    };
    match view {
        "board" => {
            let wanted: Option<Option<i64>> = match t.sprint.as_str() {
                "" => None,
                "none" => Some(None),
                s => s.parse().ok().map(Some),
            };
            let mut views: Vec<ColumnView> = columns
                .iter()
                .map(|c| ColumnView {
                    id: c.id,
                    name: c.name.clone(),
                    status: c.status.clone(),
                    limit: c.wip_limit,
                    cards: vec![],
                    older: 0,
                    points: String::new(),
                })
                .collect();
            for card in cards
                .into_iter()
                .filter(|c| wanted.is_none_or(|w| c.sprint_id == w))
            {
                let at = boards::column_for(&columns, &card.status, card.column_id).map(|c| c.id);
                if let Some(v) = views.iter_mut().find(|v| Some(v.id) == at) {
                    v.cards.push(card);
                }
            }
            for v in &mut views {
                v.points = points_of(v.cards.iter());
                if !q.all {
                    v.trim();
                }
            }
            t.columns = views;
        }
        "backlog" => {
            t.sprints = open.iter().map(|s| sprint_view(s, &cards, day)).collect();
            t.closed = all_sprints
                .iter()
                .filter(|s| s.closed_at.is_some())
                .rev()
                .cloned()
                .collect();
            // a card can still point at a finished sprint, or at another board's
            let planned = |c: &TaskView| open.iter().any(|s| Some(s.id) == c.sprint_id);
            t.backlog = cards
                .iter()
                .filter(|c| c.status != "done" && !planned(c))
                .cloned()
                .collect();
            let f = TaskFilter {
                project_ids: Some(family),
                include_done: true,
                archived: true,
                ..Default::default()
            };
            t.archived = queries::tasks(&st.pool, &f, day).await?;
        }
        "progress" => t.progress = Some(progress(&st, &family, &all_sprints, &cards, day).await?),
        _ => {
            t.own_notes = queries::project_notes(&st.pool, &family).await?;
            t.related = queries::related_notes(&st.pool, &family, &t.project.name).await?;
        }
    }
    html(t)
}

fn number(n: f64) -> String {
    ((n * 10.0).round() / 10.0).to_string()
}

fn points_of<'a>(cards: impl Iterator<Item = &'a TaskView>) -> String {
    let sum: f64 = cards.filter_map(|c| c.points).sum();
    if sum > 0.0 {
        number(sum)
    } else {
        String::new()
    }
}

fn date(s: &str) -> NaiveDate {
    s.parse().unwrap_or_default()
}

fn sprint_view(s: &Sprint, cards: &[TaskView], today: NaiveDate) -> SprintView {
    let (from, to) = (date(&s.starts_on), date(&s.ends_on));
    let days = |n: i64| {
        if n == 1 {
            "1 day".to_string()
        } else {
            format!("{n} days")
        }
    };
    let active = s.closed_at.is_none() && from <= today;
    let when = if today < from {
        format!("starts in {}", days((from - today).num_days()))
    } else if today > to {
        format!("{} over", days((today - to).num_days()))
    } else if today == to {
        "last day".into()
    } else {
        format!("{} left", days((to - today).num_days()))
    };
    let mine: Vec<TaskView> = cards
        .iter()
        .filter(|c| c.sprint_id == Some(s.id))
        .cloned()
        .collect();
    let done = mine.iter().filter(|c| c.status == "done").count();
    let start = if from.format("%b").to_string() == to.format("%b").to_string() {
        "%-d"
    } else {
        "%-d %b"
    };
    SprintView {
        dates: format!("{} – {}", from.format(start), to.format("%-d %b")),
        when,
        active,
        done,
        percent: (done * 100).checked_div(mine.len()).unwrap_or(0) as i64,
        points: points_of(mine.iter()),
        cards: mine,
        sprint: s.clone(),
    }
}

// ------------------------------------------------------------------ progress

/// A round number at or above `max`, to end an axis on.
fn ceiling(max: f64) -> f64 {
    if max <= 4.0 {
        return max.ceil().max(1.0);
    }
    let unit = 10f64.powf(max.log10().floor());
    [1.0, 1.2, 1.6, 2.0, 3.0, 4.0, 5.0, 6.0, 8.0, 10.0]
        .into_iter()
        .map(|m| m * unit)
        .find(|v| *v >= max)
        .unwrap_or(max)
}

fn bars(values: Vec<(String, f64)>) -> (Vec<Bar>, String) {
    let top = ceiling(values.iter().map(|v| v.1).fold(0.0, f64::max));
    let bars = values
        .into_iter()
        .map(|(label, v)| Bar {
            label,
            value: number(v),
            height: v / top * 100.0,
        })
        .collect();
    (bars, number(top))
}

/// Everything counted from the cards themselves, archived ones included.
async fn progress(
    st: &AppState,
    family: &[i64],
    sprints: &[Sprint],
    cards: &[TaskView],
    day: NaiveDate,
) -> anyhow::Result<Progress> {
    struct Done {
        day: NaiveDate,
        started: Option<NaiveDate>,
    }
    let local = |s: Option<String>| {
        let t = chrono::DateTime::parse_from_rfc3339(&s?).ok()?;
        Some(t.with_timezone(&st.cfg.tz).date_naive())
    };
    let ids = family
        .iter()
        .map(i64::to_string)
        .collect::<Vec<_>>()
        .join(",");
    let sql = format!(
        "SELECT completed_at, started_at, sprint_id, points, status FROM tasks
          WHERE project_id IN ({ids}) AND deleted_at IS NULL"
    );
    let rows = sqlx::query(sqlx::AssertSqlSafe(sql))
        .fetch_all(&st.pool)
        .await?;
    let mut finished = vec![];
    // (sprint, points, finished on)
    let mut in_sprint: Vec<(i64, Option<f64>, Option<NaiveDate>)> = vec![];
    for r in &rows {
        let done = (r.get::<String, _>("status") == "done")
            .then(|| local(r.get("completed_at")))
            .flatten();
        if let Some(s) = r.get("sprint_id") {
            in_sprint.push((s, r.get("points"), done));
        }
        if let Some(d) = done {
            finished.push(Done {
                day: d,
                started: local(r.get("started_at")),
            });
        }
    }
    let between = |from: i64, to: i64| {
        finished
            .iter()
            .filter(|d| (from..to).contains(&(day - d.day).num_days()))
            .count() as i64
    };

    // weeks start on Monday
    let monday = day
        - Duration::days(i64::from(
            chrono::Datelike::weekday(&day).num_days_from_monday(),
        ));
    let weeks = (0..8)
        .rev()
        .map(|n| {
            let from = monday - Duration::weeks(n);
            let count = finished
                .iter()
                .filter(|d| d.day >= from && d.day < from + Duration::weeks(1))
                .count();
            (from.format("%-d %b").to_string(), count as f64)
        })
        .collect();
    let (weeks, weeks_max) = bars(weeks);

    let mut cycles: Vec<i64> = finished
        .iter()
        .filter(|d| (day - d.day).num_days() < 90)
        .filter_map(|d| Some((d.day - d.started?).num_days().max(0)))
        .collect();
    cycles.sort_unstable();
    let cycle = cycles.get(cycles.len() / 2).map(|d| match d {
        0 => "same day".to_string(),
        1 => "1 day".into(),
        n => format!("{n} days"),
    });

    let sql = format!(
        "SELECT COALESCE(sum(seconds), 0), COALESCE(sum(finished), 0) FROM focus_log
          WHERE task_id IN (SELECT id FROM tasks WHERE project_id IN ({ids})) AND ended_at >= ?"
    );
    let (focus_seconds, sessions): (i64, i64) = sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(crate::time::iso_utc(chrono::Utc::now() - Duration::days(7)))
        .fetch_one(&st.pool)
        .await?;

    let size = |s: i64, only_done: bool| -> f64 {
        let mine = in_sprint.iter().filter(|(id, ..)| *id == s);
        let any_points = mine.clone().any(|(_, p, _)| p.is_some());
        mine.filter(|(.., d)| !only_done || d.is_some())
            .map(|(_, p, _)| if any_points { p.unwrap_or(0.0) } else { 1.0 })
            .sum()
    };
    let closed: Vec<&Sprint> = sprints.iter().filter(|s| s.closed_at.is_some()).collect();
    let recent = closed[closed.len().saturating_sub(8)..].iter();
    let (velocity, velocity_max) =
        bars(recent.map(|s| (s.name.clone(), size(s.id, true))).collect());

    let shown = sprints
        .iter()
        .find(|s| s.closed_at.is_none() && date(&s.starts_on) <= day)
        .or(closed.last().copied());
    let burndown = shown.filter(|s| size(s.id, false) > 0.0).map(|s| {
        let mine: Vec<_> = in_sprint.iter().filter(|(id, ..)| *id == s.id).collect();
        let points = mine.iter().any(|(_, p, _)| p.is_some());
        let items: Vec<(f64, Option<NaiveDate>)> = mine
            .iter()
            .map(|(_, p, d)| (if points { p.unwrap_or(0.0) } else { 1.0 }, *d))
            .collect();
        burn(s, &items, if points { "points" } else { "cards" }, day)
    });

    Ok(Progress {
        open: cards.iter().filter(|c| c.status != "done").count(),
        blocked: cards
            .iter()
            .filter(|c| c.blocked.is_some() && c.status != "done")
            .cloned()
            .collect(),
        finished: between(0, 7),
        finished_before: between(7, 14),
        focused: focus::spent(focus_seconds),
        sessions,
        cycle,
        weeks,
        weeks_max,
        velocity,
        velocity_max,
        burndown,
    })
}

/// Work left at the end of each day of the sprint, next to an even pace.
fn burn(
    s: &Sprint,
    items: &[(f64, Option<NaiveDate>)],
    unit: &'static str,
    today: NaiveDate,
) -> Burndown {
    let (from, to) = (date(&s.starts_on), date(&s.ends_on));
    let total: f64 = items.iter().map(|i| i.0).sum();
    let top = ceiling(total);
    let length = (to - from).num_days().max(0) + 1;
    // day 0 is the start, before any work
    let x = |n: i64| n as f64 / length as f64 * 100.0;
    let y = |v: f64| 100.0 - v / top * 100.0;
    let left = |n: i64| {
        let end = from + Duration::days(n - 1);
        total
            - items
                .iter()
                .filter(|(_, d)| d.is_some_and(|d| n > 0 && d <= end))
                .map(|i| i.0)
                .sum::<f64>()
    };
    let last_known = ((today - from).num_days() + 1).clamp(0, length);
    let line: Vec<(f64, f64)> = (0..=last_known).map(|n| (x(n), y(left(n)))).collect();
    let path = |p: &[(f64, f64)]| {
        p.iter()
            .map(|(x, y)| format!("{x:.2},{y:.2}"))
            .collect::<Vec<_>>()
            .join(" ")
    };
    let end = line.last().copied().unwrap_or((0.0, y(total)));
    let every = (length / 6).max(1);
    Burndown {
        title: s.name.clone(),
        area: format!("0,100 {} {:.2},100", path(&line), end.0),
        actual: path(&line),
        ideal: format!("0,{:.2} 100,100", y(total)),
        days: (1..=length)
            .map(|n| BurnDay {
                label: (from + Duration::days(n - 1)).format("%-d %b").to_string(),
                left: (n <= last_known).then(|| number(left(n))),
                ideal: number(total * (length - n) as f64 / length as f64),
                tick: (n - 1) % every == 0,
            })
            .collect(),
        ticks: [0.0, 0.5, 1.0]
            .map(|f| (100.0 - f * 100.0, number(top * f)))
            .to_vec(),
        unit,
        dot: Some((end.0, end.1, number(left(last_known)))),
    }
}

// ------------------------------------------------------------------ API

type ApiResult = Result<Json<Value>, ApiError>;

fn ok() -> ApiResult {
    Ok(Json(json!({ "ok": true })))
}

/// Everything the card editor shows, including what its board offers.
pub async fn card(State(st): State<AppState>, Path(id): Path<i64>) -> ApiResult {
    let day = today(st.cfg.tz);
    let mut found = None;
    for archived in [false, true] {
        let f = TaskFilter {
            id: Some(id),
            include_done: true,
            archived,
            ..Default::default()
        };
        if let Some(t) = queries::tasks(&st.pool, &f, day).await?.pop() {
            found = Some((t, archived));
            break;
        }
    }
    let (task, archived) = found.ok_or_else(|| service::missing("task"))?;
    let board = match task.project_id {
        Some(p) => Some(board_json(&st, p).await?),
        None => None,
    };
    let column = board
        .as_ref()
        .and_then(|(cols, _)| boards::column_for(cols, &task.status, task.column_id).map(|c| c.id));
    let checklist: Vec<Value> = sqlx::query("SELECT id, text, done FROM checklist_items WHERE task_id = ? ORDER BY id")
        .bind(id)
        .fetch_all(&st.pool)
        .await?
        .iter()
        .map(|r| json!({ "id": r.get::<i64, _>("id"), "text": r.get::<String, _>("text"), "done": r.get::<bool, _>("done") }))
        .collect();
    let when = |at: String| {
        chrono::DateTime::parse_from_rfc3339(&at)
            .map(|t| {
                t.with_timezone(&st.cfg.tz)
                    .format("%-d %b %H:%M")
                    .to_string()
            })
            .unwrap_or_default()
    };
    let log: Vec<Value> = sqlx::query("SELECT id, at, kind, body FROM task_log WHERE task_id = ? ORDER BY id DESC LIMIT 100")
        .bind(id)
        .fetch_all(&st.pool)
        .await?
        .iter()
        .map(|r| json!({ "id": r.get::<i64, _>("id"), "at": when(r.get("at")), "kind": r.get::<String, _>("kind"), "body": r.get::<String, _>("body") }))
        .collect();
    let (created, focused): (String, i64) = sqlx::query_as(
        "SELECT created_at, (SELECT COALESCE(sum(seconds), 0) FROM focus_log WHERE task_id = tasks.id) FROM tasks WHERE id = ?",
    )
    .bind(id)
    .fetch_one(&st.pool)
    .await?;
    Ok(Json(json!({
        "task": task, "archived": archived, "column": column, "board": board.map(|b| b.1),
        "checklist": checklist, "log": log, "created": when(created),
        "files": files::list(&st.pool, id).await?, "focused": (focused > 0).then(|| focus::spent(focused)),
    })))
}

async fn board_json(st: &AppState, project: i64) -> anyhow::Result<(Vec<boards::Column>, Value)> {
    let (board, columns) = {
        let mut conn = st.pool.acquire().await?;
        let board = boards::root(&mut conn, project).await?;
        (board, boards::columns(&mut conn, board).await?)
    };
    let sprints: Vec<Sprint> = boards::sprints(&st.pool, board)
        .await?
        .into_iter()
        .filter(|s| s.closed_at.is_none())
        .collect();
    let v = json!({ "id": board, "columns": columns, "labels": boards::labels(&st.pool, board).await?, "sprints": sprints });
    Ok((columns, v))
}

pub async fn copy(State(st): State<AppState>, Path(id): Path<i64>) -> ApiResult {
    Ok(Json(
        json!({ "id": service::tasks::copy(&st.pool, id).await? }),
    ))
}

#[derive(Deserialize)]
pub struct Text {
    text: String,
}

pub async fn add_check(
    State(st): State<AppState>,
    Path(id): Path<i64>,
    Json(b): Json<Text>,
) -> ApiResult {
    Ok(Json(
        json!({ "id": boards::add_check(&st.pool, id, &b.text).await? }),
    ))
}
pub async fn update_check(
    State(st): State<AppState>,
    Path(id): Path<i64>,
    Json(p): Json<CheckPatch>,
) -> ApiResult {
    boards::update_check(&st.pool, id, p).await?;
    ok()
}
pub async fn delete_check(State(st): State<AppState>, Path(id): Path<i64>) -> ApiResult {
    boards::delete_check(&st.pool, id).await?;
    ok()
}
pub async fn add_comment(
    State(st): State<AppState>,
    Path(id): Path<i64>,
    Json(b): Json<Text>,
) -> ApiResult {
    Ok(Json(
        json!({ "id": boards::add_comment(&st.pool, id, &b.text).await? }),
    ))
}
pub async fn delete_comment(State(st): State<AppState>, Path(id): Path<i64>) -> ApiResult {
    boards::delete_comment(&st.pool, id).await?;
    ok()
}

pub async fn add_column(
    State(st): State<AppState>,
    Path(id): Path<i64>,
    Json(c): Json<NewColumn>,
) -> ApiResult {
    Ok(Json(
        json!({ "id": boards::add_column(&st.pool, id, c).await? }),
    ))
}
pub async fn update_column(
    State(st): State<AppState>,
    Path(id): Path<i64>,
    Json(p): Json<ColumnPatch>,
) -> ApiResult {
    boards::update_column(&st.pool, id, p).await?;
    ok()
}
pub async fn delete_column(State(st): State<AppState>, Path(id): Path<i64>) -> ApiResult {
    boards::delete_column(&st.pool, id).await?;
    ok()
}
pub async fn archive_cards(State(st): State<AppState>, Path(id): Path<i64>) -> ApiResult {
    Ok(Json(
        json!({ "ids": boards::archive_cards(&st.pool, id).await? }),
    ))
}

pub async fn add_label(
    State(st): State<AppState>,
    Path(id): Path<i64>,
    Json(l): Json<LabelBody>,
) -> ApiResult {
    Ok(Json(
        json!({ "id": boards::add_label(&st.pool, id, l).await? }),
    ))
}
pub async fn update_label(
    State(st): State<AppState>,
    Path(id): Path<i64>,
    Json(l): Json<LabelBody>,
) -> ApiResult {
    boards::update_label(&st.pool, id, l).await?;
    ok()
}
pub async fn delete_label(State(st): State<AppState>, Path(id): Path<i64>) -> ApiResult {
    boards::delete_label(&st.pool, id).await?;
    ok()
}

pub async fn add_sprint(
    State(st): State<AppState>,
    Path(id): Path<i64>,
    Json(s): Json<SprintBody>,
) -> ApiResult {
    Ok(Json(
        json!({ "id": boards::add_sprint(&st.pool, id, s).await? }),
    ))
}
pub async fn update_sprint(
    State(st): State<AppState>,
    Path(id): Path<i64>,
    Json(s): Json<SprintBody>,
) -> ApiResult {
    boards::update_sprint(&st.pool, id, s).await?;
    ok()
}
pub async fn delete_sprint(State(st): State<AppState>, Path(id): Path<i64>) -> ApiResult {
    boards::delete_sprint(&st.pool, id).await?;
    ok()
}

#[derive(Deserialize)]
pub struct Close {
    /// Where unfinished cards go: a sprint's id, or null for the backlog.
    next: Option<i64>,
}

pub async fn close_sprint(
    State(st): State<AppState>,
    Path(id): Path<i64>,
    Json(c): Json<Close>,
) -> ApiResult {
    if c.next == Some(id) {
        return Err(invalid("a sprint cannot continue into itself").into());
    }
    Ok(Json(
        json!({ "moved": boards::close_sprint(&st.pool, id, c.next).await? }),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn axis_ends_on_a_round_number() {
        for (max, want) in [
            (0.0, 1.0),
            (3.0, 3.0),
            (7.0, 8.0),
            (13.0, 16.0),
            (21.0, 30.0),
            (41.0, 50.0),
            (100.0, 100.0),
            (730.0, 800.0),
        ] {
            assert_eq!(ceiling(max), want, "{max}");
        }
    }

    #[test]
    fn burndown_counts_what_is_left_at_the_end_of_each_day() {
        let s = Sprint {
            id: 1,
            name: "One".into(),
            goal: String::new(),
            starts_on: "2026-12-14".into(),
            ends_on: "2026-12-17".into(),
            closed_at: None,
        };
        let d = |s: &str| Some(date(s));
        // finished before the sprint began, on its first day, and not yet
        let items = [(2.0, d("2026-12-10")), (3.0, d("2026-12-14")), (5.0, None)];
        let b = burn(&s, &items, "points", date("2026-12-15"));
        let left: Vec<Option<&str>> = b.days.iter().map(|d| d.left.as_deref()).collect();
        assert_eq!(left, [Some("5"), Some("5"), None, None]);
        assert_eq!(b.days[3].ideal, "0");
        assert_eq!(b.actual, "0.00,0.00 25.00,50.00 50.00,50.00");
        assert_eq!(b.dot.unwrap().2, "5");
    }
}
