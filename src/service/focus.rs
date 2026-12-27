//! The focus (Pomodoro) timer: one for the whole app, with or without a task.
//!
//! Nothing here ticks. What is stored is when the current phase was started, so
//! the time left is a subtraction and a restart or a closed window changes
//! nothing. Whoever notices that a phase is over calls `settle`; the write lock
//! makes sure that only one of them moves the timer on, and rings.

use chrono::{DateTime, Duration, NaiveDate, TimeZone, Utc};
use chrono_tz::Tz;
use serde::{Deserialize, Serialize};
use sqlx::{FromRow, SqliteConnection, SqlitePool};

use super::{invalid, missing};
use crate::time::iso_utc;

/// Lengths in minutes.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub focus: i64,
    pub short: i64,
    pub long: i64,
    /// A long break after this many sessions.
    pub every: i64,
    pub sound: bool,
    /// Show it above other apps while this one is not in use.
    pub widget: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            focus: 25,
            short: 5,
            long: 15,
            every: 4,
            sound: true,
            widget: true,
        }
    }
}

impl Settings {
    fn length_ms(&self, phase: &str) -> i64 {
        60_000
            * match phase {
                "short" => self.short,
                "long" => self.long,
                _ => self.focus,
            }
    }
}

#[derive(Debug, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum Action {
    /// A fresh session. What was running is logged first.
    Start {
        task_id: Option<i64>,
    },
    Pause,
    /// Go on after a pause, or begin the session that waits after a break.
    Resume,
    Stop,
    /// Say what the current session is for.
    Assign {
        task_id: Option<i64>,
    },
}

#[derive(Debug, FromRow)]
struct Row {
    task_id: Option<i64>,
    phase: String,
    length_ms: i64,
    elapsed_ms: i64,
    running_since: Option<i64>,
    /// Of the time elapsed, what is in the log already, for another task.
    logged_ms: i64,
}

impl Row {
    fn elapsed(&self, now: i64) -> i64 {
        // the clock can be set back
        let running = self.running_since.map_or(0, |s| (now - s).max(0));
        (self.elapsed_ms + running).min(self.length_ms)
    }

    /// Spent on the task in this session, and not in the log yet.
    fn unlogged(&self, now: i64) -> i64 {
        if self.phase == "focus" {
            self.elapsed(now) - self.logged_ms
        } else {
            0
        }
    }
}

/// What the timer shows, on every page.
#[derive(Debug, Serialize)]
pub struct Timer {
    /// When this was true, in unix ms. The browser's clock is the same one.
    pub at: i64,
    /// focus, short, long; None = not in use.
    pub phase: Option<String>,
    pub running: bool,
    pub length: i64,
    pub left: i64,
    pub task: Option<TaskRef>,
    /// Ever spent on that task, in ms, this session included.
    pub spent: i64,
    /// Sessions finished today.
    pub done: i64,
    pub settings: Settings,
}

#[derive(Debug, Serialize)]
pub struct TaskRef {
    pub id: i64,
    pub title: String,
}

/// A phase that ended by itself.
#[derive(Debug, PartialEq)]
pub enum Rang {
    Focus { task: Option<String>, minutes: i64 },
    Break { task: Option<String> },
}

async fn settings(conn: &mut SqliteConnection) -> anyhow::Result<Settings> {
    let v: Option<String> = sqlx::query_scalar("SELECT value FROM settings WHERE key = 'focus'")
        .fetch_optional(conn)
        .await?;
    Ok(parse(v.as_deref()))
}

fn parse(v: Option<&str>) -> Settings {
    v.and_then(|v| serde_json::from_str(v).ok())
        .unwrap_or_default()
}

