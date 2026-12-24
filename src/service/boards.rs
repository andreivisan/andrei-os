//! Boards: columns, labels and sprints. They belong to the top-level project
//! and are shared by its sub-projects.

use serde::{Deserialize, Serialize};
use sqlx::{FromRow, SqliteConnection, SqlitePool};

use super::{double_option, invalid, missing};
use crate::model::{STATUSES, valid_status};
use crate::time::now_iso;

/// Colours a label can have: the slots of the categorical palette.
pub const COLORS: i64 = 7;

#[derive(Debug, Clone, Serialize, FromRow)]
pub struct Column {
    pub id: i64,
    pub name: String,
    pub status: String,
    pub wip_limit: Option<i64>,
}

#[derive(Debug, Clone, Serialize, FromRow)]
pub struct Label {
    pub id: i64,
    pub name: String,
    pub color: i64,
}

#[derive(Debug, Clone, Serialize, FromRow)]
pub struct Sprint {
    pub id: i64,
    pub name: String,
    pub goal: String,
    pub starts_on: String,
    pub ends_on: String,
    pub closed_at: Option<String>,
}

/// The project whose board `project` is on: its topmost ancestor.
pub async fn root(conn: &mut SqliteConnection, project: i64) -> anyhow::Result<i64> {
    sqlx::query_scalar(
        "WITH RECURSIVE up(id, parent_id) AS (
             SELECT id, parent_id FROM projects WHERE id = ?
             UNION SELECT p.id, p.parent_id FROM projects p JOIN up ON p.id = up.parent_id)
         SELECT id FROM up WHERE parent_id IS NULL",
    )
    .bind(project)
    .fetch_optional(conn)
    .await?
    .ok_or_else(|| invalid("unknown project"))
}

/// The board's columns, left to right. A new board starts with the three
/// statuses.
pub async fn columns(conn: &mut SqliteConnection, board: i64) -> anyhow::Result<Vec<Column>> {
    let sql = "SELECT id, name, status, wip_limit FROM board_columns WHERE project_id = ? ORDER BY position, id";
    let found: Vec<Column> = sqlx::query_as(sql)
        .bind(board)
        .fetch_all(&mut *conn)
        .await?;
    if !found.is_empty() {
        return Ok(found);
    }
    for (i, (key, label)) in STATUSES.iter().enumerate() {
        sqlx::query(
            "INSERT INTO board_columns (project_id, name, status, position) VALUES (?,?,?,?)",
        )
        .bind(board)
        .bind(label)
        .bind(key)
        .bind(i as f64 + 1.0)
        .execute(&mut *conn)
        .await?;
    }
    Ok(sqlx::query_as(sql).bind(board).fetch_all(conn).await?)
}

/// Where a task is shown: its own column while that fits its status, otherwise
/// the first one that does.
pub fn column_for<'a>(
    columns: &'a [Column],
    status: &str,
    column_id: Option<i64>,
) -> Option<&'a Column> {
    columns
        .iter()
        .find(|c| Some(c.id) == column_id && c.status == status)
        .or_else(|| columns.iter().find(|c| c.status == status))
}

pub async fn labels(pool: &SqlitePool, board: i64) -> anyhow::Result<Vec<Label>> {
    Ok(sqlx::query_as(
        "SELECT id, name, color FROM labels WHERE project_id = ? ORDER BY name COLLATE NOCASE",
    )
    .bind(board)
    .fetch_all(pool)
    .await?)
}

/// All sprints, by start date.
pub async fn sprints(pool: &SqlitePool, board: i64) -> anyhow::Result<Vec<Sprint>> {
    Ok(sqlx::query_as(
        "SELECT id, name, goal, starts_on, ends_on, closed_at FROM sprints WHERE project_id = ? ORDER BY starts_on, id",
    )
    .bind(board)
    .fetch_all(pool)
    .await?)
}

fn required(name: &str) -> anyhow::Result<&str> {
    match name.trim() {
        "" => Err(invalid("a name is required")),
        n => Ok(n),
    }
}

// ------------------------------------------------------------------ columns

#[derive(Debug, Deserialize)]
pub struct NewColumn {
    pub name: String,
    #[serde(default)]
    pub status: Option<String>,
}

