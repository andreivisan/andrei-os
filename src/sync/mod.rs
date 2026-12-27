//! Sync orchestration. Each source runs independently: one failing source
//! (e.g. a missing permission) never blocks the others.

pub mod audio;
pub mod calendar;
pub mod library;
pub mod notes;
pub mod reminders;
pub mod tasks;

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use serde::{Deserialize, Serialize};
use sqlx::SqlitePool;

use crate::apple::NoAccess;
use crate::config::Config;
use crate::time::now_iso;

#[derive(Debug, Default, Serialize, Deserialize, Clone)]
pub struct SyncReport {
    pub started_at: String,
    pub finished_at: String,
    pub ok: bool,
    pub lines: Vec<String>,
    pub warnings: Vec<String>,
    pub errors: Vec<String>,
}

/// (file, size, modified) of a source's database files. SQLite writes land in
/// the -wal file first, so that one counts too.
type Fingerprint = Vec<(PathBuf, u64, SystemTime)>;

/// What each source looked like after it was last read successfully. A source
/// that still looks the same is skipped: most of the 96 syncs a day find
/// nothing new.
#[derive(Default)]
pub struct SyncCache {
    notes: Option<Fingerprint>,
    reminders: Option<Fingerprint>,
    /// With the day, because the imported window moves with it.
    calendar: Option<(Fingerprint, chrono::NaiveDate)>,
}

fn fingerprint(files: impl IntoIterator<Item = PathBuf>) -> Fingerprint {
    let mut f: Fingerprint = files
        .into_iter()
        .filter_map(|p| {
            let m = std::fs::metadata(&p).ok()?;
            Some((p, m.len(), m.modified().ok()?))
        })
        .collect();
    f.sort();
    f
}

fn database(db: &Path) -> Fingerprint {
    let mut wal = db.as_os_str().to_owned();
    wal.push("-wal");
    fingerprint([db.to_path_buf(), wal.into()])
}

fn databases_in(dir: &Path) -> Fingerprint {
    fingerprint(
        std::fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                let name = p.to_string_lossy();
                name.ends_with(".sqlite") || name.ends_with(".sqlite-wal")
            }),
    )
}

/// An unreadable source has no files to compare, and is never "unchanged":
/// reading it has to fail visibly every time.
fn unchanged<T: PartialEq>(now: &T, files: &Fingerprint, last: Option<&T>) -> bool {
    !files.is_empty() && last == Some(now)
}

/// One missing permission blocks all three sources: say so once.
fn failures(failed: Vec<(&str, anyhow::Error)>) -> Vec<String> {
    let (blocked, other): (Vec<_>, Vec<_>) =
        failed.into_iter().partition(|(_, e)| e.is::<NoAccess>());
    let names: Vec<&str> = blocked.iter().map(|(name, _)| *name).collect();
    let names = match names.split_last() {
        Some((last, [])) => Some(last.to_string()),
        Some((last, rest)) => Some(format!("{} and {last}", rest.join(", "))),
        None => None,
    };
    names
        .map(|n| format!("macOS does not let AndreiOS read {n}: it has no Full Disk Access. The Sync page shows how to allow it."))
        .into_iter()
        .chain(other.iter().map(|(name, e)| format!("{name}: {e:#}")))
        .collect()
}

