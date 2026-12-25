//! Transcription of Notes audio recordings, in-process with whisper.cpp.
//!
//! Same stack as `~/dev/rustscribe`: `transcribe-rs` (wrapping whisper-rs)
//! with the Metal backend and energy-adaptive chunking. Apple already stores
//! a transcript for most recordings, which the Notes sync imports, but it
//! mishears a lot ("learn how to drive" for "learn how to die"). So that one
//! only stands until Whisper has listened, or where Whisper finds no words.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Once;
use std::time::Duration;

use sqlx::{Row, SqlitePool};
use tokio::process::Command;
use transcribe_rs::transcriber::{EnergyAdaptiveChunked, EnergyAdaptiveConfig, Transcriber};
use transcribe_rs::whisper_cpp::WhisperEngine;
use transcribe_rs::{SpeechModel, TranscribeOptions};

use crate::config::Config;
use crate::time::now_iso;

#[derive(Debug, Default)]
pub struct AudioReport {
    pub transcribed: usize,
    pub pending: usize,
    pub warnings: Vec<String>,
}

/// The model file, if it is present (a GGML Whisper model is > 50 MB).
pub fn whisper_ready(cfg: &Config) -> Result<PathBuf, String> {
    let ok = std::fs::metadata(&cfg.whisper_model)
        .map(|m| m.len() > 50_000_000)
        .unwrap_or(false);
    if ok {
        Ok(cfg.whisper_model.clone())
    } else {
        Err(format!(
            "Whisper model missing at {} (see README: Transcription)",
            cfg.whisper_model.display()
        ))
    }
}

/// Everything spoken is English. Told so, Whisper does not take a short or
/// unclear sentence for another language, and is spared looking for one.
pub(crate) const LANGUAGE: &str = "en";

static CONFIGURE_ACCELERATOR: Once = Once::new();

/// Load the model (blocking, a few seconds). The accelerator preference is
/// process-wide in transcribe-rs, so it is set once before the first load.
/// whisper.cpp/GGML print hundreds of lines per run; routing them through
/// whisper-rs's hooks (no log backend enabled) drops them. Failures still
/// surface as errors from transcribe-rs.
pub(crate) fn load_model(path: &Path) -> anyhow::Result<WhisperEngine> {
    CONFIGURE_ACCELERATOR.call_once(|| {
        whisper_rs::install_logging_hooks();
        transcribe_rs::set_whisper_accelerator(transcribe_rs::WhisperAccelerator::Gpu);
    });
    WhisperEngine::load(path).map_err(|e| anyhow::anyhow!("load Whisper model: {e}"))
}

/// Transcribe up to `limit` recordings. `force` does all of them again.
pub async fn transcribe(
    cfg: &Config,
    pool: &SqlitePool,
    limit: i64,
    force: bool,
) -> anyhow::Result<AudioReport> {
    let mut report = AudioReport::default();
    let sql = if force {
        "SELECT id, media_path, COALESCE(transcript, '') <> '' AS has_text FROM attachments
          WHERE kind='audio' AND media_path IS NOT NULL ORDER BY id LIMIT ?"
    } else {
        // 'kept': Whisper found nothing, so Apple's stays
        "SELECT id, media_path, COALESCE(transcript, '') <> '' AS has_text FROM attachments
          WHERE kind='audio' AND media_path IS NOT NULL
            AND COALESCE(transcript_source, '') NOT IN ('whisper', 'kept')
          ORDER BY has_text, id DESC LIMIT ?"
    };
    let rows = sqlx::query(sql).bind(limit).fetch_all(pool).await?;
    report.pending = rows.len();
    if rows.is_empty() {
        return Ok(report);
    }
    let model_path = match whisper_ready(cfg) {
        Ok(p) => p,
        Err(e) => {
            let without = rows
                .iter()
                .filter(|r| !r.get::<bool, _>("has_text"))
                .count();
            if without > 0 {
                report
                    .warnings
                    .push(format!("{without} recording(s) without transcript: {e}"));
            }
            return Ok(report);
        }
    };
    // Loaded once per batch and dropped afterwards: the model holds ~1.6 GB
    // that the server should not keep between syncs.
    let mut model = tokio::task::spawn_blocking(move || load_model(&model_path)).await??;

    let work = std::env::temp_dir().join("andrei-os-audio");
    std::fs::create_dir_all(&work)?;
    for r in rows {
        let id: i64 = r.get("id");
        let media: String = r.get("media_path");
        let file = cfg.media_dir().join(media.trim_start_matches("/media/"));
        let wav = work.join(format!("{id}.wav"));
        let result = match to_wav(cfg, &file, &wav).await {
            Ok(()) => {
                let wav_in = wav.clone();
                let (m, res) = tokio::task::spawn_blocking(move || {
                    let res = transcribe_wav(&mut model, &wav_in);
                    (model, res)
                })
                .await?;
                model = m;
                res
            }
            Err(e) => Err(e),
        };
        let _ = std::fs::remove_file(&wav);
        match result {
            // Whisper hears no words: not again at every sync
            Ok(text) if text.is_empty() && r.get("has_text") => {
                sqlx::query("UPDATE attachments SET transcript_source = 'kept' WHERE id = ? AND transcript_source = 'apple'")
                    .bind(id)
                    .execute(pool)
                    .await?;
            }
            Ok(text) if text.is_empty() => report
                .warnings
                .push(format!("transcribe {}: no words in it", file.display())),
            Ok(text) => {
                sqlx::query(
                    "UPDATE attachments SET transcript=?, transcript_source='whisper', transcribed_at=? WHERE id=?",
                )
                .bind(text)
                .bind(now_iso())
                .bind(id)
                .execute(pool)
                .await?;
                report.transcribed += 1;
            }
            Err(e) => report
                .warnings
                .push(format!("transcribe {}: {e}", file.display())),
        }
    }
    if report.transcribed > 0 {
        let mut tx = crate::db::write(pool).await?;
        super::notes::reindex(&mut tx, &cfg.content_dir()).await?;
        tx.commit().await?;
    }
    Ok(report)
}

