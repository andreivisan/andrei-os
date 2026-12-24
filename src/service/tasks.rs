use serde::{Deserialize, Serialize};
use sqlx::{QueryBuilder, Row, Sqlite, SqliteConnection, SqlitePool};

use super::{boards, double_option, invalid, missing};
use crate::apple::writeback;
use crate::model::{AREAS, valid_status};
use crate::sync::tasks::next_position;
use crate::time::now_iso;

#[derive(Debug, Default, Deserialize)]
pub struct NewTask {
    pub title: String,
    #[serde(default)]
    pub notes: String,
    pub project_id: Option<i64>,
    pub area: Option<String>,
    pub status: Option<String>,
    pub due_date: Option<String>,
    pub due_time: Option<String>,
    /// Wins over `status`: the column stands for one.
    pub column_id: Option<i64>,
    pub sprint_id: Option<i64>,
    pub points: Option<f64>,
    /// How many focus sessions it should take.
    pub pomodoros: Option<i64>,
    #[serde(default)]
    pub labels: Vec<i64>,
    #[serde(default)]
    pub checklist: Vec<String>,
}

/// Partial update. Absent fields are untouched; `null` clears nullable ones.
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct TaskPatch {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub position: Option<f64>,
    #[serde(with = "double_option", skip_serializing_if = "Option::is_none")]
    pub project_id: Option<Option<i64>>,
    #[serde(with = "double_option", skip_serializing_if = "Option::is_none")]
    pub area: Option<Option<String>>,
    #[serde(with = "double_option", skip_serializing_if = "Option::is_none")]
    pub due_date: Option<Option<String>>,
    #[serde(with = "double_option", skip_serializing_if = "Option::is_none")]
    pub due_time: Option<Option<String>>,
    /// Sets the status too, unless `status` is given as well.
    #[serde(with = "double_option", skip_serializing_if = "Option::is_none")]
    pub column_id: Option<Option<i64>>,
    #[serde(with = "double_option", skip_serializing_if = "Option::is_none")]
    pub sprint_id: Option<Option<i64>>,
    #[serde(with = "double_option", skip_serializing_if = "Option::is_none")]
    pub points: Option<Option<f64>>,
    #[serde(with = "double_option", skip_serializing_if = "Option::is_none")]
    pub pomodoros: Option<Option<i64>>,
    /// What it waits for. An empty text still means blocked.
    #[serde(with = "double_option", skip_serializing_if = "Option::is_none")]
    pub blocked: Option<Option<String>>,
    /// Replaces the labels.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub labels: Option<Vec<i64>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub archived: Option<bool>,
    /// Put it right below this card, or right above that one. The server works
    /// out the position, so cards never end up sharing one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub after: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub before: Option<i64>,
}

fn blank_is_none(s: Option<String>) -> Option<String> {
    s.filter(|s| !s.trim().is_empty())
}

fn check_area(a: Option<&str>) -> anyhow::Result<()> {
    match a {
        Some(a) if !AREAS.iter().any(|(k, _)| *k == a) => Err(invalid("invalid area")),
        _ => Ok(()),
    }
}

fn check_date(d: Option<&str>) -> anyhow::Result<()> {
    match d {
        Some(d) if chrono::NaiveDate::parse_from_str(d, "%Y-%m-%d").is_err() => {
            Err(invalid("invalid date"))
        }
        _ => Ok(()),
    }
}

fn check_time(t: Option<&str>) -> anyhow::Result<()> {
    match t {
        Some(t) if chrono::NaiveTime::parse_from_str(t, "%H:%M").is_err() => {
            Err(invalid("invalid time"))
        }
        _ => Ok(()),
    }
}

async fn check_project(conn: &mut SqliteConnection, id: Option<i64>) -> anyhow::Result<()> {
    let Some(id) = id else { return Ok(()) };
    let exists: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM projects WHERE id = ?)")
        .bind(id)
        .fetch_one(conn)
        .await?;
    if exists {
        Ok(())
    } else {
        Err(invalid("unknown project"))
    }
}

