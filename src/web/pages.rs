use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::LazyLock;

use askama::Template;
use axum::extract::{Path, Query, State};
use axum::http::{StatusCode, header};
use axum::response::{Html, IntoResponse, Redirect, Response};
use chrono::{Timelike, Utc};
use serde::Deserialize;
use sqlx::Row;

use super::AppState;
use super::error::{PageError, not_found};
use super::queries::{
    self, EventView, NoteCard, ProjectView, TaskFilter, TaskView, project_family, setting, tasks,
};
use crate::model::{AREAS, STATUSES, area_label};
use crate::render::{MediaInfo, RenderCtx, TocEntry, render};
use crate::sync::notes::read_markdown;
use crate::text::{hash_hex, match_key, slugify};
use crate::time::today;

pub type PageResult = Result<Response, PageError>;

pub fn html<T: Template>(t: T) -> PageResult {
    Ok(Html(t.render()?).into_response())
}

// ------------------------------------------------------------------ layout

pub struct Layout {
    pub active: &'static str,
    pub title: String,
    pub projects: Vec<ProjectView>,
    pub areas: Vec<(&'static str, &'static str)>,
    pub last_sync: String,
    pub sync_ok: bool,
    /// The project being shown, 0 on other pages.
    pub project: i64,
    /// Changes with the stylesheet or script, so browsers can cache both forever.
    pub assets: &'static str,
    /// The focus timer, as JSON.
    pub timer: String,
}

pub async fn layout(
    st: &AppState,
    active: &'static str,
    title: impl Into<String>,
) -> Result<Layout, PageError> {
    let last = async {
        let last: Option<(String, bool)> =
            sqlx::query_as("SELECT finished_at, ok FROM sync_runs ORDER BY id DESC LIMIT 1")
                .fetch_optional(&st.pool)
                .await?;
        Ok(last)
    };
    let (projects, last, timer) = tokio::try_join!(
        queries::projects(&st.pool),
        last,
        super::focus::state_json(st)
    )?;
    let (last_sync, sync_ok) = match last {
        Some((at, ok)) => {
            let label = chrono::DateTime::parse_from_rfc3339(&at)
                .map(|d| {
                    let local = d.with_timezone(&st.cfg.tz);
                    if local.date_naive() == today(st.cfg.tz) {
                        format!("Synced {}", local.format("%H:%M"))
                    } else {
                        format!("Synced {}", local.format("%-d %b %H:%M"))
                    }
                })
                .unwrap_or_else(|_| "Synced".into());
            (label, ok)
        }
        None => ("Not synced yet".into(), true),
    };
    Ok(Layout {
        active,
        title: title.into(),
        projects,
        areas: AREAS
            .iter()
            .filter(|(k, _)| *k != "projects")
            .copied()
            .collect(),
        last_sync,
        sync_ok,
        project: 0,
        assets: &ASSETS,
        timer,
    })
}

// ------------------------------------------------------------------ static

const STYLES: &str = include_str!("../../static/styles.css");
/// Plain scripts that share one scope, in the order the page loads them.
const SCRIPTS: &[(&str, &str)] = &[
    ("app.js", include_str!("../../static/app.js")),
    ("board.js", include_str!("../../static/board.js")),
    ("files.js", include_str!("../../static/files.js")),
    ("focus.js", include_str!("../../static/focus.js")),
    ("voice.js", include_str!("../../static/voice.js")),
    ("expenses.js", include_str!("../../static/expenses.js")),
];
static ASSETS: LazyLock<String> = LazyLock::new(|| {
    let all: Vec<&str> = SCRIPTS.iter().map(|(_, s)| *s).chain([STYLES]).collect();
    hash_hex(&all)
});

/// For addresses that change when their content does.
pub const IMMUTABLE: &str = "public, max-age=31536000, immutable";

#[derive(Deserialize)]
pub struct Version {
    v: Option<String>,
}

fn asset(content_type: &'static str, body: &'static str, version: Option<String>) -> Response {
    let current = version.as_deref() == Some(ASSETS.as_str());
    let cache = if current { IMMUTABLE } else { "no-cache" };
    (
        [
            (header::CONTENT_TYPE, content_type),
            (header::CACHE_CONTROL, cache),
        ],
        body,
    )
        .into_response()
}

pub async fn styles(Query(q): Query<Version>) -> Response {
    asset("text/css; charset=utf-8", STYLES, q.v)
}
pub async fn script(Path(name): Path<String>, Query(q): Query<Version>) -> Response {
    match SCRIPTS.iter().find(|(n, _)| *n == name) {
        Some((_, body)) => asset("text/javascript; charset=utf-8", body, q.v),
        None => not_found("File").into_response(),
    }
}
pub async fn favicon() -> impl IntoResponse {
    (
        [(header::CONTENT_TYPE, "image/svg+xml")],
        include_str!("../../static/favicon.svg"),
    )
}

pub async fn fallback_404() -> PageError {
    super::error::not_found("Page")
}

// ------------------------------------------------------------------ dashboard

pub struct Focus {
    pub label: String,
    pub href: String,
    pub sub: String,
}

pub struct FocusOption {
    pub value: String,
    pub label: String,
    pub selected: bool,
}

#[derive(Template)]
#[template(path = "dashboard.html")]
pub struct DashboardTpl {
    layout: Layout,
    greeting: &'static str,
    date_label: String,
    tasks: Vec<TaskView>,
    /// The next tasks with a date, after today.
    coming_up: Vec<TaskView>,
    events: Vec<EventView>,
    upcoming: Vec<EventView>,
    focus: Option<Focus>,
    focus_options: Vec<FocusOption>,
    focus_auto: bool,
    inbox_count: i64,
    article_count: i64,
    /// Spent this month, and how that compares.
    spending: Option<(String, String)>,
}

