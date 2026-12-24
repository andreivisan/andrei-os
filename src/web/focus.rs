//! The focus timer's API, and the watcher that rings when time is up.

use std::time::Duration;

use axum::Json;
use axum::extract::{Query, State};
use axum::response::sse::{Event, KeepAlive, Sse};
use chrono::Utc;
use futures_util::stream::{self, Stream};
use serde::Deserialize;
use serde_json::{Value, json};

use super::AppState;
use super::error::ApiError;
use crate::apple::notify;
use crate::service::focus::{self, Action, Rang, Settings};

type ApiResult = Result<Json<Value>, ApiError>;

pub fn now() -> i64 {
    Utc::now().timestamp_millis()
}

/// The timer with the last week.
pub async fn get(State(st): State<AppState>) -> ApiResult {
    settle(&st).await?;
    show(&st).await
}

async fn show(st: &AppState) -> ApiResult {
    let mut v = serde_json::to_value(focus::timer(&st.pool, st.cfg.tz, now()).await?)?;
    v["week"] = serde_json::to_value(focus::week(&st.pool, st.cfg.tz, now()).await?)?;
    Ok(Json(v))
}

pub async fn act(State(st): State<AppState>, Json(a): Json<Action>) -> ApiResult {
    focus::act(&st.pool, st.cfg.tz, now(), a).await?;
    st.timer_changed.send_replace(());
    show(&st).await
}

pub async fn settings(State(st): State<AppState>, Json(s): Json<Settings>) -> ApiResult {
    focus::set_settings(&st.pool, s).await?;
    st.timer_changed.send_replace(());
    show(&st).await
}

/// As text, for the page's first paint.
pub async fn state_json(st: &AppState) -> anyhow::Result<String> {
    Ok(json!(focus::timer(&st.pool, st.cfg.tz, now()).await?).to_string())
}

/// Move the timer on if its time is up, and say so.
async fn settle(st: &AppState) -> anyhow::Result<()> {
    let Some(rang) = focus::settle(&st.pool, st.cfg.tz, now()).await? else {
        return Ok(());
    };
    st.timer_changed.send_replace(());
    if st.cfg.notify {
        let sound = focus::timer(&st.pool, st.cfg.tz, now())
            .await?
            .settings
            .sound;
        let (title, text) = match rang {
            Rang::Focus { task, minutes } => (
                format!("Take a {minutes} minute break"),
                task.map_or("Focus session done.".into(), |t| {
                    format!("Done focusing on {t}.")
                }),
            ),
            Rang::Break { task } => (
                "The break is over".into(),
                task.map_or("Start when you are ready.".into(), |t| format!("Next: {t}")),
            ),
        };
        notify::ring(&title, &text, sound);
    }
    Ok(())
}

#[derive(Deserialize)]
pub struct LiveQ {
    /// This page has the focus.
    #[serde(default)]
    focused: bool,
}

/// Counts as a page with the focus for as long as it lives.
struct Here(AppState);

impl Here {
    fn new(st: &AppState) -> Self {
        st.focused.send_modify(|n| *n += 1);
        Self(st.clone())
    }
}

impl Drop for Here {
    fn drop(&mut self) {
        self.0.focused.send_modify(|n| *n -= 1);
    }
}

pub async fn used_here(st: &AppState) -> anyhow::Result<()> {
    let Some(address) = &st.cfg.bind else {
        return Ok(());
    };
    sqlx::query(
        "INSERT INTO settings (key, value) VALUES ('last_used', ?1)
         ON CONFLICT(key) DO UPDATE SET value = ?1 WHERE value <> ?1",
    )
    .bind(address)
    .execute(&st.pool)
    .await?;
    Ok(())
}

/// The timer as it changes. Each visible page keeps this open and says whether
/// it has the focus; when a page goes away, however it does, so does the
/// connection.
pub async fn live(
    State(st): State<AppState>,
    Query(q): Query<LiveQ>,
) -> Result<Sse<impl Stream<Item = anyhow::Result<Event>>>, ApiError> {
    let mut changed = st.timer_changed.subscribe();
    changed.mark_changed(); // begin with how it is now
    let here = q.focused.then(|| Here::new(&st));
    if q.focused {
        used_here(&st).await?;
    }
    let events = stream::unfold((st, changed, here), async |(st, mut changed, here)| {
        changed.changed().await.ok()?;
        let event = match state_json(&st).await {
            Ok(t) => Ok(Event::default().data(t)),
            Err(e) => Err(e),
        };
        Some((event, (st, changed, here)))
    });
    Ok(Sse::new(events).keep_alive(KeepAlive::default()))
}

/// Sleeps until the running phase ends. Never for long, because the clock this
/// waits on stands still while the computer sleeps.
pub async fn watch(st: AppState) {
    let mut changed = st.timer_changed.subscribe();
    loop {
        changed.mark_unchanged();
        let wait = match focus::left(&st.pool, now()).await {
            Ok(None) => Duration::from_secs(3600),
            Ok(Some(ms)) => Duration::from_millis(ms.clamp(0, 20_000) as u64),
            Err(e) => {
                tracing::warn!("focus timer: {e:#}");
                Duration::from_secs(20)
            }
        };
        tokio::select! {
            () = tokio::time::sleep(wait) => {}
            _ = changed.changed() => continue,
        }
        if let Err(e) = settle(&st).await {
            tracing::warn!("focus timer: {e:#}");
            tokio::time::sleep(Duration::from_secs(5)).await;
        }
    }
}