fn check_points(p: Option<f64>) -> anyhow::Result<()> {
    match p {
        Some(p) if !(0.0..=1000.0).contains(&p) => {
            Err(invalid("points must be between 0 and 1000"))
        }
        _ => Ok(()),
    }
}

fn check_pomodoros(n: Option<i64>) -> anyhow::Result<()> {
    match n {
        Some(n) if !(1..=99).contains(&n) => {
            Err(invalid("planned pomodoros must be between 1 and 99"))
        }
        _ => Ok(()),
    }
}

/// The status a column of `board` stands for.
async fn column_status(
    conn: &mut SqliteConnection,
    board: Option<i64>,
    column: i64,
) -> anyhow::Result<String> {
    sqlx::query_scalar("SELECT status FROM board_columns WHERE id = ? AND project_id = ?")
        .bind(column)
        .bind(board)
        .fetch_optional(conn)
        .await?
        .ok_or_else(|| invalid("that column is not on this task's board"))
}

async fn check_sprint(
    conn: &mut SqliteConnection,
    board: Option<i64>,
    sprint: Option<i64>,
) -> anyhow::Result<()> {
    let Some(sprint) = sprint else { return Ok(()) };
    let ok: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM sprints WHERE id = ? AND project_id = ?)")
            .bind(sprint)
            .bind(board)
            .fetch_one(conn)
            .await?;
    if ok {
        Ok(())
    } else {
        Err(invalid("that sprint is not on this task's board"))
    }
}

async fn board_of(
    conn: &mut SqliteConnection,
    project: Option<i64>,
) -> anyhow::Result<Option<i64>> {
    Ok(match project {
        Some(p) => Some(boards::root(conn, p).await?),
        None => None,
    })
}

async fn set_labels(
    conn: &mut SqliteConnection,
    task: i64,
    board: Option<i64>,
    labels: &[i64],
) -> anyhow::Result<()> {
    sqlx::query("DELETE FROM task_labels WHERE task_id = ?")
        .bind(task)
        .execute(&mut *conn)
        .await?;
    for l in labels {
        let n = sqlx::query("INSERT OR IGNORE INTO task_labels (task_id, label_id) SELECT ?, id FROM labels WHERE id = ? AND project_id = ?")
            .bind(task)
            .bind(l)
            .bind(board)
            .execute(&mut *conn)
            .await?
            .rows_affected();
        if n == 0 {
            return Err(invalid("that label is not on this task's board"));
        }
    }
    Ok(())
}

/// A position between two cards. When there is no room left (or they share a
/// position), every card is renumbered first.
async fn place_between(
    conn: &mut SqliteConnection,
    after: Option<i64>,
    before: Option<i64>,
) -> anyhow::Result<Option<f64>> {
    for renumbered in [false, true] {
        let mut at = [None, None];
        for (slot, id) in at.iter_mut().zip([after, before]) {
            if let Some(id) = id {
                *slot = sqlx::query_scalar::<_, f64>("SELECT position FROM tasks WHERE id = ?")
                    .bind(id)
                    .fetch_optional(&mut *conn)
                    .await?;
            }
        }
        match at {
            [None, None] => return Ok(None),
            [Some(a), None] => return Ok(Some(a + 1.0)),
            [None, Some(b)] => return Ok(Some(b - 1.0)),
            [Some(a), Some(b)] if b - a > 1e-6 || renumbered => return Ok(Some((a + b) / 2.0)),
            _ => {
                sqlx::query(
                    "UPDATE tasks SET position = o.n FROM
                       (SELECT id, row_number() OVER (ORDER BY position, id) AS n FROM tasks) o
                      WHERE o.id = tasks.id",
                )
                .execute(&mut *conn)
                .await?;
            }
        }
    }
    unreachable!("the second round always returns")
}