pub async fn dashboard(State(st): State<AppState>) -> PageResult {
    let tz = st.cfg.tz;
    let now = Utc::now().with_timezone(&tz);
    let day = now.date_naive();
    let greeting = match now.hour() {
        5..=11 => "Good morning",
        12..=17 => "Good afternoon",
        _ => "Good evening",
    };
    let due_today = TaskFilter {
        today: Some(day),
        ..Default::default()
    };
    let next = TaskFilter {
        after: Some(day),
        status: Some("todo".into()),
        limit: Some(5),
        ..Default::default()
    };
    let (today_tasks, coming_up) = tokio::try_join!(
        tasks(&st.pool, &due_today, day),
        tasks(&st.pool, &next, day)
    )?;
    let events = queries::events_between(&st.pool, day, day, now.naive_local(), 50).await?;
    let upcoming = if events.iter().all(|e| e.all_day) {
        let next: Vec<EventView> = queries::events_between(
            &st.pool,
            day + chrono::Duration::days(1),
            day + chrono::Duration::days(14),
            now.naive_local(),
            3,
        )
        .await?;
        next
    } else {
        vec![]
    };
    let (focus, focus_options, focus_auto) = learning_focus(&st).await?;
    let inbox_count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM tasks WHERE deleted_at IS NULL AND archived_at IS NULL AND status <> 'done' AND project_id IS NULL AND area IS NULL",
    )
    .fetch_one(&st.pool)
    .await?;
    let article_count: i64 = sqlx::query_scalar("SELECT count(*) FROM notes")
        .fetch_one(&st.pool)
        .await?;
    html(DashboardTpl {
        layout: layout(&st, "dashboard", "Dashboard").await?,
        greeting,
        date_label: now.format("%A, %-d %B").to_string(),
        tasks: today_tasks,
        coming_up,
        events,
        upcoming,
        focus,
        focus_options,
        focus_auto,
        inbox_count,
        article_count,
        spending: super::expenses::summary(&st, day).await?,
    })
}

/// The current learning focus: set in the app, or (automatically) the
/// Learning topic with the most recently edited note.
async fn learning_focus(
    st: &AppState,
) -> Result<(Option<Focus>, Vec<FocusOption>, bool), PageError> {
    let topics = sqlx::query(
        "SELECT c.category, c.cat_key, count(*) AS n, max(n.modified_at) AS last
           FROM note_categories c JOIN notes n ON n.id = c.note_id
          WHERE n.area = 'learning' AND c.cat_key <> 'learning'
          GROUP BY c.cat_key ORDER BY last DESC",
    )
    .fetch_all(&st.pool)
    .await?;
    let chosen = setting(&st.pool, "learning_focus").await?;
    // the ones worked on lately; a list of every article would only slow the page
    let notes = sqlx::query(
        "SELECT slug, title FROM notes WHERE area = 'learning' AND (?1 = 'note:' || slug OR id IN
            (SELECT id FROM notes WHERE area = 'learning' ORDER BY modified_at DESC LIMIT 60))
          ORDER BY title COLLATE NOCASE",
    )
    .bind(&chosen)
    .fetch_all(&st.pool)
    .await?;
    let auto = chosen.is_none();
    let value = chosen.clone().or_else(|| {
        topics
            .first()
            .map(|t| format!("category:{}", t.get::<String, _>("cat_key")))
    });

    let mut options = vec![FocusOption {
        value: String::new(),
        label: "Automatic (most active topic)".into(),
        selected: auto,
    }];
    for t in &topics {
        let v = format!("category:{}", t.get::<String, _>("cat_key"));
        options.push(FocusOption {
            selected: !auto && chosen.as_deref() == Some(v.as_str()),
            label: format!("Topic · {}", t.get::<String, _>("category")),
            value: v,
        });
    }
    for n in &notes {
        let v = format!("note:{}", n.get::<String, _>("slug"));
        options.push(FocusOption {
            selected: !auto && chosen.as_deref() == Some(v.as_str()),
            label: format!("Article · {}", n.get::<String, _>("title")),
            value: v,
        });
    }

    let focus = match value.as_deref() {
        Some(v) if v.starts_with("category:") => {
            let key = &v["category:".len()..];
            topics
                .iter()
                .find(|t| t.get::<String, _>("cat_key") == key)
                .map(|t| Focus {
                    label: t.get("category"),
                    href: format!("/wiki/category/{key}"),
                    sub: format!("{} articles", t.get::<i64, _>("n")),
                })
        }
        Some(v) if v.starts_with("note:") => {
            let slug = &v["note:".len()..];
            notes
                .iter()
                .find(|n| n.get::<String, _>("slug") == slug)
                .map(|n| Focus {
                    label: n.get("title"),
                    href: format!("/wiki/{slug}"),
                    sub: "Article".into(),
                })
        }
        _ => None,
    };
    Ok((focus, options, auto))
}

// ------------------------------------------------------------------ projects

pub async fn projects_index(State(st): State<AppState>) -> PageResult {
    let all = queries::projects(&st.pool).await?;
    match all.first() {
        Some(p) => Ok(Redirect::to(&format!("/projects/{}", p.slug)).into_response()),
        None => {
            #[derive(Template)]
            #[template(path = "empty.html")]
            struct EmptyTpl {
                layout: Layout,
                message: &'static str,
            }
            html(EmptyTpl {
                layout: layout(&st, "projects", "Projects").await?,
                message: "No projects yet. Create a folder under AndreiOS/Projects in Apple Notes, then sync.",
            })
        }
    }
}