/// Add a column. New ones are usually another step of the work, so they go
/// before the first "done" column unless told otherwise.
pub async fn add_column(pool: &SqlitePool, project: i64, c: NewColumn) -> anyhow::Result<i64> {
    let name = required(&c.name)?;
    let status = c.status.unwrap_or_else(|| "doing".into());
    if !valid_status(&status) {
        return Err(invalid("invalid status"));
    }
    let mut tx = crate::db::write(pool).await?;
    let board = root(&mut tx, project).await?;
    let all = columns(&mut tx, board).await?;
    let at = if status == "done" {
        all.len()
    } else {
        all.iter()
            .position(|c| c.status == "done")
            .unwrap_or(all.len())
    };
    let id: i64 = sqlx::query_scalar(
        "INSERT INTO board_columns (project_id, name, status, position) VALUES (?,?,?,0) RETURNING id",
    )
    .bind(board)
    .bind(name)
    .bind(&status)
    .fetch_one(&mut *tx)
    .await?;
    let mut order: Vec<i64> = all.iter().map(|c| c.id).collect();
    order.insert(at, id);
    set_order(&mut tx, &order).await?;
    tx.commit().await?;
    Ok(id)
}

async fn set_order(conn: &mut SqliteConnection, ids: &[i64]) -> anyhow::Result<()> {
    for (i, id) in ids.iter().enumerate() {
        sqlx::query("UPDATE board_columns SET position = ? WHERE id = ?")
            .bind(i as f64 + 1.0)
            .bind(id)
            .execute(&mut *conn)
            .await?;
    }
    Ok(())
}

async fn board_of_column(conn: &mut SqliteConnection, id: i64) -> anyhow::Result<i64> {
    sqlx::query_scalar("SELECT project_id FROM board_columns WHERE id = ?")
        .bind(id)
        .fetch_optional(conn)
        .await?
        .ok_or_else(|| missing("column"))
}