pub async fn set_settings(pool: &SqlitePool, s: Settings) -> anyhow::Result<()> {
    for (name, v, max) in [
        ("a session", s.focus, 180),
        ("a short break", s.short, 60),
        ("a long break", s.long, 120),
    ] {
        if !(1..=max).contains(&v) {
            return Err(invalid(format!("{name} takes 1 to {max} minutes")));
        }
    }
    if !(2..=12).contains(&s.every) {
        return Err(invalid("a long break comes after 2 to 12 sessions"));
    }
    let mut tx = crate::db::write(pool).await?;
    sqlx::query("INSERT INTO settings (key, value) VALUES ('focus', ?) ON CONFLICT(key) DO UPDATE SET value = excluded.value")
        .bind(serde_json::to_string(&s)?)
        .execute(&mut *tx)
        .await?;
    // a session that has not begun yet gets the new length
    sqlx::query("UPDATE focus_timer SET length_ms = ? WHERE phase = 'focus' AND elapsed_ms = 0 AND running_since IS NULL")
        .bind(s.length_ms("focus"))
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(())
}

fn midnight(tz: Tz, day: NaiveDate) -> String {
    let start = day.and_hms_opt(0, 0, 0).expect("a valid time");
    // the hour may not exist on the day the clocks change
    let at = tz
        .from_local_datetime(&start)
        .earliest()
        .map_or(start.and_utc(), |t| t.with_timezone(&Utc));
    iso_utc(at)
}

fn at(ms: i64) -> DateTime<Utc> {
    DateTime::from_timestamp_millis(ms).unwrap_or_default()
}

async fn finished_on(conn: &mut SqliteConnection, tz: Tz, day: NaiveDate) -> anyhow::Result<i64> {
    Ok(sqlx::query_scalar(
        "SELECT count(*) FROM focus_log WHERE finished AND ended_at >= ? AND ended_at < ?",
    )
    .bind(midnight(tz, day))
    .bind(midnight(tz, day + Duration::days(1)))
    .fetch_one(conn)
    .await?)
}

async fn row(conn: &mut SqliteConnection) -> anyhow::Result<Option<Row>> {
    Ok(sqlx::query_as(
        "SELECT task_id, phase, length_ms, elapsed_ms, running_since, logged_ms FROM focus_timer",
    )
    .fetch_optional(conn)
    .await?)
}

async fn save(conn: &mut SqliteConnection, r: &Row) -> anyhow::Result<()> {
    sqlx::query(
        "INSERT OR REPLACE INTO focus_timer (id, task_id, phase, length_ms, elapsed_ms, running_since, logged_ms) VALUES (1,?,?,?,?,?,?)",
    )
    .bind(r.task_id)
    .bind(&r.phase)
    .bind(r.length_ms)
    .bind(r.elapsed_ms)
    .bind(r.running_since)
    .bind(r.logged_ms)
    .execute(conn)
    .await?;
    Ok(())
}

/// Every second counts: the time per task is the sum of these.
async fn log(conn: &mut SqliteConnection, r: &Row, now: i64, finished: bool) -> anyhow::Result<()> {
    let seconds = r.unlogged(now) / 1000;
    if r.phase != "focus" || (!finished && seconds == 0) {
        return Ok(());
    }
    sqlx::query("INSERT INTO focus_log (task_id, ended_at, seconds, finished) VALUES (?,?,?,?)")
        .bind(r.task_id)
        .bind(iso_utc(at(now)))
        .bind(seconds)
        .bind(finished)
        .execute(conn)
        .await?;
    Ok(())
}

async fn title(conn: &mut SqliteConnection, task: Option<i64>) -> anyhow::Result<Option<String>> {
    Ok(sqlx::query_scalar("SELECT title FROM tasks WHERE id = ?")
        .bind(task)
        .fetch_optional(conn)
        .await?)
}

/// Move past every phase that is over. A break starts by itself, a session
/// never does: a computer left alone must not collect finished work.
async fn advance(conn: &mut SqliteConnection, tz: Tz, now: i64) -> anyhow::Result<Option<Rang>> {
    let mut rang = None;
    while let Some(r) = row(conn).await? {
        let Some(since) = r.running_since else { break };
        let end = since + r.length_ms - r.elapsed_ms;
        if now < end {
            break;
        }
        let s = settings(conn).await?;
        let task = title(conn, r.task_id).await?;
        let mut next = Row {
            task_id: r.task_id,
            phase: "focus".into(),
            length_ms: s.length_ms("focus"),
            elapsed_ms: 0,
            running_since: None,
            logged_ms: 0,
        };
        if r.phase == "focus" {
            log(conn, &r, end, true).await?;
            let n = finished_on(conn, tz, at(end).with_timezone(&tz).date_naive()).await?;
            next.phase = if n % s.every == 0 { "long" } else { "short" }.into();
            next.length_ms = s.length_ms(&next.phase);
            next.running_since = Some(end);
            rang = Some(Rang::Focus {
                task,
                minutes: next.length_ms / 60_000,
            });
        } else {
            rang = Some(Rang::Break { task });
        }
        save(conn, &next).await?;
    }
    Ok(rang)
}

