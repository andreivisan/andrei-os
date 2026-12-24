//! Notes written in AndreiOS (by you or the assistant), as opposed to the ones
//! synced from Apple Notes, which stay read-only here.
//!
//! They are ordinary rows in `notes` with no `apple_id`. Their Markdown lives in
//! `<data>/app-notes/`, next to `content/`, because the Notes sync owns
//! `content/` and deletes every file there that Apple Notes doesn't have.

use std::path::Path;

use sqlx::{Row, SqliteConnection, SqlitePool};

use super::{invalid, missing};
use crate::config::Config;
use crate::model::area_from_folder;
use crate::sync::notes::{deepest_project, read_markdown, reindex};
use crate::text::{hash_hex, match_key, slugify};
use crate::time::now_iso;

/// `notes.rel_path` is relative to `content/`.
const REL_DIR: &str = "../app-notes/";

#[derive(Debug, Clone)]
pub struct AppNote {
    pub slug: String,
    pub title: String,
    pub folder: String,
    pub markdown: String,
}

fn write_file(cfg: &Config, n: &AppNote, created: &str) -> std::io::Result<()> {
    let q = |s: &str| serde_json::Value::from(s).to_string();
    std::fs::write(
        cfg.app_notes_dir().join(format!("{}.md", n.slug)),
        format!(
            "---\ntitle: {}\nfolder: {}\ncreated: {created}\nmodified: {}\n---\n\n{}\n",
            q(&n.title),
            q(&n.folder),
            now_iso(),
            n.markdown.trim()
        ),
    )
}

/// "/learning/rust/" -> the existing spelling "Learning/Rust", if there is one.
async fn known_folder(conn: &mut SqliteConnection, folder: &str) -> anyhow::Result<String> {
    let wanted: Vec<&str> = folder
        .split('/')
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != "." && *s != "..")
        .collect();
    let wanted = wanted.join("/");
    let known: Vec<String> =
        sqlx::query_scalar("SELECT folder_path FROM notes UNION SELECT folder_path FROM projects")
            .fetch_all(conn)
            .await?;
    let key = |s: &str| s.split('/').map(match_key).collect::<Vec<_>>();
    let k = key(&wanted);
    Ok(known.into_iter().find(|f| key(f) == k).unwrap_or(wanted))
}

async fn title_owner(
    conn: &mut SqliteConnection,
    title: &str,
    except: Option<&str>,
) -> anyhow::Result<Option<String>> {
    Ok(
        sqlx::query_scalar("SELECT slug FROM notes WHERE title_key = ? AND slug IS NOT ? LIMIT 1")
            .bind(match_key(title))
            .bind(except)
            .fetch_optional(conn)
            .await?,
    )
}

fn check(title: &str, markdown: &str) -> anyhow::Result<()> {
    if match_key(title).is_empty() {
        return Err(invalid("title is required"));
    }
    if markdown.trim().is_empty() {
        return Err(invalid("the note is empty"));
    }
    Ok(())
}