/// Whisper needs 16 kHz mono 16-bit PCM. Prefer ffmpeg (as rustscribe does);
/// fall back to macOS's own afconvert, which is always present (launchd
/// processes do not see Homebrew's PATH).
async fn to_wav(cfg: &Config, input: &Path, wav: &Path) -> anyhow::Result<()> {
    if !input.is_file() {
        anyhow::bail!("file missing");
    }
    let mut cmd = if cfg.ffmpeg_bin.exists() {
        let mut c = Command::new(&cfg.ffmpeg_bin);
        c.args(["-hide_banner", "-nostdin", "-loglevel", "error", "-y", "-i"])
            .arg(input)
            .args([
                "-map",
                "0:a:0",
                "-vn",
                "-ac",
                "1",
                "-ar",
                "16000",
                "-c:a",
                "pcm_s16le",
            ])
            .arg(wav);
        c
    } else {
        let mut c = Command::new("/usr/bin/afconvert");
        c.args(["-f", "WAVE", "-d", "LEI16@16000", "-c", "1"])
            .arg(input)
            .arg(wav);
        c
    };
    let child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;
    let out = tokio::time::timeout(Duration::from_secs(120), child.wait_with_output())
        .await
        .map_err(|_| anyhow::anyhow!("audio conversion timed out"))??;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        anyhow::bail!("audio conversion failed: {}", err.trim());
    }
    Ok(())
}

/// Feed the WAV to the model in ~25 s chunks cut at quiet points (the
/// rustscribe settings). Empty when there are no words in it.
fn transcribe_wav(model: &mut dyn SpeechModel, wav: &Path) -> anyhow::Result<String> {
    let mut reader = hound::WavReader::open(wav)?;
    let spec = reader.spec();
    if spec.sample_rate != 16_000
        || spec.channels != 1
        || spec.bits_per_sample != 16
        || spec.sample_format != hound::SampleFormat::Int
    {
        anyhow::bail!("expected 16 kHz mono 16-bit PCM, got {spec:?}");
    }
    if reader.duration() == 0 {
        anyhow::bail!("recording contains no audio");
    }
    let config = EnergyAdaptiveConfig {
        target_chunk_secs: 25.0,
        search_window_secs: 2.0,
        padding_secs: 0.0,
        min_chunk_secs: 0.0,
        ..Default::default()
    };
    let options = TranscribeOptions {
        language: Some(LANGUAGE.into()),
        ..Default::default()
    };
    let mut chunker = EnergyAdaptiveChunked::new(config, options);
    let mut buffer: Vec<f32> = Vec::with_capacity(16_000);
    for sample in reader.samples::<i16>() {
        buffer.push(f32::from(sample?) / 32768.0);
        if buffer.len() == 16_000 {
            chunker.feed(model, &buffer)?;
            buffer.clear();
        }
    }
    chunker.feed(model, &buffer)?;
    let result = chunker.finish(model)?;
    Ok(result.text.split_whitespace().collect::<Vec<_>>().join(" "))
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn note_with_recordings(pool: &SqlitePool, rows: &[(i64, Option<&str>, Option<&str>)]) {
        sqlx::query("INSERT INTO notes (id, slug, title, title_key, area, folder_path, rel_path, content_hash, created_at, modified_at)
                     VALUES (1,'n','N','n','inbox','','n.md','','','')")
            .execute(pool)
            .await
            .unwrap();
        for (id, text, source) in rows {
            sqlx::query("INSERT INTO attachments (id, apple_id, note_id, kind, uti, media_path, transcript, transcript_source)
                         VALUES (?1, ?1, 1, 'audio', 'x', '/media/gone.m4a', ?2, ?3)")
                .bind(id)
                .bind(text)
                .bind(source)
                .execute(pool)
                .await
                .unwrap();
        }
    }

    #[tokio::test]
    async fn without_a_model_only_missing_transcripts_are_worth_a_warning() {
        let pool = crate::db::open_memory().await.unwrap();
        let mut cfg = Config::from_env().unwrap();
        cfg.whisper_model = "/nowhere/ggml.bin".into();
        note_with_recordings(&pool, &[(1, Some("hello"), Some("apple"))]).await;
        let r = transcribe(&cfg, &pool, 10, false).await.unwrap();
        assert!(r.warnings.is_empty(), "{:?}", r.warnings);
        sqlx::query("UPDATE attachments SET transcript = NULL, transcript_source = NULL")
            .execute(&pool)
            .await
            .unwrap();
        let r = transcribe(&cfg, &pool, 10, false).await.unwrap();
        assert!(r.warnings[0].starts_with("1 recording(s) without transcript"));
    }

    #[tokio::test]
    async fn what_whisper_did_or_could_not_do_is_not_repeated() {
        let pool = crate::db::open_memory().await.unwrap();
        let mut cfg = Config::from_env().unwrap();
        cfg.whisper_model = "/nowhere/ggml.bin".into();
        note_with_recordings(
            &pool,
            &[
                (1, Some("a"), Some("whisper")),
                (2, Some("b"), Some("kept")),
                (3, Some("c"), Some("apple")),
                (4, None, None),
            ],
        )
        .await;
        let pending = async |force| transcribe(&cfg, &pool, 10, force).await.unwrap().pending;
        assert_eq!(pending(false).await, 2);
        assert_eq!(pending(true).await, 4);
    }
}
