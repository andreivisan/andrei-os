//! Files on a card: pictures of ideas, PDFs, anything. The bytes live in
//! `<data>/files/<hash>`; a picture also gets a small preview, so a board never
//! has to load the originals.

use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, SystemTime};

use anyhow::Context;
use futures_util::{Stream, StreamExt};
use serde::Serialize;
use sha2::{Digest, Sha256};
use sqlx::{FromRow, SqlitePool};
use tokio::io::AsyncWriteExt;
use tokio::process::Command;

use super::{invalid, missing};
use crate::config::Config;
use crate::time::{iso_utc, now_iso};

pub const MAX_SIZE: u64 = 250 * 1024 * 1024;
/// The longer side of a preview: a card's width on a Retina screen.
const PREVIEW: u32 = 720;
/// For formats a browser cannot show: a big picture to look at instead.
const LARGE: u32 = 2400;
/// Removed files can be put back for this long.
const KEEP: Duration = Duration::from_secs(24 * 60 * 60);

#[derive(Debug, Clone, Serialize, FromRow, PartialEq)]
pub struct File {
    pub id: i64,
    pub hash: String,
    pub name: String,
    pub mime: String,
    pub size: i64,
    pub width: Option<i64>,
    pub height: Option<i64>,
    pub cover: bool,
}

const COLUMNS: &str = "id, hash, name, mime, size, width, height, cover";

pub async fn list(pool: &SqlitePool, task: i64) -> sqlx::Result<Vec<File>> {
    let sql = format!(
        "SELECT {COLUMNS} FROM task_files WHERE task_id = ? AND removed_at IS NULL ORDER BY id"
    );
    sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(task)
        .fetch_all(pool)
        .await
}

/// Which of the three to serve.
#[derive(Clone, Copy, PartialEq)]
pub enum Size {
    Original,
    Preview,
    Large,
}

/// None when `hash` is not one: it becomes part of a path.
pub fn path(cfg: &Config, hash: &str, size: Size) -> Option<PathBuf> {
    let ok = hash.len() == 32 && hash.bytes().all(|b| b.is_ascii_hexdigit());
    let end = match size {
        Size::Original => "",
        Size::Preview => ".preview.jpg",
        Size::Large => ".large.jpg",
    };
    ok.then(|| cfg.files_dir().join(format!("{hash}{end}")))
}

/// What a file is, from its first bytes; its name only decides between formats
/// that have no signature. What the browser claims is not used.
fn sniff(head: &[u8], name: &str) -> &'static str {
    let brand = |b: &[&[u8]]| head.get(4..8) == Some(b"ftyp") && b.contains(&&head[8..12]);
    match head {
        [0x89, b'P', b'N', b'G', ..] => return "image/png",
        [0xFF, 0xD8, 0xFF, ..] => return "image/jpeg",
        [b'G', b'I', b'F', b'8', ..] => return "image/gif",
        [b'B', b'M', ..] => return "image/bmp",
        [b'I', b'I', b'*', 0, ..] | [b'M', b'M', 0, b'*', ..] => return "image/tiff",
        [b'%', b'P', b'D', b'F', ..] => return "application/pdf",
        _ if head.starts_with(b"RIFF") && head.get(8..12) == Some(b"WEBP") => return "image/webp",
        _ if head.len() >= 12 && brand(&[b"heic", b"heix", b"mif1", b"msf1"]) => {
            return "image/heic";
        }
        _ if head.len() >= 12 && brand(&[b"avif", b"avis"]) => return "image/avif",
        _ => {}
    }
    let ext = Path::new(name)
        .extension()
        .map(|e| e.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "svg" => "image/svg+xml",
        "mp4" | "m4v" => "video/mp4",
        "mov" => "video/quicktime",
        "webm" => "video/webm",
        "mp3" => "audio/mpeg",
        "m4a" => "audio/mp4",
        "wav" => "audio/wav",
        // everything a person reads as text, without letting a page run
        "txt" | "md" | "csv" | "json" | "toml" | "yaml" | "yml" | "log" | "rs" | "py" | "js"
        | "ts" | "c" | "h" | "sh" | "xml" | "html" | "htm" | "css"
            if !head.contains(&0) =>
        {
            "text/plain"
        }
        _ => "application/octet-stream",
    }
}