pub async fn settle(pool: &SqlitePool, tz: Tz, now: i64) -> anyhow::Result<Option<Rang>> {
    // most calls find nothing to do: no write lock for those
    if left(pool, now).await?.is_none_or(|ms| ms > 0) {
        return Ok(None);
    }
    let mut tx = crate::db::write(pool).await?;
    let rang = advance(&mut tx, tz, now).await?;
    tx.commit().await?;
    Ok(rang)
}

/// Milliseconds until the running phase ends.
pub async fn left(pool: &SqlitePool, now: i64) -> anyhow::Result<Option<i64>> {
    let r = row(&mut *pool.acquire().await?).await?;
    Ok(r.filter(|r| r.running_since.is_some())
        .map(|r| r.length_ms - r.elapsed(now)))
}

pub async fn act(pool: &SqlitePool, tz: Tz, now: i64, a: Action) -> anyhow::Result<()> {
    let mut tx = crate::db::write(pool).await?;
    advance(&mut tx, tz, now).await?;
    if let Action::Start { task_id: Some(t) } | Action::Assign { task_id: Some(t) } = a {
        let ok: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM tasks WHERE id = ? AND deleted_at IS NULL)",
        )
        .bind(t)
        .fetch_one(&mut *tx)
        .await?;
        if !ok {
            return Err(missing("task"));
        }
    }
    let current = row(&mut tx).await?;
    let begin = async |tx: &mut SqliteConnection, task_id| -> anyhow::Result<()> {
        let length_ms = settings(tx).await?.length_ms("focus");
        let r = Row {
            task_id,
            phase: "focus".into(),
            length_ms,
            elapsed_ms: 0,
            running_since: Some(now),
            logged_ms: 0,
        };
        save(tx, &r).await
    };
    match (a, current) {
        (Action::Start { task_id }, current) => {
            if let Some(r) = current {
                log(&mut tx, &r, now, false).await?;
            }
            begin(&mut tx, task_id).await?;
        }
        (Action::Pause, Some(r)) if r.running_since.is_some() => {
            let paused = Row {
                elapsed_ms: r.elapsed(now),
                running_since: None,
                ..r
            };
            save(&mut tx, &paused).await?;
        }
        (Action::Resume, Some(r)) if r.running_since.is_none() => {
            let on = Row {
                running_since: Some(now),
                ..r
            };
            save(&mut tx, &on).await?;
        }
        (Action::Resume, None) => begin(&mut tx, None).await?,
        (Action::Stop, Some(r)) => {
            log(&mut tx, &r, now, false).await?;
            sqlx::query("DELETE FROM focus_timer")
                .execute(&mut *tx)
                .await?;
        }
        // The countdown goes on, but what was spent on the task before stays
        // with it. Time without a task goes to the one that is chosen now.
        (Action::Assign { task_id }, Some(mut r)) if task_id != r.task_id => {
            if r.task_id.is_some() {
                log(&mut tx, &r, now, false).await?;
                r.logged_ms += r.unlogged(now);
            }
            r.task_id = task_id;
            save(&mut tx, &r).await?;
        }
        // paused twice, stopped when nothing runs: already so
        _ => {}
    }
    tx.commit().await?;
    Ok(())
}