pub async fn create(pool: &SqlitePool, t: NewTask) -> anyhow::Result<i64> {
    let title = t.title.trim();
    if title.is_empty() {
        return Err(invalid("title is required"));
    }
    let mut status = t.status.unwrap_or_else(|| "todo".into());
    if !valid_status(&status) {
        return Err(invalid("invalid status"));
    }
    check_points(t.points)?;
    check_pomodoros(t.pomodoros)?;
    let area = blank_is_none(t.area);
    let due_date = blank_is_none(t.due_date);
    let due_time = blank_is_none(t.due_time);
    check_area(area.as_deref())?;
    check_date(due_date.as_deref())?;
    check_time(due_time.as_deref())?;

    let mut tx = crate::db::write(pool).await?;
    check_project(&mut tx, t.project_id).await?;
    let board = board_of(&mut tx, t.project_id).await?;
    if let Some(c) = t.column_id {
        status = column_status(&mut tx, board, c).await?;
    }
    check_sprint(&mut tx, board, t.sprint_id).await?;
    let pos = next_position(&mut tx).await?;
    let id = sqlx::query_scalar(
        "INSERT INTO tasks (title, notes, status, position, project_id, area, due_date, due_time, source,
                            completed_at, started_at, column_id, sprint_id, points, pomodoros)
         VALUES (?,?,?,?,?,?,?,?, 'app', ?,?,?,?,?,?) RETURNING id",
    )
    .bind(title)
    .bind(t.notes.trim())
    .bind(&status)
    .bind(pos)
    .bind(t.project_id)
    // a task belongs to a project or to an area, never both
    .bind(if t.project_id.is_some() { None } else { area })
    .bind(due_date)
    .bind(due_time)
    .bind((status == "done").then(now_iso))
    .bind((status == "doing").then(now_iso))
    .bind(t.column_id)
    .bind(t.sprint_id)
    .bind(t.points)
    .bind(t.pomodoros)
    .fetch_one(&mut *tx)
    .await?;
    if !t.labels.is_empty() {
        set_labels(&mut tx, id, board, &t.labels).await?;
    }
    for text in t
        .checklist
        .iter()
        .map(|c| c.trim())
        .filter(|c| !c.is_empty())
    {
        sqlx::query("INSERT INTO checklist_items (task_id, text) VALUES (?,?)")
            .bind(id)
            .bind(text)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    Ok(id)
}