/// Formats Safari and Chrome do not both show.
pub fn needs_large(mime: &str) -> bool {
    matches!(mime, "image/heic" | "image/tiff")
}

/// Receive a file, and put it on the card.
pub async fn add<E>(
    cfg: &Config,
    pool: &SqlitePool,
    task: i64,
    name: &str,
    mut body: impl Stream<Item = Result<axum::body::Bytes, E>> + Unpin,
) -> anyhow::Result<File>
where
    E: std::error::Error + Send + Sync + 'static,
{
    // only the last part, without characters that would confuse a header or a path
    let name: String = name
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or("")
        .chars()
        .filter(|c| !c.is_control())
        .take(200)
        .collect();
    let name = if name.trim().is_empty() {
        "file".to_string()
    } else {
        name.trim().to_string()
    };
    if !exists(pool, task).await? {
        return Err(missing("task"));
    }

    // Under a name of its own until it is complete; dropped if anything fails.
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir = cfg.files_dir();
    let part = Part(dir.join(format!("{}-{n}.part", std::process::id())));
    let mut out = tokio::fs::File::create(&part.0)
        .await
        .with_context(|| format!("cannot write to {}", dir.display()))?;
    let (mut hash, mut size, mut head) = (Sha256::new(), 0u64, Vec::new());
    while let Some(chunk) = body.next().await {
        let chunk = chunk?;
        size += chunk.len() as u64;
        if size > MAX_SIZE {
            return Err(invalid(format!(
                "the file is too big ({} MB at most)",
                MAX_SIZE / 1024 / 1024
            )));
        }
        if head.len() < 512 {
            head.extend_from_slice(&chunk[..chunk.len().min(512)]);
        }
        hash.update(&chunk);
        out.write_all(&chunk).await?;
    }
    out.flush().await?;
    drop(out);
    if size == 0 {
        return Err(invalid("the file is empty"));
    }
    let hash: String = hash.finalize()[..16]
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let mime = sniff(&head, &name);
    let original = path(cfg, &hash, Size::Original).expect("a hash made here");
    // Also when it is there already: the new date keeps `sweep` away from it.
    tokio::fs::rename(&part.0, &original).await?;
    let shape = match preview(cfg, &hash, mime).await {
        Ok(s) => s,
        Err(e) => {
            tracing::warn!("no preview for {mime}: {e:#}");
            None
        }
    };

    let mut tx = crate::db::write(pool).await?;
    // the first picture of a card is the one it shows
    let sql = format!(
        "INSERT INTO task_files (task_id, hash, name, mime, size, width, height, cover)
         SELECT ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?6 IS NOT NULL AND NOT EXISTS
             (SELECT 1 FROM task_files WHERE task_id = ?1 AND width IS NOT NULL AND removed_at IS NULL)
         RETURNING {COLUMNS}"
    );
    let file = sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(task)
        .bind(&hash)
        .bind(&name)
        .bind(mime)
        .bind(size as i64)
        .bind(shape.map(|s| s.0))
        .bind(shape.map(|s| s.1))
        .fetch_one(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(file)
}

async fn exists(pool: &SqlitePool, task: i64) -> sqlx::Result<bool> {
    sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM tasks WHERE id = ? AND deleted_at IS NULL)")
        .bind(task)
        .fetch_one(pool)
        .await
}

/// A file being received. Gone when dropped, unless it was moved into place.
struct Part(PathBuf);