/// One query: it is part of every page.
pub async fn timer(pool: &SqlitePool, tz: Tz, now: i64) -> anyhow::Result<Timer> {
    type Found = (
        Option<String>,
        Option<i64>,
        Option<i64>,
        Option<i64>,
        Option<i64>,
        Option<String>,
        Option<String>,
        i64,
        Option<i64>,
        i64,
    );
    let today = at(now).with_timezone(&tz).date_naive();
    let (phase, length, elapsed, since, task_id, title, set, done, logged, before): Found =
        sqlx::query_as(
            "SELECT f.phase, f.length_ms, f.elapsed_ms, f.running_since, t.id, t.title,
                (SELECT value FROM settings WHERE key = 'focus'),
                (SELECT count(*) FROM focus_log WHERE finished AND ended_at >= ?),
                f.logged_ms,
                (SELECT COALESCE(sum(seconds), 0) FROM focus_log WHERE task_id = t.id)
           FROM (SELECT 1) LEFT JOIN focus_timer f LEFT JOIN tasks t ON t.id = f.task_id",
        )
        .bind(midnight(tz, today))
        .fetch_one(pool)
        .await?;
    let settings = parse(set.as_deref());
    let r = Row {
        task_id,
        length_ms: length.unwrap_or(settings.length_ms("focus")),
        elapsed_ms: elapsed.unwrap_or(0),
        running_since: since,
        phase: phase.clone().unwrap_or_default(),
        logged_ms: logged.unwrap_or(0),
    };
    Ok(Timer {
        at: now,
        running: since.is_some(),
        length: r.length_ms,
        left: r.length_ms - r.elapsed(now),
        spent: task_id.map_or(0, |_| before * 1000 + r.unlogged(now)),
        task: task_id.zip(title).map(|(id, title)| TaskRef { id, title }),
        phase,
        done,
        settings,
    })
}

/// Seconds ever spent on a task, with the session that is going on.
pub async fn spent_on(pool: &SqlitePool, task: i64, now: i64) -> anyhow::Result<i64> {
    let mut conn = pool.acquire().await?;
    let logged: i64 =
        sqlx::query_scalar("SELECT COALESCE(sum(seconds), 0) FROM focus_log WHERE task_id = ?")
            .bind(task)
            .fetch_one(&mut *conn)
            .await?;
    let current = row(&mut conn).await?.filter(|r| r.task_id == Some(task));
    Ok(logged + current.map_or(0, |r| r.unlogged(now) / 1000))
}

#[derive(Debug, Serialize, PartialEq)]
pub struct Day {
    pub day: String,
    pub seconds: i64,
    pub finished: i64,
}

/// The last seven days, today last.
pub async fn week(pool: &SqlitePool, tz: Tz, now: i64) -> anyhow::Result<Vec<Day>> {
    let today = at(now).with_timezone(&tz).date_naive();
    let from = today - Duration::days(6);
    let rows: Vec<(String, i64, bool)> =
        sqlx::query_as("SELECT ended_at, seconds, finished FROM focus_log WHERE ended_at >= ?")
            .bind(midnight(tz, from))
            .fetch_all(pool)
            .await?;
    let mut days: Vec<Day> = (0..7)
        .map(|n| Day {
            day: (from + Duration::days(n)).to_string(),
            seconds: 0,
            finished: 0,
        })
        .collect();
    for (ended, seconds, finished) in rows {
        let Ok(t) = DateTime::parse_from_rfc3339(&ended) else {
            continue;
        };
        let n = (t.with_timezone(&tz).date_naive() - from).num_days();
        if let Some(d) = usize::try_from(n).ok().and_then(|n| days.get_mut(n)) {
            d.seconds += seconds;
            d.finished += i64::from(finished);
        }
    }
    Ok(days)
}