pub async fn create(
    cfg: &Config,
    pool: &SqlitePool,
    title: &str,
    folder: &str,
    markdown: &str,
) -> anyhow::Result<String> {
    check(title, markdown)?;
    let mut tx = crate::db::write(pool).await?;
    if let Some(slug) = title_owner(&mut tx, title, None).await? {
        return Err(invalid(format!(
            "a note with this title already exists (slug: {slug})"
        )));
    }
    let base = match slugify(title) {
        s if s.is_empty() => "note".to_string(),
        s => s,
    };
    let taken: Vec<String> = sqlx::query_scalar("SELECT slug FROM notes")
        .fetch_all(&mut *tx)
        .await?;
    let slug = std::iter::once(base.clone())
        .chain((2..).map(|n| format!("{base}-{n}")))
        .find(|s| !taken.contains(s))
        .expect("the suffixes never run out");
    let projects: Vec<(String, i64)> =
        sqlx::query_as("SELECT folder_path, id FROM projects WHERE archived = 0")
            .fetch_all(&mut *tx)
            .await?;
    let n = AppNote {
        slug,
        title: title.trim().to_string(),
        folder: known_folder(&mut tx, folder).await?,
        markdown: markdown.to_string(),
    };
    let now = now_iso();
    sqlx::query(
        "INSERT INTO notes (slug, title, title_key, area, folder_path, project_id, rel_path, content_hash, created_at, modified_at)
         VALUES (?,?,?,?,?,?,?,?,?,?)",
    )
    .bind(&n.slug)
    .bind(&n.title)
    .bind(match_key(&n.title))
    .bind(area_from_folder(&n.folder))
    .bind(&n.folder)
    .bind(deepest_project(&projects, &n.folder))
    .bind(format!("{REL_DIR}{}.md", n.slug))
    .bind(hash_hex(&[&n.title, &n.markdown, &n.folder]))
    .bind(&now)
    .bind(&now)
    .execute(&mut *tx)
    .await?;
    write_file(cfg, &n, &now)?;
    reindex(&mut tx, &cfg.content_dir()).await?;
    tx.commit().await?;
    Ok(n.slug)
}

pub async fn get(cfg: &Config, pool: &SqlitePool, slug: &str) -> anyhow::Result<AppNote> {
    let r = sqlx::query("SELECT apple_id, title, folder_path, rel_path FROM notes WHERE slug = ?")
        .bind(slug)
        .fetch_optional(pool)
        .await?
        .ok_or_else(|| missing("note"))?;
    if r.get::<Option<String>, _>("apple_id").is_some() {
        return Err(invalid(
            "this note comes from Apple Notes and is read-only here: edit it in Apple Notes",
        ));
    }
    Ok(AppNote {
        slug: slug.to_string(),
        title: r.get("title"),
        folder: r.get("folder_path"),
        markdown: read_markdown(&cfg.content_dir().join(r.get::<String, _>("rel_path"))),
    })
}

/// Replace title and text. The slug never changes, so links keep working.
pub async fn update(
    cfg: &Config,
    pool: &SqlitePool,
    slug: &str,
    title: &str,
    markdown: &str,
) -> anyhow::Result<()> {
    check(title, markdown)?;
    let mut n = get(cfg, pool, slug).await?;
    n.title = title.trim().to_string();
    n.markdown = markdown.to_string();
    let mut tx = crate::db::write(pool).await?;
    if title_owner(&mut tx, &n.title, Some(slug)).await?.is_some() {
        return Err(invalid("another note already has this title"));
    }
    let created: String = sqlx::query_scalar(
        "UPDATE notes SET title = ?, title_key = ?, content_hash = ?, modified_at = ? WHERE slug = ? RETURNING created_at",
    )
    .bind(&n.title)
    .bind(match_key(&n.title))
    .bind(hash_hex(&[&n.title, &n.markdown, &n.folder]))
    .bind(now_iso())
    .bind(slug)
    .fetch_one(&mut *tx)
    .await?;
    write_file(cfg, &n, &created)?;
    reindex(&mut tx, &cfg.content_dir()).await?;
    tx.commit().await?;
    Ok(())
}

pub async fn delete(cfg: &Config, pool: &SqlitePool, slug: &str) -> anyhow::Result<()> {
    get(cfg, pool, slug).await?; // refuses Apple notes
    let mut tx = crate::db::write(pool).await?;
    sqlx::query("DELETE FROM notes WHERE slug = ? AND apple_id IS NULL")
        .bind(slug)
        .execute(&mut *tx)
        .await?;
    reindex(&mut tx, &cfg.content_dir()).await?;
    tx.commit().await?;
    remove_file(&cfg.app_notes_dir().join(format!("{slug}.md")));
    Ok(())
}

fn remove_file(path: &Path) {
    if let Err(e) = std::fs::remove_file(path) {
        tracing::warn!("remove {}: {e}", path.display());
    }
}