impl Drop for Part {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Make the small picture (and the large one where needed) with `sips`, which
/// comes with macOS and reads everything a Mac or an iPhone produces.
/// Returns the preview's width and height as seen, None for other files.
async fn preview(cfg: &Config, hash: &str, mime: &str) -> anyhow::Result<Option<(u32, u32)>> {
    let picture = mime.starts_with("image/") && mime != "image/svg+xml";
    if !picture && mime != "application/pdf" {
        return Ok(None);
    }
    let file = |s| path(cfg, hash, s).expect("a hash made here");
    let small = file(Size::Preview);
    if !small.exists() {
        let from = file(Size::Original);
        let longest = longest_side(&from).await?;
        if needs_large(mime) {
            shrink(&from, &file(Size::Large), longest.min(LARGE)).await?;
        }
        // last, because its presence says that all is done
        shrink(&from, &small, longest.min(PREVIEW)).await?;
    }
    Ok(Some(
        jpeg_shape(&tokio::fs::read(&small).await?).context("unreadable preview")?,
    ))
}

/// sips would also make a small picture bigger, so it has to be asked first.
async fn longest_side(from: &Path) -> anyhow::Result<u32> {
    let ask = ["-g", "pixelWidth", "-g", "pixelHeight"];
    let longest = sips(&ask, from, None)
        .await?
        .lines()
        .filter_map(|l| l.split(": ").nth(1)?.trim().parse::<f64>().ok())
        .fold(0.0, f64::max) as u32;
    if longest == 0 {
        anyhow::bail!("not a picture sips can read");
    }
    Ok(longest)
}

/// Any picture macOS can read, as a JPEG no longer than `most` on a side. For a
/// model: it does not see the note that says how to turn a picture, so this one
/// is upright by itself, and has no notes (such as where it was taken) at all.
pub async fn as_jpeg(from: &Path, most: u32) -> anyhow::Result<Vec<u8>> {
    let to = temporary();
    shrink(from, &to.0, longest_side(from).await?.min(most)).await?;
    let mut jpeg = tokio::fs::read(&to.0).await?;
    // 2, 4, 5 and 7 are mirrored: no camera makes those
    let turn = match exif(&jpeg).and_then(|part| exif_orientation(&jpeg[part][10..])) {
        Some(3) => Some("180"),
        Some(6) => Some("90"),
        Some(8) => Some("270"),
        _ => None,
    };
    if let Some(degrees) = turn {
        let turned = temporary();
        sips(&["-r", degrees], &to.0, Some(&turned.0)).await?;
        jpeg = tokio::fs::read(&turned.0).await?;
    }
    while let Some(part) = exif(&jpeg) {
        jpeg.drain(part);
    }
    Ok(jpeg)
}

/// The same for a picture that is not a file yet. Also its width and height.
pub async fn picture(bytes: &[u8], most: u32) -> anyhow::Result<(Vec<u8>, (u32, u32))> {
    let readable = sniff(bytes, "").starts_with("image/");
    if !readable {
        return Err(invalid("this is not a picture I can read"));
    }
    let from = temporary();
    tokio::fs::write(&from.0, bytes).await?;
    let jpeg = as_jpeg(&from.0, most).await.map_err(|e| {
        tracing::warn!("a picture for the assistant: {e:#}");
        invalid("this picture could not be read")
    })?;
    let shape = jpeg_shape(&jpeg).context("unreadable JPEG from sips")?;
    Ok((jpeg, shape))
}

/// A name for a file that is gone again when this is dropped.
fn temporary() -> Part {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    Part(std::env::temp_dir().join(format!(
        "andrei-os-{}-{}.jpg",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    )))
}

async fn shrink(from: &Path, to: &Path, longest: u32) -> anyhow::Result<()> {
    let longest = longest.to_string();
    let args = [
        "-s",
        "format",
        "jpeg",
        "-s",
        "formatOptions",
        "78",
        "-Z",
        &longest,
    ];
    sips(&args, from, Some(to)).await.map(|_| ())
}

async fn sips(args: &[&str], from: &Path, to: Option<&Path>) -> anyhow::Result<String> {
    let mut c = Command::new("/usr/bin/sips");
    c.args(args).arg(from).kill_on_drop(true);
    if let Some(to) = to {
        c.arg("--out").arg(to);
    }
    let out = tokio::time::timeout(Duration::from_secs(30), c.output())
        .await
        .context("sips took too long")??;
    // it reports some failures with exit code 0
    if !out.status.success() || to.is_some_and(|t| !t.exists()) {
        anyhow::bail!("sips: {}", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Width and height of a JPEG as it is shown: a phone held upright stores the
/// picture lying down, with a note (Exif orientation 5 to 8) to turn it.
fn jpeg_shape(b: &[u8]) -> Option<(u32, u32)> {
    let turned = exif(b)
        .and_then(|part| exif_orientation(&b[part][10..]))
        .is_some_and(|o| (5..=8).contains(&o));
    // the frame headers; C4, C8 and CC are something else
    let (_, frame) =
        parts(b).find(|(m, _)| (0xC0..=0xCF).contains(m) && !matches!(m, 0xC4 | 0xC8 | 0xCC))?;
    let frame = &b[frame];
    let side = |i: usize| {
        Some(u32::from(u16::from_be_bytes([
            *frame.get(i)?,
            *frame.get(i + 1)?,
        ])))
    };
    let (h, w) = (side(5)?, side(7)?);
    Some(if turned { (h, w) } else { (w, h) })
}

/// The parts of a JPEG before the picture itself: which kind, and where, with
/// the four bytes that say so.
fn parts(b: &[u8]) -> impl Iterator<Item = (u8, Range<usize>)> {
    let mut i = 2;
    std::iter::from_fn(move || {
        let head = b.get(i..i + 4)?;
        let part = i..i + 2 + usize::from(u16::from_be_bytes([head[2], head[3]]));
        // DA: from here on it is the picture
        if head[0] != 0xFF || head[1] == 0xDA || part.end > b.len() || part.len() < 4 {
            return None;
        }
        i = part.end;
        Some((head[1], part))
    })
}

fn exif(b: &[u8]) -> Option<Range<usize>> {
    parts(b)
        .find(|(m, part)| *m == 0xE1 && b[part.clone()][4..].starts_with(b"Exif\0\0"))
        .map(|(_, part)| part)
}

fn exif_orientation(t: &[u8]) -> Option<u16> {
    let big = t.starts_with(b"MM");
    let num = |i: usize, n: usize| {
        let mut v = t.get(i..i + n)?.to_vec();
        if !big {
            v.reverse();
        }
        Some(v.iter().fold(0usize, |a, b| a << 8 | usize::from(*b)))
    };
    let dir = num(4, 4)?;
    (0..num(dir, 2)?)
        .map(|n| dir + 2 + n * 12)
        .find(|e| num(*e, 2) == Some(0x0112))
        .and_then(|e| num(e + 8, 2))
        .map(|o| o as u16)
}

/// Show this picture on the card, or (None) no picture.
pub async fn set_cover(pool: &SqlitePool, id: i64, on: bool) -> anyhow::Result<()> {
    let n = sqlx::query(
        "UPDATE task_files SET cover = (id = ?1 AND ?2 AND width IS NOT NULL)
          WHERE task_id = (SELECT task_id FROM task_files WHERE id = ?1 AND removed_at IS NULL)",
    )
    .bind(id)
    .bind(on)
    .execute(pool)
    .await?
    .rows_affected();
    if n == 0 {
        return Err(missing("file"));
    }
    Ok(())
}

/// Take a file off its card, or put it back.
pub async fn set_removed(pool: &SqlitePool, id: i64, removed: bool) -> anyhow::Result<()> {
    let mut tx = crate::db::write(pool).await?;
    let task: Option<i64> = sqlx::query_scalar(
        "UPDATE task_files SET removed_at = ? WHERE id = ? AND (removed_at IS NULL) = ? RETURNING task_id",
    )
    .bind(removed.then(now_iso))
    .bind(id)
    .bind(removed)
    .fetch_optional(&mut *tx)
    .await?;
    let task = task.ok_or_else(|| missing("file"))?;
    // The cover went away: the next picture takes over. It came back: only one stays.
    sqlx::query(
        "UPDATE task_files SET cover = (id = COALESCE(
                (SELECT id FROM task_files WHERE task_id = ?1 AND cover AND removed_at IS NULL ORDER BY id = ?2 DESC LIMIT 1),
                (SELECT id FROM task_files WHERE task_id = ?1 AND width IS NOT NULL AND removed_at IS NULL ORDER BY id LIMIT 1)))
          WHERE task_id = ?1 AND removed_at IS NULL AND EXISTS (SELECT 1 FROM task_files WHERE id = ?2 AND cover)",
    )
    .bind(task)
    .bind(id)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

/// Delete what no card uses any more. Recent files are left alone: one may just
/// have arrived, before its card knows about it.
pub async fn sweep(cfg: &Config, pool: &SqlitePool) -> anyhow::Result<usize> {
    let limit = SystemTime::now() - KEEP;
    sqlx::query("DELETE FROM task_files WHERE removed_at < ?")
        .bind(iso_utc(limit.into()))
        .execute(pool)
        .await?;
    let used: std::collections::HashSet<String> =
        sqlx::query_scalar("SELECT DISTINCT hash FROM task_files")
            .fetch_all(pool)
            .await?
            .into_iter()
            .collect();
    let mut gone = 0;
    let mut dir = tokio::fs::read_dir(cfg.files_dir()).await?;
    while let Some(e) = dir.next_entry().await? {
        let name = e.file_name().to_string_lossy().into_owned();
        let old = e.metadata().await?.modified()? < limit;
        // only names this module makes
        let hash = name.split('.').next().unwrap_or("");
        let ours = name.ends_with(".part") || path(cfg, hash, Size::Original).is_some();
        if ours && old && !used.contains(hash) {
            tokio::fs::remove_file(e.path()).await?;
            gone += 1;
        }
    }
    Ok(gone)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::service::tasks::{self, NewTask};
    use crate::web::AppState;

    /// A 2x1 GIF.
    const GIF: &[u8] =
        b"GIF89a\x02\0\x01\0\x80\0\0\xff\0\0\0\0\xff,\0\0\0\0\x02\0\x01\0\0\x02\x02\x44\x0a\0;";

    async fn put(st: &AppState, task: i64, name: &str, data: &[u8]) -> anyhow::Result<File> {
        // in pieces, as it arrives over the network
        let parts: Vec<Result<axum::body::Bytes, std::io::Error>> = data
            .chunks(7)
            .map(|c| Ok(axum::body::Bytes::copy_from_slice(c)))
            .collect();
        add(
            &st.cfg,
            &st.pool,
            task,
            name,
            futures_util::stream::iter(parts),
        )
        .await
    }

    async fn card(st: &AppState) -> i64 {
        let t = NewTask {
            title: "Lens".into(),
            ..Default::default()
        };
        tasks::create(&st.pool, t).await.unwrap()
    }

    #[test]
    fn types_come_from_the_content() {
        assert_eq!(sniff(b"\x89PNG\r\n\x1a\n", "x.txt"), "image/png");
        assert_eq!(sniff(b"\0\0\0\x18ftypheic\0\0", "a"), "image/heic");
        assert_eq!(sniff(b"<script>alert(1)</script>", "a.html"), "text/plain");
        assert_eq!(sniff(b"<script>", "a.png"), "application/octet-stream");
        assert_eq!(sniff(b"a\0b", "a.txt"), "application/octet-stream");
        assert_eq!(sniff(b"", ""), "application/octet-stream");
    }

    #[test]
    fn upright_photos_are_measured_as_seen() {
        let frame = b"\xff\xc0\0\x0b\x08\x01\xe0\x02\xd0\x01\x01\x11\0"; // 720 x 480
        let note = |o: u8| {
            let mut v =
                b"\xff\xe1\0\x22Exif\0\0MM\0*\0\0\0\x08\0\x01\x01\x12\0\x03\0\0\0\x01\0".to_vec();
            v.extend([o, 0, 0, 0, 0, 0, 0]);
            v
        };
        let jpeg = |o| [b"\xff\xd8".to_vec(), note(o), frame.to_vec()].concat();
        assert_eq!(jpeg_shape(&jpeg(1)), Some((720, 480)));
        assert_eq!(jpeg_shape(&jpeg(6)), Some((480, 720)));
        assert_eq!(
            jpeg_shape(&[b"\xff\xd8".to_vec(), frame.to_vec()].concat()),
            Some((720, 480))
        );
        assert_eq!(jpeg_shape(b"\xff\xd8\xff"), None);
        let part = exif(&jpeg(6)).unwrap();
        let mut bare = jpeg(6);
        bare.drain(part);
        assert_eq!((exif(&bare), jpeg_shape(&bare)), (None, Some((720, 480))));
        for cut in 0..jpeg(6).len() {
            jpeg_shape(&jpeg(6)[..cut]); // damaged files must not panic
        }
    }

    #[tokio::test]
    async fn pictures_for_the_model() {
        let (jpeg, shape) = picture(GIF, 1280).await.unwrap();
        assert_eq!(shape, (2, 1), "never made bigger");
        assert!(sniff(&jpeg, "") == "image/jpeg" && exif(&jpeg).is_none());
        for bad in [&b"hello"[..], b"", b"%PDF-1.4", b"GIF89a but not really"] {
            assert!(picture(bad, 1280).await.is_err());
        }
    }

    #[test]
    fn only_a_hash_becomes_a_path() {
        let cfg = Config::from_env().unwrap();
        assert!(path(&cfg, &"a1".repeat(16), Size::Original).is_some());
        for bad in ["", "../../etc/passwd", &"zz".repeat(16), &"a".repeat(31)] {
            assert!(path(&cfg, bad, Size::Original).is_none(), "{bad}");
        }
    }

    #[tokio::test]
    async fn covers_copies_and_removal() {
        let (_dir, st) = AppState::for_tests().await;
        let id = card(&st).await;
        let text = put(&st, id, "../notes.md", b"# hi").await.unwrap();
        assert_eq!(
            (text.name.as_str(), text.cover, text.width),
            ("notes.md", false, None)
        );
        let a = put(&st, id, "a.gif", GIF).await.unwrap();
        assert!(a.cover, "the first picture");
        assert_eq!(a.mime, "image/gif");
        let b = put(&st, id, "b.gif", GIF).await.unwrap();
        assert_eq!((b.cover, &b.hash), (false, &a.hash));

        // a copy of the card has them too, and shares the bytes
        let copy = tasks::copy(&st.pool, id).await.unwrap();
        assert_eq!(list(&st.pool, copy).await.unwrap().len(), 3);

        let covers = async |t| -> Vec<bool> {
            let all = list(&st.pool, t).await.unwrap();
            all.iter().map(|f| f.cover).collect()
        };
        set_removed(&st.pool, a.id, true).await.unwrap();
        assert_eq!(
            covers(id).await,
            [false, true],
            "the next picture takes over"
        );
        set_removed(&st.pool, a.id, false).await.unwrap();
        assert_eq!(covers(id).await, [false, true, false], "and gives it back");
        set_cover(&st.pool, a.id, false).await.unwrap();
        assert_eq!(covers(id).await, [false; 3]);
        assert!(set_removed(&st.pool, 999, true).await.is_err());
    }

    #[tokio::test]
    async fn refused_uploads_leave_nothing_behind() {
        let (_dir, st) = AppState::for_tests().await;
        let id = card(&st).await;
        assert!(put(&st, id, "empty", b"").await.is_err());
        assert!(put(&st, 999, "x", b"x").await.is_err());
        let broken = put(&st, id, "broken.gif", b"GIF89a but not really")
            .await
            .unwrap();
        assert_eq!(broken.width, None, "kept as a plain file");
        let left: Vec<_> = std::fs::read_dir(st.cfg.files_dir()).unwrap().collect();
        assert_eq!(left.len(), 1);
    }

    #[tokio::test]
    async fn sweeping_spares_what_is_used_or_new() {
        let (_dir, st) = AppState::for_tests().await;
        let id = card(&st).await;
        let used = put(&st, id, "used", b"used").await.unwrap();
        let gone = put(&st, id, "gone", b"gone").await.unwrap();
        set_removed(&st.pool, gone.id, true).await.unwrap();
        assert_eq!(
            sweep(&st.cfg, &st.pool).await.unwrap(),
            0,
            "can still be undone"
        );

        let old = SystemTime::now() - KEEP * 2;
        for h in [&used.hash, &gone.hash] {
            let f = std::fs::File::open(path(&st.cfg, h, Size::Original).unwrap()).unwrap();
            f.set_modified(old).unwrap();
        }
        std::fs::write(st.cfg.files_dir().join("mine.txt"), "x").unwrap();
        sqlx::query("UPDATE task_files SET removed_at = '2020-01-01T00:00:00Z' WHERE id = ?")
            .bind(gone.id)
            .execute(&st.pool)
            .await
            .unwrap();
        assert_eq!(sweep(&st.cfg, &st.pool).await.unwrap(), 1);
        assert!(path(&st.cfg, &used.hash, Size::Original).unwrap().exists());
        assert!(!path(&st.cfg, &gone.hash, Size::Original).unwrap().exists());
        assert!(st.cfg.files_dir().join("mine.txt").exists());
    }
}