/// "40 s", "45 min", "3 h 20 min". The pages do the same (`duration`).
pub fn spent(seconds: i64) -> String {
    match (seconds / 3600, seconds % 3600 / 60) {
        (0, 0) if seconds > 0 => format!("{seconds} s"),
        (0, m) => format!("{m} min"),
        (h, 0) => format!("{h} h"),
        (h, m) => format!("{h} h {m} min"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIN: i64 = 60_000;
    const TZ: Tz = chrono_tz::Europe::Bucharest;

    struct T {
        pool: SqlitePool,
        /// 24 December 2026, 10:00 in Bucharest
        t0: i64,
    }

    impl T {
        async fn new() -> Self {
            let pool = crate::db::open_memory().await.unwrap();
            for t in ["Lens", "Frame"] {
                sqlx::query("INSERT INTO tasks (title, source) VALUES (?, 'app')")
                    .bind(t)
                    .execute(&pool)
                    .await
                    .unwrap();
            }
            let t0 = Utc.with_ymd_and_hms(2026, 12, 24, 8, 0, 0).unwrap();
            Self {
                pool,
                t0: t0.timestamp_millis(),
            }
        }
        async fn act(&self, min: i64, a: Action) {
            act(&self.pool, TZ, self.t0 + min * MIN, a).await.unwrap();
        }
        async fn settle(&self, min: i64) -> Option<Rang> {
            settle(&self.pool, TZ, self.t0 + min * MIN).await.unwrap()
        }
        /// (phase, running, minutes left, sessions done)
        async fn see(&self, min: i64) -> (String, bool, i64, i64) {
            let t = timer(&self.pool, TZ, self.t0 + min * MIN).await.unwrap();
            (t.phase.unwrap_or_default(), t.running, t.left / MIN, t.done)
        }
        async fn spent(&self, task: i64, min: i64) -> i64 {
            let now = self.t0 + min * MIN;
            let s = spent_on(&self.pool, task, now).await.unwrap();
            let t = timer(&self.pool, TZ, now).await.unwrap();
            if t.task.is_some_and(|t| t.id == task) {
                assert_eq!(t.spent / 1000, s, "the timer and the card agree");
            }
            s / 60
        }
        async fn logged(&self) -> Vec<(Option<i64>, i64, bool)> {
            sqlx::query_as("SELECT task_id, seconds / 60, finished FROM focus_log ORDER BY id")
                .fetch_all(&self.pool)
                .await
                .unwrap()
        }
    }

    fn start(t: i64) -> Action {
        Action::Start { task_id: Some(t) }
    }
    fn state(p: &str, running: bool, left: i64, done: i64) -> (String, bool, i64, i64) {
        (p.into(), running, left, done)
    }

    #[tokio::test]
    async fn a_session_a_break_and_then_it_waits() {
        let t = T::new().await;
        assert_eq!(t.see(0).await, state("", false, 25, 0));
        t.act(0, start(1)).await;
        assert_eq!(t.see(10).await, state("focus", true, 15, 0));
        assert_eq!(t.settle(24).await, None);
        let rang = t.settle(25).await;
        assert_eq!(
            rang,
            Some(Rang::Focus {
                task: Some("Lens".into()),
                minutes: 5
            })
        );
        assert_eq!(t.settle(25).await, None, "rings once");
        assert_eq!(t.see(26).await, state("short", true, 4, 1));
        assert_eq!(
            t.settle(31).await,
            Some(Rang::Break {
                task: Some("Lens".into())
            })
        );
        assert_eq!(t.see(90).await, state("focus", false, 25, 1));
        t.act(90, Action::Resume).await;
        assert_eq!(t.see(91).await, state("focus", true, 24, 1));
        assert_eq!(t.logged().await, [(Some(1), 25, true)]);
    }

    #[tokio::test]
    async fn pauses_do_not_count() {
        let t = T::new().await;
        t.act(0, start(1)).await;
        t.act(10, Action::Pause).await;
        t.act(12, Action::Pause).await;
        assert_eq!(t.settle(500).await, None);
        assert_eq!(t.see(500).await, state("focus", false, 15, 0));
        t.act(500, Action::Resume).await;
        t.act(505, Action::Stop).await;
        assert_eq!(t.see(505).await.0, "");
        assert_eq!(t.logged().await, [(Some(1), 15, false)]);
    }

    #[tokio::test]
    async fn starting_on_another_task_logs_the_first() {
        let t = T::new().await;
        t.act(0, start(1)).await;
        t.act(7, start(2)).await;
        t.act(7, start(1)).await; // no time at all: not logged
        t.act(7, Action::Assign { task_id: Some(2) }).await;
        assert_eq!(
            t.settle(32).await,
            Some(Rang::Focus {
                task: Some("Frame".into()),
                minutes: 5
            })
        );
        assert_eq!(t.logged().await, [(Some(1), 7, false), (Some(2), 25, true)]);
        let gone = act(&t.pool, TZ, t.t0, start(99)).await.unwrap_err();
        assert_eq!(gone.to_string(), "task not found");
    }

    #[tokio::test]
    async fn time_adds_up_per_task() {
        let t = T::new().await;
        // seconds count, however often it is stopped
        for n in 0..3 {
            let at = t.t0 + n * MIN;
            act(&t.pool, TZ, at, start(1)).await.unwrap();
            act(&t.pool, TZ, at + 20_500, Action::Stop).await.unwrap();
        }
        assert_eq!(t.spent(1, 3).await, 1);
        // on top of that, while it runs, while it is paused, and in the break
        t.act(10, start(1)).await;
        assert_eq!(t.spent(1, 15).await, 6);
        t.act(20, Action::Pause).await;
        assert_eq!(t.spent(1, 60).await, 11);
        t.act(60, Action::Resume).await;
        t.settle(75).await;
        assert_eq!(t.spent(1, 77).await, 26);
        assert_eq!(t.spent(2, 77).await, 0);
    }

    #[tokio::test]
    async fn another_task_in_the_middle_of_a_session() {
        let t = T::new().await;
        t.act(0, Action::Start { task_id: None }).await;
        t.act(5, Action::Assign { task_id: Some(1) }).await;
        assert_eq!(t.spent(1, 5).await, 5, "it had no task before");
        t.act(10, Action::Assign { task_id: Some(1) }).await; // the same: nothing changes
        t.act(15, Action::Assign { task_id: Some(2) }).await;
        assert_eq!((t.spent(1, 18).await, t.spent(2, 18).await), (15, 3));
        assert_eq!(t.see(18).await, state("focus", true, 7, 0));
        t.act(20, Action::Assign { task_id: Some(1) }).await;
        assert_eq!((t.spent(1, 22).await, t.spent(2, 22).await), (17, 5));
        t.settle(25).await;
        assert_eq!((t.spent(1, 40).await, t.spent(2, 40).await), (20, 5));
        assert_eq!(
            t.logged().await,
            [
                (Some(1), 15, false),
                (Some(2), 5, false),
                (Some(1), 5, true)
            ]
        );
    }

    #[tokio::test]
    async fn every_fourth_break_is_long_and_the_count_starts_over_each_day() {
        let t = T::new().await;
        for n in 1..=4 {
            t.act(n * 100, start(1)).await;
            t.settle(n * 100 + 25).await;
            let phase = if n == 4 { "long" } else { "short" };
            assert_eq!(t.see(n * 100 + 25).await.0, phase, "after {n}");
        }
        assert_eq!(t.see(425).await.3, 4);
        assert_eq!(t.see(24 * 60).await.3, 0);
        let w = week(&t.pool, TZ, t.t0 + 24 * 60 * MIN).await.unwrap();
        assert_eq!(
            (w.len(), w[5].finished, w[5].seconds, w[6].finished),
            (7, 4, 6000, 0)
        );
        assert_eq!(w[6].day, "2026-12-25");
    }

    #[tokio::test]
    async fn a_night_asleep_is_one_session_not_ten() {
        let t = T::new().await;
        t.act(0, start(1)).await;
        assert_eq!(
            t.settle(600).await,
            Some(Rang::Break {
                task: Some("Lens".into())
            })
        );
        assert_eq!(t.see(600).await, state("focus", false, 25, 1));
        assert_eq!(t.logged().await.len(), 1);
    }

    #[tokio::test]
    async fn own_lengths() {
        let t = T::new().await;
        let s = Settings {
            focus: 50,
            short: 10,
            ..Default::default()
        };
        set_settings(&t.pool, s).await.unwrap();
        t.act(0, start(1)).await;
        assert_eq!(t.see(0).await.2, 50);
        t.settle(50).await;
        assert_eq!(t.see(50).await, state("short", true, 10, 1));
        for bad in [
            Settings { focus: 0, ..s },
            Settings { every: 1, ..s },
            Settings { long: 999, ..s },
        ] {
            assert!(set_settings(&t.pool, bad).await.is_err());
        }
    }

    #[test]
    fn durations() {
        assert_eq!(
            [0, 59, 1500, 3600, 12_000].map(spent),
            ["0 min", "59 s", "25 min", "1 h", "3 h 20 min"]
        );
    }
}