// ------------------------------------------------------------------ tasks table

#[derive(Deserialize, Default)]
pub struct TasksQ {
    view: Option<String>,
    status: Option<String>,
    project: Option<String>,
    area: Option<String>,
    source: Option<String>,
    q: Option<String>,
}

#[derive(Template)]
#[template(path = "tasks.html")]
pub struct TasksTpl {
    layout: Layout,
    tasks: Vec<TaskView>,
    view: String,
    status: String,
    project: String,
    area: String,
    source: String,
    q: String,
    statuses: Vec<(&'static str, &'static str)>,
    preset_project: Option<i64>,
    preset_area: String,
}

pub async fn tasks_page(State(st): State<AppState>, Query(q): Query<TasksQ>) -> PageResult {
    let lay = layout(&st, "tasks", "Tasks").await?;
    let day = today(st.cfg.tz);
    let view = q.view.clone().unwrap_or_else(|| "all".into());
    let nonempty = |s: &Option<String>| s.clone().filter(|s| !s.is_empty());
    let project = nonempty(&q.project);
    // With its sub-projects, as on the board.
    let project_ids = project
        .as_ref()
        .and_then(|slug| lay.projects.iter().find(|p| p.slug == *slug))
        .map(|p| project_family(&lay.projects, p.id));
    let status = nonempty(&q.status);
    let f = TaskFilter {
        project_ids: if project.is_some() {
            Some(project_ids.clone().unwrap_or_default())
        } else {
            None
        },
        area: nonempty(&q.area),
        inbox: view == "inbox",
        status: status.clone().filter(|s| s != "open" && s != "any"),
        include_done: status.as_deref() == Some("any"),
        source: nonempty(&q.source),
        q: nonempty(&q.q),
        today: (view == "today").then_some(day),
        limit: Some(1000),
        ..Default::default()
    };
    let list = tasks(&st.pool, &f, day).await?;
    html(TasksTpl {
        preset_project: project_ids.and_then(|v| v.first().copied()),
        preset_area: nonempty(&q.area).unwrap_or_default(),
        layout: lay,
        tasks: list,
        view,
        status: status.unwrap_or_else(|| "open".into()),
        project: project.unwrap_or_default(),
        area: q.area.unwrap_or_default(),
        source: q.source.unwrap_or_default(),
        q: q.q.unwrap_or_default(),
        statuses: STATUSES.to_vec(),
    })
}

// ------------------------------------------------------------------ areas

pub struct NoteGroup {
    pub name: String,
    pub key: String,
    pub notes: Vec<NoteCard>,
}

#[derive(Template)]
#[template(path = "area.html")]
pub struct AreaTpl {
    layout: Layout,
    key: String,
    label: &'static str,
    groups: Vec<NoteGroup>,
    tasks: Vec<TaskView>,
    library_count: i64,
}

pub async fn area(State(st): State<AppState>, Path(key): Path<String>) -> PageResult {
    if key == "projects" {
        return Ok(Redirect::to("/projects").into_response());
    }
    let label = AREAS
        .iter()
        .find(|(k, _)| *k == key)
        .map(|(_, l)| *l)
        .ok_or_else(|| not_found("Area"))?;
    let active: &'static str = AREAS
        .iter()
        .find(|(k, _)| *k == key)
        .map(|(k, _)| *k)
        .unwrap_or("");
    let notes = queries::notes_where(&st.pool, "area = ?", &key).await?;
    let mut groups: BTreeMap<String, Vec<NoteCard>> = BTreeMap::new();
    for n in notes {
        let sub = n.folder.split('/').nth(1).unwrap_or("").to_string();
        groups.entry(sub).or_default().push(n);
    }
    let groups = groups
        .into_iter()
        .map(|(name, notes)| NoteGroup {
            key: slugify(if name.is_empty() { label } else { &name }),
            name: if name.is_empty() {
                "General".into()
            } else {
                name
            },
            notes,
        })
        .collect();
    let day = today(st.cfg.tz);
    let tasks = tasks(
        &st.pool,
        &TaskFilter {
            area: Some(key.clone()),
            ..Default::default()
        },
        day,
    )
    .await?;
    let library_count: i64 = if key == "interests" {
        sqlx::query_scalar("SELECT count(*) FROM library_items")
            .fetch_one(&st.pool)
            .await?
    } else {
        0
    };
    html(AreaTpl {
        layout: layout(&st, active, label).await?,
        key,
        label,
        groups,
        tasks,
        library_count,
    })
}

// ------------------------------------------------------------------ wiki

pub struct Link {
    pub href: String,
    pub title: String,
    pub missing: bool,
}

pub struct InfoRow {
    pub key: &'static str,
    pub links: Vec<Link>,
    pub text: String,
}

#[derive(Template)]
#[template(path = "wiki_article.html")]
pub struct ArticleTpl {
    layout: Layout,
    slug: String,
    title: String,
    html: String,
    toc: Vec<TocEntry>,
    info: Vec<InfoRow>,
    backlinks: Vec<Link>,
    categories: Vec<Link>,
    missing: bool,
    links_here_only: bool,
    can_focus: bool,
    is_focus: bool,
    /// Written in AndreiOS, so it can be edited here.
    editable: bool,
}

/// Notes linking to `key` (a title match key).
async fn backlinks(st: &AppState, key: &str) -> Result<Vec<Link>, PageError> {
    let rows: Vec<(String, String)> = sqlx::query_as(
        "SELECT n.slug, n.title FROM note_links l JOIN notes n ON n.id = l.from_note_id
          WHERE l.target_key = ? ORDER BY n.title COLLATE NOCASE",
    )
    .bind(key)
    .fetch_all(&st.pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(s, t)| Link {
            href: format!("/wiki/{s}"),
            title: t,
            missing: false,
        })
        .collect())
}