/// Tasks shown in a column, archived ones left out.
async fn tasks_in(
    conn: &mut SqliteConnection,
    board: i64,
    column: i64,
) -> anyhow::Result<Vec<i64>> {
    let all = columns(&mut *conn, board).await?;
    let rows: Vec<(i64, String, Option<i64>)> = sqlx::query_as(
        "WITH RECURSIVE family(id) AS (SELECT ? UNION SELECT p.id FROM projects p JOIN family f ON p.parent_id = f.id)
         SELECT id, status, column_id FROM tasks
          WHERE project_id IN (SELECT id FROM family) AND deleted_at IS NULL AND archived_at IS NULL",
    )
    .bind(board)
    .fetch_all(conn)
    .await?;
    Ok(rows
        .into_iter()
        .filter(|(_, status, col)| column_for(&all, status, *col).is_some_and(|c| c.id == column))
        .map(|(id, ..)| id)
        .collect())
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct ColumnPatch {
    pub name: Option<String>,
    pub status: Option<String>,
    #[serde(with = "double_option")]
    pub wip_limit: Option<Option<i64>>,
    /// New place, counted from 0.
    pub index: Option<usize>,
}

pub async fn update_column(pool: &SqlitePool, id: i64, p: ColumnPatch) -> anyhow::Result<()> {
    let mut tx = crate::db::write(pool).await?;
    let board = board_of_column(&mut tx, id).await?;
    let all = columns(&mut tx, board).await?;
    let now = all
        .iter()
        .find(|c| c.id == id)
        .ok_or_else(|| missing("column"))?;
    if let Some(name) = &p.name {
        sqlx::query("UPDATE board_columns SET name = ? WHERE id = ?")
            .bind(required(name)?)
            .bind(id)
            .execute(&mut *tx)
            .await?;
    }
    if let Some(limit) = p.wip_limit {
        if limit.is_some_and(|l| l < 1) {
            return Err(invalid("the limit must be at least 1"));
        }
        sqlx::query("UPDATE board_columns SET wip_limit = ? WHERE id = ?")
            .bind(limit)
            .bind(id)
            .execute(&mut *tx)
            .await?;
    }
    if let Some(status) = p.status.filter(|s| *s != now.status) {
        if !valid_status(&status) {
            return Err(invalid("invalid status"));
        }
        keep_one(&all, now)?;
        // Changing the meaning would complete or reopen every card in it, in
        // Reminders too. That should never be a side effect.
        if !tasks_in(&mut tx, board, id).await?.is_empty() {
            return Err(invalid(
                "move the cards out of this column first: its meaning decides whether they are done",
            ));
        }
        sqlx::query("UPDATE board_columns SET status = ? WHERE id = ?")
            .bind(status)
            .bind(id)
            .execute(&mut *tx)
            .await?;
    }
    if let Some(index) = p.index {
        let mut order: Vec<i64> = all.iter().map(|c| c.id).filter(|c| *c != id).collect();
        order.insert(index.min(order.len()), id);
        set_order(&mut tx, &order).await?;
    }
    tx.commit().await?;
    Ok(())
}

/// Every status needs a column, or its tasks would have nowhere to be shown.
fn keep_one(all: &[Column], c: &Column) -> anyhow::Result<()> {
    if all.iter().any(|o| o.id != c.id && o.status == c.status) {
        return Ok(());
    }
    let label = STATUSES
        .iter()
        .find(|(k, _)| *k == c.status)
        .map_or("", |(_, l)| l);
    Err(invalid(format!(
        "this is the only column that means “{label}”, the board needs one"
    )))
}

/// Its cards move to another column with the same meaning.
pub async fn delete_column(pool: &SqlitePool, id: i64) -> anyhow::Result<()> {
    let mut tx = crate::db::write(pool).await?;
    let board = board_of_column(&mut tx, id).await?;
    let all = columns(&mut tx, board).await?;
    keep_one(
        &all,
        all.iter()
            .find(|c| c.id == id)
            .ok_or_else(|| missing("column"))?,
    )?;
    sqlx::query("DELETE FROM board_columns WHERE id = ?")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(())
}

/// Archive every card in a column. Returns them, so it can be undone.
pub async fn archive_cards(pool: &SqlitePool, column: i64) -> anyhow::Result<Vec<i64>> {
    let mut tx = crate::db::write(pool).await?;
    let board = board_of_column(&mut tx, column).await?;
    let ids = tasks_in(&mut tx, board, column).await?;
    for id in &ids {
        sqlx::query("UPDATE tasks SET archived_at = ? WHERE id = ?")
            .bind(now_iso())
            .bind(id)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    Ok(ids)
}

// ------------------------------------------------------------------ labels

#[derive(Debug, Deserialize)]
pub struct LabelBody {
    pub name: String,
    pub color: Option<i64>,
}

fn check_color(c: i64) -> anyhow::Result<i64> {
    if (1..=COLORS).contains(&c) {
        Ok(c)
    } else {
        Err(invalid("invalid colour"))
    }
}

/// Create a label, or find the one with that name.
pub async fn add_label(pool: &SqlitePool, project: i64, l: LabelBody) -> anyhow::Result<i64> {
    let name = required(&l.name)?;
    let mut tx = crate::db::write(pool).await?;
    let board = root(&mut tx, project).await?;
    let known: Vec<(i64, String, i64)> =
        sqlx::query_as("SELECT id, name, color FROM labels WHERE project_id = ?")
            .bind(board)
            .fetch_all(&mut *tx)
            .await?;
    if let Some((id, ..)) = known
        .iter()
        .find(|(_, n, _)| n.to_lowercase() == name.to_lowercase())
    {
        return Ok(*id);
    }
    // the colour used least so far
    let color = match l.color {
        Some(c) => check_color(c)?,
        None => (1..=COLORS)
            .min_by_key(|c| known.iter().filter(|k| k.2 == *c).count())
            .unwrap_or(1),
    };
    let id = sqlx::query_scalar(
        "INSERT INTO labels (project_id, name, color) VALUES (?,?,?) RETURNING id",
    )
    .bind(board)
    .bind(name)
    .bind(color)
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(id)
}

pub async fn update_label(pool: &SqlitePool, id: i64, l: LabelBody) -> anyhow::Result<()> {
    let color = l.color.map(check_color).transpose()?;
    let n = sqlx::query("UPDATE labels SET name = ?, color = COALESCE(?, color) WHERE id = ?")
        .bind(required(&l.name)?)
        .bind(color)
        .bind(id)
        .execute(pool)
        .await?
        .rows_affected();
    if n == 0 {
        Err(missing("label"))
    } else {
        Ok(())
    }
}

pub async fn delete_label(pool: &SqlitePool, id: i64) -> anyhow::Result<()> {
    let n = sqlx::query("DELETE FROM labels WHERE id = ?")
        .bind(id)
        .execute(pool)
        .await?
        .rows_affected();
    if n == 0 {
        Err(missing("label"))
    } else {
        Ok(())
    }
}

// ------------------------------------------------------------------ sprints

#[derive(Debug, Deserialize)]
pub struct SprintBody {
    pub name: String,
    #[serde(default)]
    pub goal: String,
    pub starts_on: String,
    pub ends_on: String,
}

impl SprintBody {
    fn check(&self) -> anyhow::Result<()> {
        required(&self.name)?;
        let day = |s: &str| {
            chrono::NaiveDate::parse_from_str(s, "%Y-%m-%d").map_err(|_| invalid("invalid date"))
        };
        if day(&self.ends_on)? < day(&self.starts_on)? {
            return Err(invalid("a sprint cannot end before it starts"));
        }
        Ok(())
    }
}

pub async fn add_sprint(pool: &SqlitePool, project: i64, s: SprintBody) -> anyhow::Result<i64> {
    s.check()?;
    let board = root(&mut *pool.acquire().await?, project).await?;
    Ok(sqlx::query_scalar(
        "INSERT INTO sprints (project_id, name, goal, starts_on, ends_on) VALUES (?,?,?,?,?) RETURNING id",
    )
    .bind(board)
    .bind(s.name.trim())
    .bind(s.goal.trim())
    .bind(&s.starts_on)
    .bind(&s.ends_on)
    .fetch_one(pool)
    .await?)
}

pub async fn update_sprint(pool: &SqlitePool, id: i64, s: SprintBody) -> anyhow::Result<()> {
    s.check()?;
    let n = sqlx::query(
        "UPDATE sprints SET name = ?, goal = ?, starts_on = ?, ends_on = ? WHERE id = ?",
    )
    .bind(s.name.trim())
    .bind(s.goal.trim())
    .bind(&s.starts_on)
    .bind(&s.ends_on)
    .bind(id)
    .execute(pool)
    .await?
    .rows_affected();
    if n == 0 {
        Err(missing("sprint"))
    } else {
        Ok(())
    }
}

/// Its cards go back to the backlog.
pub async fn delete_sprint(pool: &SqlitePool, id: i64) -> anyhow::Result<()> {
    let n = sqlx::query("DELETE FROM sprints WHERE id = ?")
        .bind(id)
        .execute(pool)
        .await?
        .rows_affected();
    if n == 0 {
        Err(missing("sprint"))
    } else {
        Ok(())
    }
}

/// Finish a sprint. What is not done moves to `next`, or to the backlog.
/// Returns how many cards moved.
pub async fn close_sprint(pool: &SqlitePool, id: i64, next: Option<i64>) -> anyhow::Result<u64> {
    let mut tx = crate::db::write(pool).await?;
    let board: i64 =
        sqlx::query_scalar("SELECT project_id FROM sprints WHERE id = ? AND closed_at IS NULL")
            .bind(id)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or_else(|| missing("open sprint"))?;
    if let Some(next) = next {
        let ok: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM sprints WHERE id = ? AND id <> ? AND project_id = ? AND closed_at IS NULL)",
        )
        .bind(next)
        .bind(id)
        .bind(board)
        .fetch_one(&mut *tx)
        .await?;
        if !ok {
            return Err(invalid(
                "the unfinished cards need an open sprint of the same board",
            ));
        }
    }
    let moved = sqlx::query("UPDATE tasks SET sprint_id = ? WHERE sprint_id = ? AND status <> 'done' AND deleted_at IS NULL")
        .bind(next)
        .bind(id)
        .execute(&mut *tx)
        .await?
        .rows_affected();
    sqlx::query("UPDATE sprints SET closed_at = ? WHERE id = ?")
        .bind(now_iso())
        .bind(id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(moved)
}

// ------------------------------------------------------------------ checklists, comments

async fn task_exists(pool: &SqlitePool, id: i64) -> anyhow::Result<()> {
    let ok: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM tasks WHERE id = ? AND deleted_at IS NULL)",
    )
    .bind(id)
    .fetch_one(pool)
    .await?;
    if ok { Ok(()) } else { Err(missing("task")) }
}

