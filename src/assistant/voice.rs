//! Speaking to the assistant: what the microphone heard, as text.
//!
//! The browser sends plain samples, so nothing has to be decoded and what you
//! say is never written to disk. Same model as for the recordings in notes
//! (`sync::audio`). It loads while you speak (half a second, but several on the
//! first use after a new build, when macOS compiles its GPU code) and stays in
//! memory for the next question.

use std::sync::Arc;
use std::time::Duration;

use tokio::sync::Mutex;
use transcribe_rs::whisper_cpp::{WhisperEngine, WhisperInferenceParams};

use crate::config::Config;
use crate::service::invalid;
use crate::sync::audio::{LANGUAGE, load_model, whisper_ready};

const RATE: usize = 16_000;
/// The browser stops by itself after five minutes; a little more than that.
pub const MAX_BYTES: usize = 310 * RATE * 2;
/// How long the model (1.6 GB) stays in memory after the last question.
const KEEP: Duration = Duration::from_secs(3 * 60);
/// Below this level (of 1.0) for the whole recording, nobody spoke. Whisper
/// must not see it: it makes up a polite "Thank you" out of silence.
const SILENCE: f32 = 0.002;

#[derive(Default)]
struct Slot {
    engine: Option<WhisperEngine>,
    /// Counts uses, to tell whether there was one since.
    uses: u64,
}

#[derive(Default)]
pub struct Voice(Arc<Mutex<Slot>>);

impl Voice {
    /// Load the model while the user is still speaking.
    pub async fn prepare(&self, cfg: &Config) -> anyhow::Result<()> {
        self.with_engine(cfg, |_| Ok(())).await
    }

    /// `pcm`: 16 kHz, mono, 16 bits, little-endian. `names` are words Whisper
    /// could not know, such as those of your projects.
    pub async fn transcribe(
        &self,
        cfg: &Config,
        pcm: &[u8],
        names: &[String],
    ) -> anyhow::Result<String> {
        let mut samples = samples(pcm);
        if samples.len() < RATE / 4 {
            return Err(invalid("that was too short to understand"));
        }
        if loudest(&samples) < SILENCE {
            return Err(invalid(
                "I heard nothing. Is the right microphone on, and may the browser use it?",
            ));
        }
        // whisper.cpp refuses less than a second, and cuts off a last word
        // that ends with the recording.
        let padded = (samples.len() + RATE / 2).max(RATE * 3 / 2);
        samples.resize(padded, 0.0);
        let params = WhisperInferenceParams {
            language: Some(LANGUAGE.into()),
            // Whisper takes this for what was said before, and spells alike:
            // without it "Hudward" came out as "HotWord". A list that starts
            // with a label worked better than the bare names.
            initial_prompt: (!names.is_empty()).then(|| format!("AndreiOS: {}.", names.join(", "))),
            ..Default::default()
        };
        let text = self
            .with_engine(cfg, move |engine| {
                Ok(engine.transcribe_with(&samples, &params)?.text)
            })
            .await?;
        spoken(&text).ok_or_else(|| invalid("I could not make out any words"))
    }

    async fn with_engine<T: Send + 'static>(
        &self,
        cfg: &Config,
        work: impl FnOnce(&mut WhisperEngine) -> anyhow::Result<T> + Send + 'static,
    ) -> anyhow::Result<T> {
        let path = whisper_ready(cfg).map_err(invalid)?;
        let mut slot = self.0.clone().lock_owned().await;
        let (uses, result) = tokio::task::spawn_blocking(move || {
            let engine = match &mut slot.engine {
                Some(engine) => engine,
                none => none.insert(load_model(&path)?),
            };
            let result = work(engine);
            slot.uses += 1;
            anyhow::Ok((slot.uses, result))
        })
        .await??;
        let slot = self.0.clone();
        tokio::spawn(async move {
            tokio::time::sleep(KEEP).await;
            let mut slot = slot.lock().await;
            if slot.uses == uses {
                slot.engine = None;
            }
        });
        result
    }
}

fn samples(pcm: &[u8]) -> Vec<f32> {
    let (pairs, _half) = pcm.as_chunks::<2>();
    pairs
        .iter()
        .map(|b| f32::from(i16::from_le_bytes(*b)) / 32768.0)
        .collect()
}

/// The level of the loudest tenth of a second: a click is not speech.
fn loudest(samples: &[f32]) -> f32 {
    samples
        .chunks(RATE / 10)
        .map(|c| (c.iter().map(|s| s * s).sum::<f32>() / c.len() as f32).sqrt())
        .fold(0.0, f32::max)
}

/// Without the notes Whisper makes on sounds, "[BLANK_AUDIO]" or "(music)".
fn spoken(text: &str) -> Option<String> {
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let note = |open, close| text.starts_with(open) && text.ends_with(close);
    let silent = note('[', ']') || note('(', ')') || !text.contains(char::is_alphanumeric);
    (!silent).then_some(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(level: f32, secs: f32) -> Vec<f32> {
        (0..(RATE as f32 * secs) as usize)
            .map(|i| level * (i as f32 * 0.2).sin())
            .collect()
    }

    #[test]
    fn samples_are_little_endian_and_a_half_one_is_dropped() {
        assert_eq!(samples(&[0, 0, 0, 0x40, 0, 0x80, 7]), vec![0.0, 0.5, -1.0]);
    }

    #[test]
    fn silence_is_told_from_speech() {
        assert!(loudest(&[]) < SILENCE);
        assert!(loudest(&tone(0.001, 2.0)) < SILENCE);
        // quiet, and only for a moment
        let mut quiet = vec![0.0; RATE * 3];
        quiet.extend(tone(0.02, 0.3));
        assert!(loudest(&quiet) > SILENCE);
        // a single click
        let mut click = vec![0.0; RATE];
        click[500] = 0.05;
        assert!(loudest(&click) < SILENCE);
    }

    #[test]
    fn notes_on_sounds_are_not_words() {
        assert_eq!(
            spoken(" What is \n next? ").as_deref(),
            Some("What is next?")
        );
        for nothing in ["", " . ", "[BLANK_AUDIO]", "(upbeat music)"] {
            assert_eq!(spoken(nothing), None, "{nothing:?}");
        }
    }

    #[tokio::test]
    async fn silence_and_a_missing_model_are_reported_without_loading_anything() {
        let mut cfg = Config::from_env().unwrap();
        cfg.whisper_model = "/nowhere/ggml.bin".into();
        let voice = Voice::default();
        let said = async |pcm: Vec<f32>| {
            let bytes: Vec<u8> = pcm
                .iter()
                .flat_map(|s| ((s * 32767.0) as i16).to_le_bytes())
                .collect();
            voice
                .transcribe(&cfg, &bytes, &[])
                .await
                .unwrap_err()
                .to_string()
        };
        assert!(said(tone(0.3, 0.1)).await.contains("too short"));
        assert!(said(vec![0.0; RATE]).await.contains("heard nothing"));
        assert!(said(tone(0.3, 1.0)).await.contains("/nowhere/ggml.bin"));
    }
}