pub async fn wiki_article(State(st): State<AppState>, Path(slug): Path<String>) -> PageResult {
    article(st, slug, false).await
}

pub async fn wiki_links_here(State(st): State<AppState>, Path(slug): Path<String>) -> PageResult {
    article(st, slug, true).await
}

async fn article(st: AppState, slug: String, links_here_only: bool) -> PageResult {
    let row = sqlx::query(
        "SELECT n.id, n.apple_id, n.title, n.title_key, n.area, n.folder_path, n.rel_path, n.created_at, n.modified_at,
                p.name AS project, p.slug AS project_slug
           FROM notes n LEFT JOIN projects p ON p.id = n.project_id WHERE n.slug = ?",
    )
    .bind(&slug)
    .fetch_optional(&st.pool)
    .await?;
    let focus = setting(&st.pool, "learning_focus").await?;

    let Some(row) = row else {
        // "Wanted" page: not written yet, but maybe linked from elsewhere.
        let title = {
            let t: Option<String> = sqlx::query_scalar(
                "SELECT target_title FROM note_links WHERE target_key = ? LIMIT 1",
            )
            .bind(match_key(&slug))
            .fetch_optional(&st.pool)
            .await?;
            t.unwrap_or_else(|| {
                let s = slug.replace('-', " ");
                let mut c = s.chars();
                c.next()
                    .map(|f| f.to_uppercase().collect::<String>() + c.as_str())
                    .unwrap_or_default()
            })
        };
        let back = backlinks(&st, &match_key(&title)).await?;
        let mut resp = html(ArticleTpl {
            layout: layout(&st, "wiki", title.clone()).await?,
            slug,
            title,
            html: "<p>This article has not been written yet. Create a note with this title in Apple Notes \
                   (under AndreiOS), or write it here.</p>"
                .into(),
            toc: vec![],
            info: vec![],
            backlinks: back,
            categories: vec![],
            missing: true,
            links_here_only,
            can_focus: false,
            is_focus: false,
            editable: false,
        })?;
        *resp.status_mut() = StatusCode::NOT_FOUND;
        return Ok(resp);
    };

    let id: i64 = row.get("id");
    let editable = row.get::<Option<String>, _>("apple_id").is_none();
    let title: String = row.get("title");
    let area: String = row.get("area");
    let folder: String = row.get("folder_path");
    let md = read_markdown(&st.cfg.content_dir().join(row.get::<String, _>("rel_path")));

    let media_rows = sqlx::query("SELECT media_path, title, transcript FROM attachments WHERE note_id = ? AND media_path IS NOT NULL")
        .bind(id)
        .fetch_all(&st.pool)
        .await?;
    let media: HashMap<String, (Option<String>, Option<String>)> = media_rows
        .iter()
        .map(|r| {
            (
                r.get::<String, _>("media_path"),
                (r.get("title"), r.get("transcript")),
            )
        })
        .collect();
    let media_fn = |src: &str| {
        media.get(src).map(|(t, tr)| MediaInfo {
            title: t.clone(),
            transcript: tr.clone(),
        })
    };
    let idx = st.links().await?;
    let out = render(
        &md,
        &RenderCtx {
            links: &idx,
            self_slug: Some(&slug),
            media: &media_fn,
        },
    );

    // infobox
    let mut info = vec![InfoRow {
        key: "Area",
        links: vec![Link {
            href: format!("/area/{area}"),
            title: area_label(&area).into(),
            missing: false,
        }],
        text: String::new(),
    }];
    let parts: Vec<&str> = folder.split('/').filter(|s| !s.is_empty()).collect();
    if parts.len() > 1 {
        info.push(InfoRow {
            key: "Topic",
            links: parts[1..]
                .iter()
                .map(|p| Link {
                    href: format!("/wiki/category/{}", slugify(p)),
                    title: p.to_string(),
                    missing: false,
                })
                .collect(),
            text: String::new(),
        });
    }
    if let (Some(name), Some(ps)) = (
        row.get::<Option<String>, _>("project"),
        row.get::<Option<String>, _>("project_slug"),
    ) {
        info.push(InfoRow {
            key: "Project",
            links: vec![Link {
                href: format!("/projects/{ps}"),
                title: name,
                missing: false,
            }],
            text: String::new(),
        });
    }
    let fmt_date = |s: String| s.get(..10).unwrap_or("").to_string();
    info.push(InfoRow {
        key: "Created",
        links: vec![],
        text: fmt_date(row.get("created_at")),
    });
    info.push(InfoRow {
        key: "Updated",
        links: vec![],
        text: fmt_date(row.get("modified_at")),
    });
    if !out.links.is_empty() {
        info.push(InfoRow {
            key: "Links to",
            links: out
                .links
                .iter()
                .take(8)
                .map(|(_, t)| match idx.resolve(t) {
                    Some(a) => Link {
                        href: format!("/wiki/{}", a.slug),
                        title: a.title.clone(),
                        missing: false,
                    },
                    None => Link {
                        href: format!("/wiki/{}", slugify(t)),
                        title: t.clone(),
                        missing: true,
                    },
                })
                .collect(),
            text: String::new(),
        });
    }
    info.push(InfoRow {
        key: "Source",
        links: vec![],
        text: if editable { "AndreiOS" } else { "Apple Notes" }.into(),
    });

    let cats: Vec<(String, String)> = sqlx::query_as(
        "SELECT cat_key, category FROM note_categories WHERE note_id = ? ORDER BY rowid",
    )
    .bind(id)
    .fetch_all(&st.pool)
    .await?;
    let back = backlinks(&st, &row.get::<String, _>("title_key")).await?;

    html(ArticleTpl {
        layout: layout(&st, "wiki", title.clone()).await?,
        is_focus: focus.as_deref() == Some(&format!("note:{slug}")),
        can_focus: area == "learning",
        slug,
        title,
        html: out.html,
        toc: if out.toc.len() >= 3 { out.toc } else { vec![] },
        info,
        backlinks: back,
        categories: cats
            .into_iter()
            .map(|(k, c)| Link {
                href: format!("/wiki/category/{k}"),
                title: c,
                missing: false,
            })
            .collect(),
        missing: false,
        links_here_only,
        editable,
    })
}