pub async fn run(cfg: &Config, pool: &SqlitePool, cache: &mut SyncCache) -> SyncReport {
    let mut failed = vec![];
    let mut r = SyncReport {
        started_at: now_iso(),
        ..Default::default()
    };

    if let Err(e) = crate::service::notes::repair_slugs(pool).await {
        r.warnings.push(format!("Notes: {e}"));
    }

    // Fingerprints are taken before reading: a change made meanwhile is then
    // picked up by the next sync instead of being missed.
    let now = database(&cfg.notes_db);
    if unchanged(&now, &now, cache.notes.as_ref()) {
        r.lines.push("Notes: no changes".into());
    } else {
        // Reminders are routed to projects, which come from Notes folders.
        cache.reminders = None;
        cache.notes = None;
        match notes::sync(cfg, pool).await {
            Ok(n) => {
                cache.notes = Some(now);
                r.lines.push(format!(
                    "Notes: {} notes, {} projects, {} checklist tasks, {} library items",
                    n.notes, n.projects, n.tasks, n.library
                ));
                r.warnings.extend(n.warnings);
            }
            Err(e) => failed.push(("Notes", e)),
        }
    }

    // Completions made in the app are pushed even when nothing changed there.
    let (written_back, warnings) = reminders::flush_writebacks(pool).await;
    r.warnings.extend(warnings);
    let now = databases_in(&cfg.reminders_stores);
    if written_back == 0 && unchanged(&now, &now, cache.reminders.as_ref()) {
        r.lines.push("Reminders: no changes".into());
    } else {
        cache.reminders = None;
        match reminders::sync(cfg, pool).await {
            Ok(n) => {
                cache.reminders = Some(now);
                r.lines.push(format!(
                    "Reminders: {} read, {} new, {} updated, {} written back",
                    n.seen, n.inserted, n.updated, written_back
                ));
            }
            Err(e) => failed.push(("Reminders", e)),
        }
    }

    let files = database(&cfg.calendar_db);
    let now = (files.clone(), crate::time::today(cfg.tz));
    if unchanged(&now, &files, cache.calendar.as_ref()) {
        r.lines.push("Calendar: no changes".into());
    } else {
        cache.calendar = None;
        match calendar::sync(cfg, pool).await {
            Ok(n) => {
                cache.calendar = Some(now);
                r.lines
                    .push(format!("Calendar: {} event occurrences", n.events));
                r.warnings.extend(n.warnings);
            }
            Err(e) => failed.push(("Calendar", e)),
        }
    }
    r.errors = failures(failed);
    match audio::transcribe(cfg, pool, 10, false).await {
        Ok(n) => {
            if n.transcribed > 0 {
                r.lines
                    .push(format!("Audio: {} transcribed", n.transcribed));
            }
            r.warnings.extend(n.warnings);
        }
        Err(e) => r.errors.push(format!("Audio: {e:#}")),
    }
    match library::fetch_metadata(cfg, pool, 40).await {
        Ok((n, w)) => {
            if n > 0 {
                r.lines.push(format!("Library: metadata for {n} titles"));
            }
            r.warnings.extend(w);
        }
        Err(e) => r.errors.push(format!("Library: {e:#}")),
    }

    r.finished_at = now_iso();
    r.ok = r.errors.is_empty();
    let _ =
        sqlx::query("INSERT INTO sync_runs (started_at, finished_at, ok, report) VALUES (?,?,?,?)")
            .bind(&r.started_at)
            .bind(&r.finished_at)
            .bind(r.ok)
            .bind(serde_json::to_string(&r).unwrap_or_default())
            .execute(pool)
            .await;
    // keep the log short
    let _ = sqlx::query("DELETE FROM sync_runs WHERE id NOT IN (SELECT id FROM sync_runs ORDER BY id DESC LIMIT 200)")
        .execute(pool)
        .await;
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_permission_is_said_once() {
        let blocked = |name| (name, NoAccess.into());
        assert!(failures(vec![]).is_empty());
        let e = failures(vec![
            blocked("Notes"),
            ("Reminders", anyhow::anyhow!("broken")),
            blocked("Calendar"),
        ]);
        assert_eq!(e.len(), 2);
        assert!(e[0].contains("read Notes and Calendar: it has no Full Disk Access"));
        assert_eq!(e[1], "Reminders: broken");
        assert!(failures(vec![blocked("Notes")])[0].contains("read Notes: "));
    }

    #[test]
    fn a_file_that_may_not_be_read_is_told_apart() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.sqlite");
        std::fs::write(&file, "x").unwrap();
        let mode = |p: &Path, m| {
            std::fs::set_permissions(p, std::fs::Permissions::from_mode(m)).unwrap();
        };
        let ok = |p: &Path| crate::apple::check_access(p).is_ok();
        assert!(ok(&file) && ok(dir.path()) && ok(&dir.path().join("missing")));
        mode(&file, 0o000);
        assert!(!ok(&file));
        mode(dir.path(), 0o000);
        assert!(!ok(dir.path()));
        mode(dir.path(), 0o700);
    }

    #[test]
    fn a_source_is_skipped_only_while_its_files_are_the_same() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("a.sqlite");
        assert!(!unchanged(&database(&db), &database(&db), Some(&vec![])));

        std::fs::write(&db, "x").unwrap();
        let before = database(&db);
        assert!(!unchanged(&before, &before, None));
        assert!(unchanged(&database(&db), &database(&db), Some(&before)));

        std::fs::write(dir.path().join("a.sqlite-wal"), "y").unwrap();
        let now = database(&db);
        assert!(!unchanged(&now, &now, Some(&before)));
        assert_eq!(databases_in(dir.path()), now);
    }
}
