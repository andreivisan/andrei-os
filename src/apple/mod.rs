//! Readers for Apple's local stores. Everything here is read-only; the only
//! write to Apple data is `writeback`, which goes through AppleScript.

pub mod calendar;
pub mod notes;
pub mod notify;
pub mod reminders;
pub mod writeback;

use std::io::ErrorKind;
use std::path::Path;

use sqlx::{Row, SqlitePool};

/// macOS keeps this program from reading Apple's data.
#[derive(Debug, thiserror::Error)]
#[error("no Full Disk Access")]
pub struct NoAccess;

/// Tells a missing permission from a broken database: SQLite reports both as
/// "unable to open database file".
pub fn check_access(path: &Path) -> Result<(), NoAccess> {
    let opened = if path.is_dir() {
        std::fs::read_dir(path).map(drop)
    } else {
        std::fs::File::open(path).map(drop)
    };
    match opened {
        Err(e) if e.kind() == ErrorKind::PermissionDenied => Err(NoAccess),
        _ => Ok(()),
    }
}

/// Which program macOS wants the permission for, and how to give it.
pub fn how_to_allow() -> &'static str {
    let by_launchd = std::os::unix::process::parent_id() == 1;
    let in_app = std::env::current_exe().is_ok_and(|p| p.to_string_lossy().contains(".app/"));
    match (by_launchd, in_app) {
        (true, true) => {
            "Switch on AndreiOS in the list. If it is not there, press + and choose AndreiOS in the Applications folder of your home folder. Then restart it: launchctl kickstart -k gui/$(id -u)/com.andreios.server"
        }
        (true, false) => {
            "Run deploy/install.sh once. It installs AndreiOS as an app that macOS recognises again after every update."
        }
        (false, _) => {
            "Switch on the terminal app you started AndreiOS from, then quit and reopen that app."
        }
    }
}

/// Resolve a Core Data entity number by name (Z_ENT values differ between
/// machines and macOS versions, so never hardcode them).
pub(crate) async fn entity_id(pool: &SqlitePool, name: &str) -> anyhow::Result<Option<i64>> {
    let row = sqlx::query("SELECT Z_ENT FROM Z_PRIMARYKEY WHERE Z_NAME = ?")
        .bind(name)
        .fetch_optional(pool)
        .await?;
    Ok(row.map(|r| r.get::<i64, _>(0)))
}

/// Column names of a table (PRAGMA table_info).
pub(crate) async fn columns(pool: &SqlitePool, table: &str) -> anyhow::Result<Vec<String>> {
    // table names cannot be bound as parameters; only call with trusted constants
    debug_assert!(table.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'));
    let rows = sqlx::query(sqlx::AssertSqlSafe(format!("PRAGMA table_info({table})")))
        .fetch_all(pool)
        .await?;
    Ok(rows.iter().map(|r| r.get::<String, _>("name")).collect())
}

/// Core Data generates numbered relationship columns (ZREMINDER3, ZNOTE1, ...)
/// whose numbers drift between OS versions. Among the columns of `table`
/// starting with `prefix` followed only by digits, pick the one most populated
/// for rows of entity `ent`.
pub(crate) async fn discover_fk_column(
    pool: &SqlitePool,
    table: &str,
    prefix: &str,
    ent: i64,
) -> anyhow::Result<Option<String>> {
    let mut best: Option<(String, i64)> = None;
    for col in columns(pool, table).await? {
        let Some(rest) = col.strip_prefix(prefix) else {
            continue;
        };
        if !rest.chars().all(|c| c.is_ascii_digit()) {
            continue;
        }
        let n: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT count(*) FROM {table} WHERE Z_ENT = ? AND {col} IS NOT NULL"
        )))
        .bind(ent)
        .fetch_one(pool)
        .await?;
        if n > 0 && best.as_ref().is_none_or(|(_, b)| n > *b) {
            best = Some((col, n));
        }
    }
    Ok(best.map(|(c, _)| c))
}