pub struct ListSection {
    pub heading: String,
    pub href: String,
    pub items: Vec<Link>,
}

#[derive(Template)]
#[template(path = "wiki_list.html")]
pub struct WikiListTpl {
    layout: Layout,
    title: String,
    intro: String,
    sections: Vec<ListSection>,
    tab: &'static str,
    focus_value: String,
    is_focus: bool,
}

pub async fn wiki_home(State(st): State<AppState>) -> PageResult {
    // Main page: every top-level area with its topics, then wanted pages.
    let rows = sqlx::query(
        "SELECT slug, title, area, folder_path FROM notes ORDER BY title COLLATE NOCASE",
    )
    .fetch_all(&st.pool)
    .await?;
    let mut by_area: BTreeMap<usize, (String, String, Vec<Link>)> = BTreeMap::new();
    for r in &rows {
        let area: String = r.get("area");
        let order = AREAS.iter().position(|(k, _)| *k == area).unwrap_or(99);
        let e = by_area.entry(order).or_insert_with(|| {
            (
                area_label(&area).to_string(),
                format!("/area/{area}"),
                vec![],
            )
        });
        e.2.push(Link {
            href: format!("/wiki/{}", r.get::<String, _>("slug")),
            title: r.get("title"),
            missing: false,
        });
    }
    let mut sections: Vec<ListSection> = by_area
        .into_values()
        .map(|(heading, href, items)| ListSection {
            heading,
            href,
            items,
        })
        .collect();
    let wanted: Vec<(String, String, i64)> = sqlx::query_as(
        "SELECT target_key, min(target_title), count(*) AS n FROM note_links
          WHERE target_key NOT IN (SELECT title_key FROM notes) GROUP BY target_key ORDER BY n DESC LIMIT 30",
    )
    .fetch_all(&st.pool)
    .await?;
    if !wanted.is_empty() {
        sections.push(ListSection {
            heading: "Wanted articles".into(),
            href: String::new(),
            items: wanted
                .into_iter()
                .map(|(_, t, n)| Link {
                    href: format!("/wiki/{}", slugify(&t)),
                    title: format!("{t} ({n})"),
                    missing: true,
                })
                .collect(),
        });
    }
    let count = rows.len();
    html(WikiListTpl {
        layout: layout(&st, "wiki", "Wiki").await?,
        title: "Wiki".into(),
        intro: format!("{count} articles, linked to each other."),
        sections,
        tab: "home",
        focus_value: String::new(),
        is_focus: false,
    })
}

pub async fn wiki_all(State(st): State<AppState>) -> PageResult {
    let rows: Vec<(String, String)> =
        sqlx::query_as("SELECT slug, title FROM notes ORDER BY title COLLATE NOCASE")
            .fetch_all(&st.pool)
            .await?;
    let mut by_letter: BTreeMap<String, Vec<Link>> = BTreeMap::new();
    for (s, t) in rows {
        let letter = t
            .chars()
            .next()
            .map(|c| c.to_uppercase().to_string())
            .unwrap_or_default();
        let letter = if letter.chars().all(char::is_alphabetic) {
            letter
        } else {
            "#".into()
        };
        by_letter.entry(letter).or_default().push(Link {
            href: format!("/wiki/{s}"),
            title: t,
            missing: false,
        });
    }
    let n: usize = by_letter.values().map(Vec::len).sum();
    html(WikiListTpl {
        layout: layout(&st, "wiki", "All articles").await?,
        title: "All articles".into(),
        intro: format!("{n} articles."),
        sections: by_letter
            .into_iter()
            .map(|(heading, items)| ListSection {
                heading,
                href: String::new(),
                items,
            })
            .collect(),
        tab: "all",
        focus_value: String::new(),
        is_focus: false,
    })
}

pub async fn wiki_random(State(st): State<AppState>) -> PageResult {
    let slug: Option<String> =
        sqlx::query_scalar("SELECT slug FROM notes ORDER BY random() LIMIT 1")
            .fetch_optional(&st.pool)
            .await?;
    Ok(Redirect::to(
        &slug
            .map(|s| format!("/wiki/{s}"))
            .unwrap_or_else(|| "/wiki".into()),
    )
    .into_response())
}