/// Apply a patch in one UPDATE. Returns a warning when the change was saved
/// here but could not be mirrored to Apple Reminders yet.
pub async fn update(pool: &SqlitePool, id: i64, p: TaskPatch) -> anyhow::Result<Option<String>> {
    let title = p.title.as_deref().map(str::trim);
    if title == Some("") {
        return Err(invalid("title cannot be empty"));
    }
    if p.status.as_deref().is_some_and(|s| !valid_status(s)) {
        return Err(invalid("invalid status"));
    }
    let area = p.area.map(blank_is_none);
    let due_date = p.due_date.map(blank_is_none);
    let due_time = p.due_time.map(blank_is_none);
    check_points(p.points.flatten())?;
    check_pomodoros(p.pomodoros.flatten())?;
    check_area(area.as_ref().and_then(|a| a.as_deref()))?;
    check_date(due_date.as_ref().and_then(|d| d.as_deref()))?;
    check_time(due_time.as_ref().and_then(|t| t.as_deref()))?;

    let mut tx = crate::db::write(pool).await?;
    let row = sqlx::query(
        "SELECT status, source, source_id, project_id, column_id FROM tasks WHERE id = ? AND deleted_at IS NULL",
    )
    .bind(id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(|| missing("task"))?;
    let old_status: String = row.get("status");
    let old_column: Option<i64> = row.get("column_id");
    let was_done = old_status == "done";
    let from_reminders = row.get::<String, _>("source") == "reminders";
    let source_id: Option<String> = row.get("source_id");
    let mut project_id: Option<i64> = row.get("project_id");
    let old_board = board_of(&mut tx, project_id).await?;

    let mut qb: QueryBuilder<Sqlite> = QueryBuilder::new("UPDATE tasks SET updated_at = ");
    qb.push_bind(now_iso());
    if let Some(t) = title {
        qb.push(", title = ").push_bind(t.to_string());
    }
    if let Some(n) = &p.notes {
        qb.push(", notes = ").push_bind(n.trim().to_string());
    }
    // Project and area exclude each other; setting one clears the other.
    let sets_area = matches!(area, Some(Some(_)));
    let sets_project = matches!(p.project_id, Some(Some(_))) && !sets_area;
    if sets_area {
        project_id = None;
    } else if let Some(pid) = p.project_id {
        check_project(&mut tx, pid).await?;
        project_id = pid;
    }
    if sets_area || p.project_id.is_some() {
        qb.push(", project_id = ").push_bind(project_id);
    }
    if sets_project {
        qb.push(", area = NULL");
    } else if let Some(a) = area {
        qb.push(", area = ").push_bind(a);
    }

    // Columns, sprints and labels belong to a board: moving to another board
    // leaves them behind.
    let board = board_of(&mut tx, project_id).await?;
    let moved_board = board != old_board;
    let column_id = p.column_id.or(moved_board.then_some(None));
    let sprint_id = p.sprint_id.or(moved_board.then_some(None));
    let labels = p.labels.or(moved_board.then(Vec::new));
    let mut new_status = p.status.clone();
    if let Some(Some(c)) = column_id {
        let s = column_status(&mut tx, board, c).await?;
        if new_status.is_none() && s != old_status {
            new_status = Some(s);
        }
    }
    if let Some(c) = column_id {
        qb.push(", column_id = ").push_bind(c);
    }
    if let Some(s) = sprint_id {
        check_sprint(&mut tx, board, s).await?;
        qb.push(", sprint_id = ").push_bind(s);
    }
    if let Some(l) = &labels {
        set_labels(&mut tx, id, board, l).await?;
    }
    if let Some(n) = p.points {
        qb.push(", points = ").push_bind(n);
    }
    if let Some(n) = p.pomodoros {
        qb.push(", pomodoros = ").push_bind(n);
    }
    if let Some(b) = p.blocked {
        qb.push(", blocked = ")
            .push_bind(b.map(|b| b.trim().to_string()));
    }
    if let Some(a) = p.archived {
        qb.push(", archived_at = ").push_bind(a.then(now_iso));
    }
    if let Some(d) = due_date {
        qb.push(", due_date = ").push_bind(d);
    }
    if let Some(t) = due_time {
        qb.push(", due_time = ").push_bind(t);
    }

    let mut mirror: Option<bool> = None;
    let position = match place_between(&mut tx, p.after, p.before).await? {
        Some(pos) => Some(pos),
        None => p.position.filter(|p| p.is_finite()),
    };
    if let Some(status) = &new_status {
        let pos = match position {
            Some(pos) => pos,
            None => next_position(&mut tx).await?,
        };
        let done = status == "done";
        qb.push(", status = ").push_bind(status.clone());
        qb.push(", position = ").push_bind(pos);
        if done {
            qb.push(", completed_at = COALESCE(completed_at, ")
                .push_bind(now_iso())
                .push(")");
        } else {
            qb.push(", completed_at = NULL");
        }
        if status == "doing" {
            qb.push(", started_at = COALESCE(started_at, ")
                .push_bind(now_iso())
                .push(")");
        }
        if was_done != done && from_reminders {
            mirror = Some(done);
            qb.push(", writeback = ")
                .push_bind(if done { "complete" } else { "uncomplete" });
        }
    } else if let Some(pos) = position {
        qb.push(", position = ").push_bind(pos);
    }
    qb.push(" WHERE id = ").push_bind(id);
    qb.build().execute(&mut *tx).await?;
    if let (Some(b), false) = (board, moved_board) {
        // keep a trace of the way across the board
        let all = boards::columns(&mut tx, b).await?;
        let name = |status: &str, col| {
            boards::column_for(&all, status, col).map(|c| (c.id, c.name.as_str()))
        };
        let from = name(&old_status, old_column);
        let to = name(
            new_status.as_deref().unwrap_or(&old_status),
            column_id.unwrap_or(old_column),
        );
        if let (Some((a, from)), Some((b, to))) = (from, to)
            && a != b
        {
            sqlx::query("INSERT INTO task_log (task_id, kind, body) VALUES (?, 'moved', ?)")
                .bind(id)
                .bind(format!("{from} → {to}"))
                .execute(&mut *tx)
                .await?;
        }
    }
    tx.commit().await?;

    // Completion is the one change mirrored to Apple Reminders.
    if let (Some(done), Some(uuid)) = (mirror, source_id) {
        match writeback::set_reminder_completed(&uuid, done).await {
            Ok(()) => {
                sqlx::query("UPDATE tasks SET writeback = NULL, source_done = ? WHERE id = ?")
                    .bind(done)
                    .bind(id)
                    .execute(pool)
                    .await?;
            }
            Err(e) => {
                return Ok(Some(format!(
                    "Saved here, but Reminders was not updated yet (will retry on next sync): {e}"
                )));
            }
        }
    }
    Ok(None)
}

/// Soft delete, so a sync never brings the task back and it can be restored.
pub async fn delete(pool: &SqlitePool, id: i64) -> anyhow::Result<()> {
    set_deleted(pool, id, true).await
}

pub async fn restore(pool: &SqlitePool, id: i64) -> anyhow::Result<()> {
    set_deleted(pool, id, false).await
}

async fn set_deleted(pool: &SqlitePool, id: i64, deleted: bool) -> anyhow::Result<()> {
    let now = now_iso();
    let n = sqlx::query(
        "UPDATE tasks SET deleted_at = ?, updated_at = ? WHERE id = ? AND (deleted_at IS NULL) = ?",
    )
    .bind(deleted.then_some(&now))
    .bind(&now)
    .bind(id)
    .bind(deleted)
    .execute(pool)
    .await?
    .rows_affected();
    if n == 0 {
        return Err(missing("task"));
    }
    Ok(())
}

/// The task's current values as a patch: applying it later undoes any edit.
pub async fn snapshot(pool: &SqlitePool, id: i64) -> anyhow::Result<TaskPatch> {
    let r = sqlx::query(
        "SELECT title, notes, status, position, project_id, area, due_date, due_time,
                column_id, sprint_id, points, pomodoros, blocked, archived_at IS NOT NULL AS archived
           FROM tasks WHERE id = ? AND deleted_at IS NULL",
    )
    .bind(id)
    .fetch_optional(pool)
    .await?
    .ok_or_else(|| missing("task"))?;
    // A sync may have moved the task to another board: only what belongs to the
    // current one can be put back.
    let mut conn = pool.acquire().await?;
    let board = board_of(&mut conn, r.get("project_id")).await?;
    let column: Option<i64> =
        sqlx::query_scalar("SELECT id FROM board_columns WHERE id = ? AND project_id = ?")
            .bind(r.get::<Option<i64>, _>("column_id"))
            .bind(board)
            .fetch_optional(&mut *conn)
            .await?;
    let sprint: Option<i64> =
        sqlx::query_scalar("SELECT id FROM sprints WHERE id = ? AND project_id = ?")
            .bind(r.get::<Option<i64>, _>("sprint_id"))
            .bind(board)
            .fetch_optional(&mut *conn)
            .await?;
    let labels = sqlx::query_scalar(
        "SELECT label_id FROM task_labels JOIN labels l ON l.id = label_id WHERE task_id = ? AND l.project_id = ? ORDER BY 1",
    )
    .bind(id)
    .bind(board)
    .fetch_all(&mut *conn)
    .await?;
    Ok(TaskPatch {
        title: Some(r.get("title")),
        notes: Some(r.get("notes")),
        status: Some(r.get("status")),
        position: Some(r.get("position")),
        project_id: Some(r.get("project_id")),
        area: Some(r.get("area")),
        due_date: Some(r.get("due_date")),
        due_time: Some(r.get("due_time")),
        column_id: Some(column),
        sprint_id: Some(sprint),
        points: Some(r.get("points")),
        pomodoros: Some(r.get("pomodoros")),
        blocked: Some(r.get("blocked")),
        labels: Some(labels),
        archived: Some(r.get("archived")),
        after: None,
        before: None,
    })
}

/// A second card like this one, right below it. The checklist starts over.
pub async fn copy(pool: &SqlitePool, id: i64) -> anyhow::Result<i64> {
    let t = snapshot(pool, id).await?;
    let checklist =
        sqlx::query_scalar("SELECT text FROM checklist_items WHERE task_id = ? ORDER BY id")
            .bind(id)
            .fetch_all(pool)
            .await?;
    let new = create(
        pool,
        NewTask {
            title: t.title.unwrap_or_default(),
            notes: t.notes.unwrap_or_default(),
            project_id: t.project_id.flatten(),
            area: t.area.flatten(),
            status: t.status,
            due_date: t.due_date.flatten(),
            due_time: t.due_time.flatten(),
            column_id: None,
            sprint_id: t.sprint_id.flatten(),
            points: t.points.flatten(),
            pomodoros: t.pomodoros.flatten(),
            labels: t.labels.unwrap_or_default(),
            checklist,
        },
    )
    .await?;
    let next: Option<i64> = sqlx::query_scalar(
        "SELECT o.id FROM tasks o JOIN tasks t ON t.id = ?1
          WHERE o.id NOT IN (?1, ?2) AND (o.position, o.id) > (t.position, t.id) AND o.deleted_at IS NULL
          ORDER BY o.position, o.id LIMIT 1",
    )
    .bind(id)
    .bind(new)
    .fetch_optional(pool)
    .await?;
    let place = TaskPatch {
        column_id: t.column_id,
        status: None,
        after: Some(id),
        before: next,
        ..Default::default()
    };
    update(pool, new, place).await?;
    sqlx::query(
        "INSERT INTO task_files (task_id, hash, name, mime, size, width, height, cover)
         SELECT ?, hash, name, mime, size, width, height, cover FROM task_files
          WHERE task_id = ? AND removed_at IS NULL ORDER BY id",
    )
    .bind(new)
    .bind(id)
    .execute(pool)
    .await?;
    Ok(new)
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn pool() -> SqlitePool {
        let p = crate::db::open_memory().await.unwrap();
        sqlx::query("INSERT INTO projects (id, slug, name, folder_path, tag_key) VALUES (7,'hud','Hud','Projects/Hud','hud')")
            .execute(&p)
            .await
            .unwrap();
        p
    }

    fn new(title: &str) -> NewTask {
        NewTask {
            title: title.into(),
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn bad_input_is_refused_not_an_internal_error() {
        let p = pool().await;
        for t in [
            new("  "),
            NewTask {
                project_id: Some(99),
                ..new("x")
            },
            NewTask {
                area: Some("nope".into()),
                ..new("x")
            },
            NewTask {
                due_date: Some("24/12/2026".into()),
                ..new("x")
            },
            NewTask {
                due_time: Some("9pm".into()),
                ..new("x")
            },
        ] {
            let e = create(&p, t).await.unwrap_err();
            assert!(e.downcast_ref::<crate::service::Refused>().is_some(), "{e}");
        }
    }

    #[tokio::test]
    async fn project_and_area_exclude_each_other() {
        let p = pool().await;
        let id = create(
            &p,
            NewTask {
                project_id: Some(7),
                ..new("a")
            },
        )
        .await
        .unwrap();
        let patch = |v: serde_json::Value| serde_json::from_value::<TaskPatch>(v).unwrap();

        update(&p, id, patch(serde_json::json!({"area": "admin"})))
            .await
            .unwrap();
        let s = snapshot(&p, id).await.unwrap();
        assert_eq!(
            (s.project_id, s.area),
            (Some(None), Some(Some("admin".into())))
        );

        update(&p, id, patch(serde_json::json!({"project_id": 7})))
            .await
            .unwrap();
        let s = snapshot(&p, id).await.unwrap();
        assert_eq!((s.project_id, s.area), (Some(Some(7)), Some(None)));

        update(
            &p,
            id,
            patch(serde_json::json!({"project_id": null, "area": null})),
        )
        .await
        .unwrap();
        let s = snapshot(&p, id).await.unwrap();
        assert_eq!((s.project_id, s.area), (Some(None), Some(None)));
    }

    #[tokio::test]
    async fn a_snapshot_survives_json_and_undoes_an_edit() {
        let p = pool().await;
        let id = create(
            &p,
            NewTask {
                project_id: Some(7),
                due_date: Some("2026-12-24".into()),
                ..new("before")
            },
        )
        .await
        .unwrap();
        let before = serde_json::to_string(&snapshot(&p, id).await.unwrap()).unwrap();
        update(
            &p,
            id,
            TaskPatch {
                title: Some("after".into()),
                status: Some("done".into()),
                project_id: Some(None),
                due_date: Some(None),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        update(&p, id, serde_json::from_str(&before).unwrap())
            .await
            .unwrap();
        assert_eq!(
            serde_json::to_string(&snapshot(&p, id).await.unwrap()).unwrap(),
            before
        );
    }

    #[tokio::test]
    async fn delete_and_restore() {
        let p = pool().await;
        let id = create(&p, new("a")).await.unwrap();
        delete(&p, id).await.unwrap();
        assert!(delete(&p, id).await.is_err());
        restore(&p, id).await.unwrap();
        assert!(snapshot(&p, id).await.is_ok());
    }

    #[tokio::test]
    async fn dropping_between_cards_always_lands_between_them() {
        let p = pool().await;
        let mut ids = vec![];
        for t in ["a", "b", "c"] {
            ids.push(
                create(
                    &p,
                    NewTask {
                        project_id: Some(7),
                        ..new(t)
                    },
                )
                .await
                .unwrap(),
            );
        }
        // cards that share a position, as older boards have
        sqlx::query("UPDATE tasks SET position = 1")
            .execute(&p)
            .await
            .unwrap();
        let order = async || -> Vec<String> {
            sqlx::query_scalar("SELECT title FROM tasks ORDER BY position, id")
                .fetch_all(&p)
                .await
                .unwrap()
        };
        let drop = |after, before| TaskPatch {
            after,
            before,
            ..Default::default()
        };
        update(&p, ids[2], drop(Some(ids[0]), Some(ids[1])))
            .await
            .unwrap();
        assert_eq!(order().await, ["a", "c", "b"]);
        // far more often than halving a number allows
        for _ in 0..80 {
            update(&p, ids[1], drop(Some(ids[0]), Some(ids[2])))
                .await
                .unwrap();
            update(&p, ids[2], drop(Some(ids[0]), Some(ids[1])))
                .await
                .unwrap();
        }
        assert_eq!(order().await, ["a", "c", "b"]);
        update(&p, ids[0], drop(Some(ids[1]), None)).await.unwrap();
        assert_eq!(order().await, ["c", "b", "a"]);
    }

    #[tokio::test]
    async fn a_card_can_be_copied_and_leaves_its_board_cleanly() {
        let p = pool().await;
        sqlx::query("INSERT INTO projects (id, slug, name, folder_path, tag_key) VALUES (8,'tube','Tube','Projects/Tube','tube')")
            .execute(&p)
            .await
            .unwrap();
        let bug = boards::add_label(
            &p,
            7,
            boards::LabelBody {
                name: "Bug".into(),
                color: None,
            },
        )
        .await
        .unwrap();
        let id = create(
            &p,
            NewTask {
                project_id: Some(7),
                labels: vec![bug],
                points: Some(3.0),
                checklist: vec!["one".into(), " ".into()],
                ..new("a")
            },
        )
        .await
        .unwrap();
        let twin = copy(&p, id).await.unwrap();
        let s = snapshot(&p, twin).await.unwrap();
        assert_eq!((s.labels, s.points), (Some(vec![bug]), Some(Some(3.0))));
        let n: i64 = sqlx::query_scalar("SELECT count(*) FROM checklist_items WHERE task_id = ?")
            .bind(twin)
            .fetch_one(&p)
            .await
            .unwrap();
        assert_eq!(n, 1);

        let before = serde_json::to_string(&snapshot(&p, id).await.unwrap()).unwrap();
        update(
            &p,
            id,
            TaskPatch {
                project_id: Some(Some(8)),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(snapshot(&p, id).await.unwrap().labels, Some(vec![]));
        update(&p, id, serde_json::from_str(&before).unwrap())
            .await
            .unwrap();
        assert_eq!(
            serde_json::to_string(&snapshot(&p, id).await.unwrap()).unwrap(),
            before
        );
    }
}
