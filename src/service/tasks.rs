use serde::{Deserialize, Serialize};
use sqlx::{QueryBuilder, Row, Sqlite, SqliteConnection, SqlitePool};

use super::{double_option, invalid, missing};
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

pub async fn create(pool: &SqlitePool, t: NewTask) -> anyhow::Result<i64> {
    let title = t.title.trim();
    if title.is_empty() {
        return Err(invalid("title is required"));
    }
    let status = t.status.unwrap_or_else(|| "todo".into());
    if !valid_status(&status) {
        return Err(invalid("invalid status"));
    }
    let area = blank_is_none(t.area);
    let due_date = blank_is_none(t.due_date);
    let due_time = blank_is_none(t.due_time);
    check_area(area.as_deref())?;
    check_date(due_date.as_deref())?;
    check_time(due_time.as_deref())?;

    let mut tx = pool.begin().await?;
    check_project(&mut tx, t.project_id).await?;
    let pos = next_position(&mut tx, t.project_id, &status).await?;
    let id = sqlx::query_scalar(
        "INSERT INTO tasks (title, notes, status, position, project_id, area, due_date, due_time, source, completed_at)
         VALUES (?,?,?,?,?,?,?,?, 'app', ?) RETURNING id",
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
    .fetch_one(&mut *tx)
    .await?;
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
    check_area(area.as_ref().and_then(|a| a.as_deref()))?;
    check_date(due_date.as_ref().and_then(|d| d.as_deref()))?;
    check_time(due_time.as_ref().and_then(|t| t.as_deref()))?;

    let mut tx = pool.begin().await?;
    let row = sqlx::query(
        "SELECT status, source, source_id, project_id FROM tasks WHERE id = ? AND deleted_at IS NULL",
    )
    .bind(id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(|| missing("task"))?;
    let was_done = row.get::<String, _>("status") == "done";
    let from_reminders = row.get::<String, _>("source") == "reminders";
    let source_id: Option<String> = row.get("source_id");
    let mut project_id: Option<i64> = row.get("project_id");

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
    if let Some(d) = due_date {
        qb.push(", due_date = ").push_bind(d);
    }
    if let Some(t) = due_time {
        qb.push(", due_time = ").push_bind(t);
    }

    let mut mirror: Option<bool> = None;
    let position = p.position.filter(|p| p.is_finite());
    if let Some(status) = &p.status {
        let pos = match position {
            Some(pos) => pos,
            None => next_position(&mut tx, project_id, status).await?,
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
        "SELECT title, notes, status, position, project_id, area, due_date, due_time
           FROM tasks WHERE id = ? AND deleted_at IS NULL",
    )
    .bind(id)
    .fetch_optional(pool)
    .await?
    .ok_or_else(|| missing("task"))?;
    Ok(TaskPatch {
        title: Some(r.get("title")),
        notes: Some(r.get("notes")),
        status: Some(r.get("status")),
        position: Some(r.get("position")),
        project_id: Some(r.get("project_id")),
        area: Some(r.get("area")),
        due_date: Some(r.get("due_date")),
        due_time: Some(r.get("due_time")),
    })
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
}