pub async fn wiki_category(State(st): State<AppState>, Path(key): Path<String>) -> PageResult {
    let rows: Vec<(String, String, String, String)> = sqlx::query_as(
        "SELECT n.slug, n.title, c.category, n.folder_path FROM note_categories c JOIN notes n ON n.id = c.note_id
          WHERE c.cat_key = ? ORDER BY n.title COLLATE NOCASE",
    )
    .bind(&key)
    .fetch_all(&st.pool)
    .await?;
    let name = rows
        .first()
        .map(|r| r.2.clone())
        .ok_or_else(|| not_found("Category"))?;
    // subcategories: folder segments below this one
    let mut sub: BTreeMap<String, Vec<Link>> = BTreeMap::new();
    for (slug, title, _, folder) in &rows {
        let parts: Vec<&str> = folder.split('/').collect();
        let below = parts
            .iter()
            .position(|p| slugify(p) == key)
            .and_then(|i| parts.get(i + 1))
            .map(|s| s.to_string());
        sub.entry(below.unwrap_or_default())
            .or_default()
            .push(Link {
                href: format!("/wiki/{slug}"),
                title: title.clone(),
                missing: false,
            });
    }
    let sections = sub
        .into_iter()
        .map(|(s, items)| ListSection {
            href: if s.is_empty() {
                String::new()
            } else {
                format!("/wiki/category/{}", slugify(&s))
            },
            heading: if s.is_empty() { "Articles".into() } else { s },
            items,
        })
        .collect();
    let focus = setting(&st.pool, "learning_focus").await?;
    let is_learning: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM note_categories c JOIN notes n ON n.id=c.note_id WHERE c.cat_key=? AND n.area='learning')",
    )
    .bind(&key)
    .fetch_one(&st.pool)
    .await?;
    html(WikiListTpl {
        layout: layout(&st, "wiki", format!("Category: {name}")).await?,
        title: format!("Category: {name}"),
        intro: format!("{} articles in this category.", rows.len()),
        sections,
        tab: "category",
        focus_value: if is_learning && key != "learning" {
            format!("category:{key}")
        } else {
            String::new()
        },
        is_focus: focus.as_deref() == Some(&format!("category:{key}")),
    })
}

// ------------------------------------------------------------------ library

#[derive(Clone)]
pub struct Tile {
    pub id: i64,
    pub title: String,
    pub kind_label: &'static str,
    pub meta: String,
    pub poster: Option<String>,
    pub score: Option<String>,
    pub status: Option<String>,
}

pub struct Shelf {
    pub title: String,
    /// The list note the row comes from, if any.
    pub href: Option<String>,
    pub tiles: Vec<Tile>,
    pub add_kind: Option<&'static str>,
}

#[derive(Template)]
#[template(path = "library.html")]
pub struct LibraryTpl {
    layout: Layout,
    kind: String,
    shelves: Vec<Shelf>,
    total: usize,
    tmdb_missing: bool,
}

#[derive(Deserialize)]
pub struct LibraryQ {
    kind: Option<String>,
}

fn kind_label(k: &str) -> &'static str {
    match k {
        "film" => "FILM",
        "tv" => "TV",
        _ => "BOOK",
    }
}

fn fmt_score(s: f64) -> String {
    if (s - s.round()).abs() < f64::EPSILON {
        format!("{s:.0}")
    } else {
        format!("{s:.1}")
    }
}

pub async fn library(State(st): State<AppState>, Query(q): Query<LibraryQ>) -> PageResult {
    let kind = q
        .kind
        .filter(|k| matches!(k.as_str(), "film" | "tv" | "book"))
        .unwrap_or_default();
    let rows = sqlx::query(
        "SELECT id, kind, title, year, genres, creator, status,
                poster_path || '?v=' || COALESCE(strftime('%s', meta_fetched_at), 0) AS poster,
                COALESCE(user_score, note_score) AS score
           FROM library_items WHERE (? = '' OR kind = ?) ORDER BY created_at DESC, id DESC",
    )
    .bind(&kind)
    .bind(&kind)
    .fetch_all(&st.pool)
    .await?;
    let total = rows.len();
    let tiles: Vec<(String, Tile)> = rows
        .iter()
        .map(|r| {
            let k: String = r.get("kind");
            let year: Option<String> = r.get("year");
            let genre: Option<String> = r
                .get::<Option<String>, _>("genres")
                .map(|g| g.split(", ").next().unwrap_or("").to_string());
            let meta = [year, genre]
                .into_iter()
                .flatten()
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join(" · ");
            (
                k.clone(),
                Tile {
                    id: r.get("id"),
                    title: r.get("title"),
                    kind_label: kind_label(&k),
                    meta,
                    poster: r.get("poster"),
                    score: r.get::<Option<f64>, _>("score").map(fmt_score),
                    status: r.get("status"),
                },
            )
        })
        .collect();

    // Collections ("Christmas Movies"), from list notes and subfolders.
    let memberships = sqlx::query(
        "SELECT c.item_id, c.coll_key, c.name, n.slug
           FROM library_collections c
           JOIN library_items i ON i.id = c.item_id
           LEFT JOIN notes n ON n.id = c.note_id
          ORDER BY c.name COLLATE NOCASE, c.coll_key, c.position, i.title COLLATE NOCASE",
    )
    .fetch_all(&st.pool)
    .await?;
    let by_id: HashMap<i64, Tile> = tiles.iter().map(|(_, t)| (t.id, t.clone())).collect();
    let mut collections: Vec<Shelf> = Vec::new();
    let mut collection_key = String::new();
    let mut in_collection: HashSet<i64> = HashSet::new();
    for r in &memberships {
        // Items filtered out by the Films/TV/Books tab are not in `by_id`.
        let Some(tile) = by_id.get(&r.get::<i64, _>("item_id")) else {
            continue;
        };
        let key: String = r.get("coll_key");
        if key != collection_key || collections.is_empty() {
            collections.push(Shelf {
                title: r.get("name"),
                href: None,
                tiles: Vec::new(),
                add_kind: None,
            });
            collection_key = key;
        }
        let shelf = collections.last_mut().expect("pushed above");
        if shelf.href.is_none() {
            shelf.href = r
                .get::<Option<String>, _>("slug")
                .map(|s| format!("/wiki/{s}"));
        }
        in_collection.insert(tile.id);
        shelf.tiles.push(tile.clone());
    }

    let mut shelves = Vec::new();
    let mut tiles = tiles;
    // Netflix-style rows: what you're in the middle of, your list, your
    // collections, then everything else by kind. A title can be in several
    // collections, so those rows don't consume tiles.
    let take = |tiles: &mut Vec<(String, Tile)>, f: &dyn Fn(&(String, Tile)) -> bool| {
        let (a, b): (Vec<_>, Vec<_>) = std::mem::take(tiles).into_iter().partition(|t| f(t));
        *tiles = b;
        a.into_iter().map(|(_, t)| t).collect::<Vec<_>>()
    };
    let cont = take(&mut tiles, &|t| {
        t.1.status.as_deref() == Some("in_progress")
    });
    if !cont.is_empty() {
        shelves.push(Shelf {
            title: "Continue".into(),
            href: None,
            tiles: cont,
            add_kind: None,
        });
    }
    let want = take(&mut tiles, &|t| t.1.status.as_deref() == Some("want"));
    if !want.is_empty() {
        shelves.push(Shelf {
            title: "My list".into(),
            href: None,
            tiles: want,
            add_kind: None,
        });
    }
    shelves.extend(collections);
    let in_rows = take(&mut tiles, &|t| in_collection.contains(&t.1.id));
    for (k, label) in [("film", "Films"), ("tv", "TV shows"), ("book", "Books")] {
        if !kind.is_empty() && kind != k {
            continue;
        }
        let row = take(&mut tiles, &|t| t.0 == k);
        let shown_above = in_rows.iter().any(|t| t.kind_label == kind_label(k));
        let title = if shown_above {
            format!("Other {}", label.to_lowercase().replace("tv", "TV"))
        } else {
            label.to_string()
        };
        shelves.push(Shelf {
            title,
            href: None,
            tiles: row,
            add_kind: Some(k),
        });
    }
    html(LibraryTpl {
        layout: layout(&st, "library", "Library").await?,
        kind,
        shelves,
        total,
        tmdb_missing: st.cfg.tmdb_api_key.is_none(),
    })
}

