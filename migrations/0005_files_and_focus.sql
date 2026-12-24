-- Files on a card, and the focus (Pomodoro) timer.

-- The bytes are in <data>/files under `hash`, so cards with the same file share
-- them. A removed file stays for a day, for Undo; `service::files::sweep` then
-- deletes what no card uses.
CREATE TABLE task_files (
    id          INTEGER PRIMARY KEY,
    task_id     INTEGER NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
    hash        TEXT NOT NULL,
    name        TEXT NOT NULL,
    mime        TEXT NOT NULL,
    size        INTEGER NOT NULL,
    width       INTEGER,                     -- of the preview; NULL = it has none
    height      INTEGER,
    cover       INTEGER NOT NULL DEFAULT 0,  -- shown on the card
    added_at    TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ','now')),
    removed_at  TEXT
);
CREATE INDEX task_files_task ON task_files(task_id, id);
CREATE INDEX task_files_hash ON task_files(hash);

-- The one timer. No row = not in use. It never ticks: the time left follows
-- from when it was started, so it survives restarts and closed windows.
CREATE TABLE focus_timer (
    id            INTEGER PRIMARY KEY CHECK (id = 1),
    task_id       INTEGER REFERENCES tasks(id) ON DELETE SET NULL,
    phase         TEXT NOT NULL CHECK (phase IN ('focus','short','long')),
    length_ms     INTEGER NOT NULL,
    elapsed_ms    INTEGER NOT NULL DEFAULT 0, -- before the last pause
    running_since INTEGER                     -- unix ms; NULL = paused, or waiting to be started
);

CREATE TABLE focus_log (
    id          INTEGER PRIMARY KEY,
    task_id     INTEGER REFERENCES tasks(id) ON DELETE SET NULL,
    ended_at    TEXT NOT NULL,
    seconds     INTEGER NOT NULL,
    finished    INTEGER NOT NULL             -- 0 = stopped before the end
);
CREATE INDEX focus_log_task ON focus_log(task_id);
CREATE INDEX focus_log_ended ON focus_log(ended_at);

ALTER TABLE tasks ADD COLUMN pomodoros INTEGER;  -- how many it should take
