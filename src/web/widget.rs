//! Runs the timer's window outside the browser (`crate::widget`): starts it,
//! tells it what to show, and does what is clicked there.
//!
//! It shows while the timer is in use and no page of the app has the focus.

use std::process::Stdio;
use std::time::Duration;

use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::time::{Instant, sleep};

use super::AppState;
use super::focus::now;
use crate::service::focus::{self, Action, Timer};
use crate::widget::{Button, Click, Face};

/// Between two windows, or while a page reloads, nothing has the focus either.
const AWAY_AFTER: Duration = Duration::from_millis(400);
/// Another server on the same data can change the timer without telling.
const LOOK_AGAIN: Duration = Duration::from_secs(1);
const RESTART_AFTER: Duration = Duration::from_secs(10);

/// The window's process. Dropping it ends it.
struct Window {
    _child: Child,
    stdin: ChildStdin,
    clicks: Lines<BufReader<ChildStdout>>,
}

impl Window {
    fn open() -> anyhow::Result<Self> {
        let mut child = Command::new(std::env::current_exe()?)
            .arg("widget")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()?;
        let (Some(stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
            anyhow::bail!("no pipes");
        };
        Ok(Self {
            _child: child,
            stdin,
            clicks: BufReader::new(stdout).lines(),
        })
    }

    async fn show(&mut self, face: Option<&Face>) -> anyhow::Result<()> {
        let mut line = serde_json::to_vec(&face)?;
        line.push(b'\n');
        Ok(self.stdin.write_all(&line).await?)
    }
}

/// None = the timer is not in use.
fn face(t: &Timer) -> Option<Face> {
    let phase = t.phase.as_deref()?;
    let rest = phase != "focus";
    let every = t.settings.every;
    let mut done = t.done % every;
    if rest && done == 0 {
        done = every; // the break after the last one
    }
    let title = match (&t.task, phase) {
        (_, "short") => "Short break",
        (_, "long") => "Long break",
        (Some(task), _) => &task.title,
        (None, _) if t.running => "Focus",
        (None, _) => "Ready to focus",
    };
    Some(Face {
        title: title.to_string(),
        rest,
        ends: t.running.then_some(t.at + t.left),
        left: if t.running { 0 } else { t.left },
        length: t.length,
        done,
        every,
        button: match (t.running, rest) {
            (true, true) => Button::SkipBreak,
            (true, false) => Button::Pause,
            (false, _) => Button::Start,
        },
    })
}

/// The big button does what it shows.
fn action(t: &Timer) -> Action {
    match (t.phase.as_deref(), t.running) {
        (Some("focus"), true) => Action::Pause,
        (Some("focus"), false) => Action::Resume,
        _ => Action::Start {
            task_id: t.task.as_ref().map(|t| t.id),
        },
    }
}

pub async fn run(st: AppState) {
    let mut timer = st.timer_changed.subscribe();
    let mut focused = st.focused.subscribe();
    let mut window: Option<Window> = None;
    let mut opened = None::<Instant>;
    let mut shown = None;
    let mut hidden = false; // closed there, until the user has been back here
    loop {
        let here = *focused.borrow_and_update() > 0;
        hidden &= !here;
        timer.mark_unchanged();
        let want = if here || hidden {
            None
        } else {
            wanted(&st).await.unwrap_or_else(|e| {
                tracing::warn!("focus widget: {e:#}");
                None
            })
        };
        if want.is_some() && window.is_none() && opened.is_none_or(|t| t.elapsed() > RESTART_AFTER)
        {
            opened = Some(Instant::now());
            match Window::open() {
                Ok(w) => window = Some(w),
                Err(e) => tracing::warn!("focus widget: {e:#}"),
            }
        }
        if let Some(w) = window.as_mut().filter(|_| shown != want) {
            match w.show(want.as_ref()).await {
                Ok(()) => shown = want.clone(),
                Err(_) => (window, shown) = (None, None),
            }
        }
        tokio::select! {
            _ = timer.changed() => {}
            _ = focused.changed() => {
                if *focused.borrow() == 0 {
                    sleep(AWAY_AFTER).await;
                }
            }
            () = sleep(LOOK_AGAIN), if want.is_some() => {}
            line = next(&mut window) => match line {
                Some(line) => match serde_json::from_str(&line) {
                    Ok(Click::Hide) => hidden = true,
                    Ok(click) => {
                        if let Err(e) = clicked(&st, click).await {
                            tracing::warn!("focus widget: {e:#}");
                        }
                    }
                    Err(e) => tracing::warn!("focus widget said {line:?}: {e}"),
                },
                None => {
                    tracing::warn!("the focus widget has ended");
                    (window, shown) = (None, None);
                }
            },
        }
    }
}

async fn next(w: &mut Option<Window>) -> Option<String> {
    match w {
        Some(w) => w.clicks.next_line().await.ok().flatten(),
        None => std::future::pending().await,
    }
}

async fn wanted(st: &AppState) -> anyhow::Result<Option<Face>> {
    let t = focus::timer(&st.pool, st.cfg.tz, now()).await?;
    if t.phase.is_none() || !t.settings.widget {
        return Ok(None);
    }
    // of several servers on the same data, only the one last used shows it
    let last: Option<String> =
        sqlx::query_scalar("SELECT value FROM settings WHERE key = 'last_used'")
            .fetch_optional(&st.pool)
            .await?;
    if last.is_some() && last != st.cfg.bind {
        return Ok(None);
    }
    Ok(face(&t))
}

async fn clicked(st: &AppState, click: Click) -> anyhow::Result<()> {
    let action = match click {
        Click::Stop => Action::Stop,
        _ => action(&focus::timer(&st.pool, st.cfg.tz, now()).await?),
    };
    focus::act(&st.pool, st.cfg.tz, now(), action).await?;
    st.timer_changed.send_replace(());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn timer(st: &AppState, a: Option<Action>) -> Timer {
        if let Some(a) = a {
            focus::act(&st.pool, st.cfg.tz, now(), a).await.unwrap();
        }
        focus::timer(&st.pool, st.cfg.tz, now()).await.unwrap()
    }

    #[tokio::test]
    async fn shows_the_timer_and_its_button_does_what_it_shows() {
        let (_dir, st) = AppState::for_tests().await;
        assert_eq!(face(&timer(&st, None).await), None);

        let t = timer(&st, Some(Action::Start { task_id: None })).await;
        let f = face(&t).unwrap();
        assert_eq!((f.title.as_str(), f.button), ("Focus", Button::Pause));
        assert_eq!(f.ends, Some(t.at + t.left));
        // the same however often one looks, or the window would be told each second
        assert_eq!(face(&timer(&st, None).await).unwrap(), f);

        clicked(&st, Click::Button).await.unwrap();
        let f = face(&timer(&st, None).await).unwrap();
        assert_eq!((f.ends, f.button), (None, Button::Start));
        assert!(f.left > 0);

        // let the session end: a break, which the button skips
        clicked(&st, Click::Button).await.unwrap();
        sqlx::query("UPDATE focus_timer SET running_since = running_since - length_ms")
            .execute(&st.pool)
            .await
            .unwrap();
        focus::settle(&st.pool, st.cfg.tz, now()).await.unwrap();
        let f = face(&timer(&st, None).await).unwrap();
        assert_eq!((f.rest, f.done, f.button), (true, 1, Button::SkipBreak));
        clicked(&st, Click::Button).await.unwrap();
        let f = face(&timer(&st, None).await).unwrap();
        assert_eq!((f.rest, f.done, f.button), (false, 1, Button::Pause));

        clicked(&st, Click::Stop).await.unwrap();
        assert_eq!(face(&timer(&st, None).await), None);
    }

    #[tokio::test]
    async fn only_the_server_last_used_shows_it() {
        let (_dir, mut st) = AppState::for_tests().await;
        std::sync::Arc::make_mut(&mut st.cfg).bind = Some("127.0.0.1:4001".into());
        timer(&st, Some(Action::Start { task_id: None })).await;
        assert!(wanted(&st).await.unwrap().is_some());
        super::super::focus::used_here(&st).await.unwrap();
        assert!(wanted(&st).await.unwrap().is_some());
        let mut other = st.clone();
        std::sync::Arc::make_mut(&mut other.cfg).bind = Some("127.0.0.1:4000".into());
        super::super::focus::used_here(&other).await.unwrap();
        assert!(wanted(&st).await.unwrap().is_none());
        assert!(wanted(&other).await.unwrap().is_some());
        // switched off
        let s = focus::Settings {
            widget: false,
            ..Default::default()
        };
        focus::set_settings(&st.pool, s).await.unwrap();
        assert!(wanted(&other).await.unwrap().is_none());
    }
}