pub async fn add_check(pool: &SqlitePool, task: i64, text: &str) -> anyhow::Result<i64> {
    let text = required(text)?;
    task_exists(pool, task).await?;
    Ok(
        sqlx::query_scalar("INSERT INTO checklist_items (task_id, text) VALUES (?,?) RETURNING id")
            .bind(task)
            .bind(text)
            .fetch_one(pool)
            .await?,
    )
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct CheckPatch {
    pub text: Option<String>,
    pub done: Option<bool>,
}

pub async fn update_check(pool: &SqlitePool, id: i64, p: CheckPatch) -> anyhow::Result<()> {
    let text = p.text.as_deref().map(required).transpose()?;
    let n = sqlx::query("UPDATE checklist_items SET text = COALESCE(?, text), done = COALESCE(?, done) WHERE id = ?")
        .bind(text)
        .bind(p.done)
        .bind(id)
        .execute(pool)
        .await?
        .rows_affected();
    if n == 0 {
        Err(missing("checklist item"))
    } else {
        Ok(())
    }
}

pub async fn delete_check(pool: &SqlitePool, id: i64) -> anyhow::Result<()> {
    let n = sqlx::query("DELETE FROM checklist_items WHERE id = ?")
        .bind(id)
        .execute(pool)
        .await?
        .rows_affected();
    if n == 0 {
        Err(missing("checklist item"))
    } else {
        Ok(())
    }
}

pub async fn add_comment(pool: &SqlitePool, task: i64, body: &str) -> anyhow::Result<i64> {
    let body = match body.trim() {
        "" => return Err(invalid("the comment is empty")),
        b => b,
    };
    task_exists(pool, task).await?;
    Ok(sqlx::query_scalar(
        "INSERT INTO task_log (task_id, kind, body) VALUES (?, 'comment', ?) RETURNING id",
    )
    .bind(task)
    .bind(body)
    .fetch_one(pool)
    .await?)
}

pub async fn delete_comment(pool: &SqlitePool, id: i64) -> anyhow::Result<()> {
    let n = sqlx::query("DELETE FROM task_log WHERE id = ? AND kind = 'comment'")
        .bind(id)
        .execute(pool)
        .await?
        .rows_affected();
    if n == 0 {
        Err(missing("comment"))
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::service::tasks::{self, NewTask, TaskPatch};

    /// Hud (1) > Agents (2), and Tube (3) with a board of its own.
    async fn pool() -> SqlitePool {
        let p = crate::db::open_memory().await.unwrap();
        for (id, name, parent) in [(1, "Hud", None), (2, "Agents", Some(1)), (3, "Tube", None)] {
            sqlx::query("INSERT INTO projects (id, slug, name, parent_id, folder_path, tag_key) VALUES (?1,?2,?2,?3,?2,?2)")
                .bind(id)
                .bind(name)
                .bind(parent)
                .execute(&p)
                .await
                .unwrap();
        }
        p
    }

    async fn cols(p: &SqlitePool, board: i64) -> Vec<Column> {
        columns(&mut p.acquire().await.unwrap(), board)
            .await
            .unwrap()
    }

    async fn card(p: &SqlitePool, project: i64, title: &str) -> i64 {
        let t = NewTask {
            title: title.into(),
            project_id: Some(project),
            ..Default::default()
        };
        tasks::create(p, t).await.unwrap()
    }

    #[tokio::test]
    async fn sub_projects_share_the_board() {
        let p = pool().await;
        let mut c = p.acquire().await.unwrap();
        assert_eq!(root(&mut c, 2).await.unwrap(), 1);
        assert_eq!(root(&mut c, 1).await.unwrap(), 1);
        assert!(root(&mut c, 99).await.is_err());
        drop(c);
        let names: Vec<String> = cols(&p, 1).await.into_iter().map(|c| c.name).collect();
        assert_eq!(names, ["To do", "Doing", "Done"]);
        let review = add_column(
            &p,
            2,
            NewColumn {
                name: "Review".into(),
                status: None,
            },
        )
        .await
        .unwrap();
        let names: Vec<String> = cols(&p, 1).await.into_iter().map(|c| c.name).collect();
        assert_eq!(names, ["To do", "Doing", "Review", "Done"]);
        update_column(
            &p,
            review,
            ColumnPatch {
                index: Some(0),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(cols(&p, 1).await[0].name, "Review");
        assert_eq!(cols(&p, 3).await.len(), 3);
    }

    #[tokio::test]
    async fn a_column_decides_the_status_and_a_status_finds_a_column() {
        let p = pool().await;
        let review = add_column(
            &p,
            1,
            NewColumn {
                name: "Review".into(),
                status: None,
            },
        )
        .await
        .unwrap();
        let t = card(&p, 2, "a").await;
        tasks::update(
            &p,
            t,
            TaskPatch {
                column_id: Some(Some(review)),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(
            tasks::snapshot(&p, t).await.unwrap().status.as_deref(),
            Some("doing")
        );

        // completed elsewhere: shown under Done although it was in Review
        tasks::update(
            &p,
            t,
            TaskPatch {
                status: Some("done".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let all = cols(&p, 1).await;
        assert_eq!(column_for(&all, "done", Some(review)).unwrap().name, "Done");

        // a column of another board is refused
        let other = cols(&p, 3).await[0].id;
        let e = tasks::update(
            &p,
            t,
            TaskPatch {
                column_id: Some(Some(other)),
                ..Default::default()
            },
        )
        .await;
        assert!(e.is_err());
    }

    #[tokio::test]
    async fn columns_cannot_strand_or_silently_complete_cards() {
        let p = pool().await;
        let all = cols(&p, 1).await;
        assert!(delete_column(&p, all[2].id).await.is_err());
        let review = add_column(
            &p,
            1,
            NewColumn {
                name: "Review".into(),
                status: None,
            },
        )
        .await
        .unwrap();
        let t = card(&p, 1, "a").await;
        tasks::update(
            &p,
            t,
            TaskPatch {
                column_id: Some(Some(review)),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let done = || ColumnPatch {
            status: Some("done".into()),
            ..Default::default()
        };
        assert!(update_column(&p, review, done()).await.is_err());
        delete_column(&p, review).await.unwrap();
        // the card is still in progress, now in Doing
        assert_eq!(
            tasks_in(&mut p.acquire().await.unwrap(), 1, all[1].id)
                .await
                .unwrap(),
            [t]
        );
        assert_eq!(archive_cards(&p, all[1].id).await.unwrap(), [t]);
        assert!(
            tasks_in(&mut p.acquire().await.unwrap(), 1, all[1].id)
                .await
                .unwrap()
                .is_empty()
        );
    }

    #[tokio::test]
    async fn closing_a_sprint_moves_what_is_left() {
        let p = pool().await;
        let body = |n: &str| SprintBody {
            name: n.into(),
            goal: String::new(),
            starts_on: "2026-12-14".into(),
            ends_on: "2026-12-27".into(),
        };
        let one = add_sprint(&p, 2, body("One")).await.unwrap();
        let two = add_sprint(&p, 1, body("Two")).await.unwrap();
        let foreign = add_sprint(&p, 3, body("Tube")).await.unwrap();
        let (a, b) = (card(&p, 2, "a").await, card(&p, 1, "b").await);
        for t in [a, b] {
            tasks::update(
                &p,
                t,
                TaskPatch {
                    sprint_id: Some(Some(one)),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        }
        tasks::update(
            &p,
            a,
            TaskPatch {
                status: Some("done".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert!(close_sprint(&p, one, Some(foreign)).await.is_err());
        assert_eq!(close_sprint(&p, one, Some(two)).await.unwrap(), 1);
        assert!(close_sprint(&p, one, None).await.is_err());
        let sprint = async |t| tasks::snapshot(&p, t).await.unwrap().sprint_id;
        assert_eq!(
            (sprint(a).await, sprint(b).await),
            (Some(Some(one)), Some(Some(two)))
        );
        let backwards = SprintBody {
            ends_on: "2026-01-01".into(),
            ..body("x")
        };
        assert!(add_sprint(&p, 1, backwards).await.is_err());
    }

    #[tokio::test]
    async fn labels_are_found_again_by_name() {
        let p = pool().await;
        let new = |n: &str| LabelBody {
            name: n.into(),
            color: None,
        };
        let bug = add_label(&p, 1, new("Bug")).await.unwrap();
        assert_eq!(add_label(&p, 2, new("bug")).await.unwrap(), bug);
        add_label(&p, 1, new("Idea")).await.unwrap();
        let all = labels(&p, 1).await.unwrap();
        assert_ne!(all[0].color, all[1].color);
    }
}