/// AndreiOS builds from before app notes existed rename every slug to "tmp-…"
/// while syncing and only restore Apple's. If such a build (say, an old
/// launchd install) shares this database, put ours back from the file name.
pub async fn repair_slugs(pool: &SqlitePool) -> sqlx::Result<u64> {
    let stem = format!(
        "substr(rel_path, {}, length(rel_path) - {})",
        REL_DIR.len() + 1,
        REL_DIR.len() + 3
    );
    let sql = format!(
        "UPDATE OR IGNORE notes SET slug = {stem} WHERE apple_id IS NULL AND slug LIKE 'tmp-%' AND slug <> {stem}"
    );
    // built from constants only
    Ok(sqlx::query(sqlx::AssertSqlSafe(sql))
        .execute(pool)
        .await?
        .rows_affected())
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn setup() -> (tempfile::TempDir, Config, SqlitePool) {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = Config::from_env().unwrap();
        cfg.data_dir = dir.path().to_path_buf();
        cfg.ensure_dirs().unwrap();
        (dir, cfg, crate::db::open_memory().await.unwrap())
    }

    #[tokio::test]
    async fn write_edit_search_delete() {
        let (_d, cfg, p) = setup().await;
        let slug = create(
            &cfg,
            &p,
            "Pinning in Rust",
            "learning/rust",
            "Why `Pin` exists.",
        )
        .await
        .unwrap();
        assert_eq!(slug, "pinning-in-rust");
        let n = get(&cfg, &p, &slug).await.unwrap();
        assert_eq!(n.markdown.trim(), "Why `Pin` exists.");
        let area: String = sqlx::query_scalar("SELECT area FROM notes")
            .fetch_one(&p)
            .await
            .unwrap();
        assert_eq!(area, "learning");
        assert!(
            create(&cfg, &p, "pinning in rust", "", "again")
                .await
                .is_err()
        );

        update(
            &cfg,
            &p,
            &slug,
            "Pinning, explained",
            "Self-references move.",
        )
        .await
        .unwrap();
        let hits: i64 =
            sqlx::query_scalar("SELECT count(*) FROM notes_fts WHERE notes_fts MATCH 'references'")
                .fetch_one(&p)
                .await
                .unwrap();
        assert_eq!(hits, 1);

        delete(&cfg, &p, &slug).await.unwrap();
        assert!(get(&cfg, &p, &slug).await.is_err());
        assert_eq!(std::fs::read_dir(cfg.app_notes_dir()).unwrap().count(), 0);
    }

    #[tokio::test]
    async fn a_folder_cannot_leave_the_tree() {
        let (_d, cfg, p) = setup().await;
        let slug = create(&cfg, &p, "../../x", "../../etc", "text")
            .await
            .unwrap();
        assert_eq!(slug, "x");
        assert_eq!(get(&cfg, &p, &slug).await.unwrap().folder, "etc");
        assert!(cfg.app_notes_dir().join("x.md").exists());
    }

    #[tokio::test]
    async fn apple_notes_are_read_only_and_slugs_can_be_repaired() {
        let (_d, cfg, p) = setup().await;
        sqlx::query("INSERT INTO notes (apple_id, slug, title, title_key, area, folder_path, rel_path, content_hash, created_at, modified_at)
                     VALUES ('A','apple','Apple','apple','inbox','','apple.md','','','')")
            .execute(&p)
            .await
            .unwrap();
        assert!(update(&cfg, &p, "apple", "x", "y").await.is_err());
        assert!(delete(&cfg, &p, "apple").await.is_err());

        create(&cfg, &p, "Mine", "", "text").await.unwrap();
        sqlx::query("UPDATE notes SET slug = 'tmp-' || id")
            .execute(&p)
            .await
            .unwrap();
        assert_eq!(repair_slugs(&p).await.unwrap(), 1);
        assert!(get(&cfg, &p, "mine").await.is_ok());
    }
}
