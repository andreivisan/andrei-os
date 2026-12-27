use std::path::Path;
use std::str::FromStr;
use std::time::Duration;

use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous};
use sqlx::{Sqlite, SqlitePool, Transaction};

/// Open (creating if needed) the app database and run migrations.
pub async fn open(path: &Path) -> anyhow::Result<SqlitePool> {
    let pool = connect(path).await?;
    let mut migrator = sqlx::migrate!("./migrations");
    // Migrations only ever add things, so an older AndreiOS (the background copy
    // before it is updated) can go on using a newer database.
    migrator.set_ignore_missing(true).run(&pool).await?;
    Ok(pool)
}

/// The assistant's conversations. A file of its own: it has its own migrations
/// (a new one never locks an older AndreiOS out of the main database) and can
/// be deleted without touching the second brain.
pub async fn open_chat(path: &Path) -> anyhow::Result<SqlitePool> {
    let pool = connect(path).await?;
    let mut migrator = sqlx::migrate!("./migrations_chat");
    migrator.set_ignore_missing(true).run(&pool).await?;
    sqlx::raw_sql(include_str!("../migrations_chat/pictures.sql"))
        .execute(&pool)
        .await?;
    Ok(pool)
}

async fn connect(path: &Path) -> anyhow::Result<SqlitePool> {
    let opts = SqliteConnectOptions::new()
        .filename(path)
        .create_if_missing(true)
        .journal_mode(SqliteJournalMode::Wal)
        .synchronous(SqliteSynchronous::Normal)
        .foreign_keys(true)
        .busy_timeout(Duration::from_secs(5));
    let pool = SqlitePoolOptions::new()
        .max_connections(8)
        .connect_with(opts)
        .await?;
    Ok(pool)
}

/// Start a transaction that writes. It takes the write lock at once: one that
/// reads first and wants to write later fails with "database is locked" when
/// another write came in between, without waiting for its turn.
pub async fn write(pool: &SqlitePool) -> sqlx::Result<Transaction<'static, Sqlite>> {
    pool.begin_with("BEGIN IMMEDIATE").await
}

/// In-memory DB for tests. A single connection, because each new connection
/// to `:memory:` would be a separate, empty database.
pub async fn open_memory() -> anyhow::Result<SqlitePool> {
    let opts = SqliteConnectOptions::from_str("sqlite::memory:")?.foreign_keys(true);
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(opts)
        .await?;
    sqlx::migrate!("./migrations").run(&pool).await?;
    Ok(pool)
}

/// Read-only handle to one of Apple's databases. They are in WAL mode and
/// written by the Apple apps concurrently; `read_only` (not `immutable`) keeps
/// SQLite reading the WAL, so we see the latest committed data.
pub async fn open_apple_readonly(path: &Path) -> anyhow::Result<SqlitePool> {
    if !path.exists() {
        anyhow::bail!("{} not found", path.display());
    }
    let opts = SqliteConnectOptions::new()
        .filename(path)
        .read_only(true)
        .busy_timeout(Duration::from_secs(10));
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(opts)
        .await
        .map_err(|e| {
            anyhow::anyhow!(
                "cannot open {}: {e}. If this runs under launchd, grant the binary Full Disk Access.",
                path.display()
            )
        })?;
    Ok(pool)
}