#[derive(Template)]
#[template(path = "library_item.html")]
pub struct ItemTpl {
    layout: Layout,
    id: i64,
    kind: String,
    kind_label: &'static str,
    title: String,
    year: String,
    creator: String,
    creator_label: &'static str,
    genres: Vec<String>,
    runtime: String,
    overview: String,
    overview_source: &'static str,
    poster: Option<String>,
    score: Option<String>,
    score_value: String,
    score_from_note: bool,
    status: String,
    note_html: Option<String>,
    note_slug: Option<String>,
    summary: String,
    link_url: Option<String>,
    lookup: String,
    meta_status: String,
    from_notes: bool,
    tmdb_missing: bool,
}

pub async fn library_item(State(st): State<AppState>, Path(id): Path<i64>) -> PageResult {
    let r = sqlx::query(
        "SELECT i.*, n.slug AS note_slug, n.rel_path,
                i.poster_path || '?v=' || COALESCE(strftime('%s', i.meta_fetched_at), 0) AS poster FROM library_items i LEFT JOIN notes n ON n.id = i.note_id WHERE i.id = ?",
    )
    .bind(id)
    .fetch_optional(&st.pool)
    .await?
    .ok_or_else(|| not_found("Title"))?;
    let kind: String = r.get("kind");
    let user: Option<f64> = r.get("user_score");
    let note: Option<f64> = r.get("note_score");
    let score = user.or(note);
    let external: Option<String> = r.get("external_id");
    let note_html = match r.get::<Option<String>, _>("rel_path") {
        Some(p) => {
            let md = read_markdown(&st.cfg.content_dir().join(p));
            let idx = st.links().await?;
            let none = |_: &str| None;
            let slug: Option<String> = r.get("note_slug");
            let out = render(
                &md,
                &RenderCtx {
                    links: &idx,
                    self_slug: slug.as_deref(),
                    media: &none,
                },
            );
            Some(out.html).filter(|h| !h.trim().is_empty())
        }
        None => None,
    };
    let title: String = r.get("title");
    html(ItemTpl {
        layout: layout(&st, "library", title.clone()).await?,
        id,
        kind_label: match kind.as_str() {
            "film" => "Film",
            "tv" => "TV series",
            _ => "Book",
        },
        creator_label: match kind.as_str() {
            "film" => "Director",
            "tv" => "Created by",
            _ => "Author",
        },
        title,
        year: r.get::<Option<String>, _>("year").unwrap_or_default(),
        creator: r.get::<Option<String>, _>("creator").unwrap_or_default(),
        genres: r
            .get::<Option<String>, _>("genres")
            .map(|g| {
                g.split(", ")
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default(),
        runtime: r.get::<Option<String>, _>("runtime").unwrap_or_default(),
        overview: r.get::<Option<String>, _>("overview").unwrap_or_default(),
        overview_source: match external.as_deref() {
            Some(e) if e.starts_with("tmdb") => "TMDB",
            Some(e) if e.starts_with("openlibrary") => "Open Library",
            _ => "",
        },
        poster: r.get("poster"),
        score: score.map(fmt_score),
        score_value: user.map(fmt_score).unwrap_or_default(),
        score_from_note: user.is_none() && note.is_some(),
        status: r.get::<Option<String>, _>("status").unwrap_or_default(),
        note_slug: r.get("note_slug"),
        note_html,
        summary: r.get::<Option<String>, _>("summary").unwrap_or_default(),
        link_url: r.get("link_url"),
        lookup: r
            .get::<Option<String>, _>("lookup_override")
            .unwrap_or_default(),
        meta_status: r.get("meta_status"),
        from_notes: r.get::<Option<String>, _>("source_key").is_some(),
        tmdb_missing: st.cfg.tmdb_api_key.is_none() && kind != "book",
        kind,
    })
}

// ------------------------------------------------------------------ sync log

pub struct RunView {
    pub when: String,
    pub ok: bool,
    pub lines: Vec<String>,
    pub warnings: Vec<String>,
    pub errors: Vec<String>,
}

#[derive(Template)]
#[template(path = "sync.html")]
pub struct SyncTpl {
    layout: Layout,
    runs: Vec<RunView>,
    checks: Vec<(String, bool, String)>,
    /// How to let AndreiOS read Apple's data, when it may not.
    allow: Option<&'static str>,
}

pub async fn sync_log(State(st): State<AppState>) -> PageResult {
    let rows: Vec<(String,)> =
        sqlx::query_as("SELECT report FROM sync_runs ORDER BY id DESC LIMIT 20")
            .fetch_all(&st.pool)
            .await?;
    let runs = rows
        .into_iter()
        .filter_map(|(r,)| serde_json::from_str::<crate::sync::SyncReport>(&r).ok())
        .map(|r| RunView {
            when: chrono::DateTime::parse_from_rfc3339(&r.finished_at)
                .map(|d| {
                    d.with_timezone(&st.cfg.tz)
                        .format("%a %-d %b %H:%M:%S")
                        .to_string()
                })
                .unwrap_or_default(),
            ok: r.ok,
            lines: r.lines,
            warnings: r.warnings,
            errors: r.errors,
        })
        .collect();
    let cfg = &st.cfg;
    let readable = |p: &std::path::Path| std::fs::File::open(p).is_ok();
    let allow = [&cfg.notes_db, &cfg.reminders_stores, &cfg.calendar_db]
        .into_iter()
        .any(|p| crate::apple::check_access(p).is_err())
        .then(crate::apple::how_to_allow);
    let whisper = crate::sync::audio::whisper_ready(cfg);
    let checks = vec![
        (
            "Apple Notes database".to_string(),
            readable(&cfg.notes_db),
            cfg.notes_db.display().to_string(),
        ),
        (
            "Reminders stores".to_string(),
            std::fs::read_dir(&cfg.reminders_stores).is_ok(),
            cfg.reminders_stores.display().to_string(),
        ),
        (
            "Calendar database".to_string(),
            readable(&cfg.calendar_db),
            cfg.calendar_db.display().to_string(),
        ),
        (
            "Transcription (Whisper model)".to_string(),
            whisper.is_ok(),
            match whisper {
                Ok(b) => b.display().to_string(),
                Err(e) => e,
            },
        ),
        (
            "TMDB key (films & TV metadata)".to_string(),
            cfg.tmdb_api_key.is_some(),
            if cfg.tmdb_api_key.is_some() {
                "set".into()
            } else {
                "TMDB_API_KEY not set".into()
            },
        ),
        (
            "Data folder".to_string(),
            true,
            cfg.data_dir.display().to_string(),
        ),
    ];
    html(SyncTpl {
        layout: layout(&st, "sync", "Sync").await?,
        runs,
        checks,
        allow,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// They share one scope: a name declared twice stops the second file from
    /// running at all.
    #[test]
    fn scripts_do_not_declare_the_same_name() {
        let declared =
            regex::Regex::new(r"(?m)^(?:async function|function|const|let|class) (\w+)").unwrap();
        let mut seen = HashMap::new();
        for (file, source) in SCRIPTS {
            for c in declared.captures_iter(source) {
                if let Some(other) = seen.insert(c[1].to_string(), *file) {
                    panic!("{} is declared in {other} and in {file}", &c[1]);
                }
            }
        }
        assert!(seen.len() > 100);
    }

    #[tokio::test]
    async fn filtering_tasks_by_project_includes_its_sub_projects() {
        let (_dir, st) = AppState::for_tests().await;
        for (id, name, parent, folder) in [
            (1, "hud", None, "Projects/hud"),
            (2, "agents", Some(1), "Projects/hud/agents"),
            (3, "voice", Some(2), "Projects/hud/agents/voice"),
            (4, "tube", None, "Projects/tube"),
        ] {
            sqlx::query("INSERT INTO projects (id, slug, name, parent_id, folder_path, tag_key) VALUES (?1,?2,?2,?3,?4,?2)")
                .bind(id)
                .bind(name)
                .bind(parent)
                .bind(folder)
                .execute(&st.pool)
                .await
                .unwrap();
            sqlx::query("INSERT INTO tasks (title, project_id, source) VALUES (?,?,'app')")
                .bind(format!("card of {name}"))
                .bind(id)
                .execute(&st.pool)
                .await
                .unwrap();
        }
        let shown = async |slug: &str| {
            let q = TasksQ {
                project: Some(slug.into()),
                ..Default::default()
            };
            let Ok(page) = tasks_page(State(st.clone()), Query(q)).await else {
                panic!("no page for {slug:?}");
            };
            let body = axum::body::to_bytes(page.into_body(), usize::MAX)
                .await
                .unwrap();
            let body = String::from_utf8(body.to_vec()).unwrap();
            ["hud", "agents", "voice", "tube"]
                .into_iter()
                .filter(|n| body.contains(&format!("card of {n}")))
                .collect::<Vec<_>>()
        };
        assert_eq!(shown("hud").await, ["hud", "agents", "voice"]);
        assert_eq!(shown("agents").await, ["agents", "voice"]);
        assert_eq!(shown("tube").await, ["tube"]);
        assert_eq!(shown("").await, ["hud", "agents", "voice", "tube"]);
        assert!(shown("gone").await.is_empty());
    }
}
