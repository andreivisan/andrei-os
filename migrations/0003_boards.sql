-- Boards, sprints and card details.
--
-- A board belongs to a top-level project; its sub-projects share the columns,
-- labels and sprints. Every column stands for one of the three task statuses,
-- so a task keeps one meaning everywhere (dashboard, Reminders, assistant)
-- whatever the columns are called. A task whose column does not fit its status
-- (say Reminders completed it) is shown in the first column that does.

CREATE TABLE board_columns (
    id          INTEGER PRIMARY KEY,
    project_id  INTEGER NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    name        TEXT NOT NULL,
    status      TEXT NOT NULL CHECK (status IN ('todo','doing','done')),
    position    REAL NOT NULL,
    wip_limit   INTEGER                      -- NULL = no limit
);
CREATE INDEX board_columns_project ON board_columns(project_id, position);

CREATE TABLE sprints (
    id          INTEGER PRIMARY KEY,
    project_id  INTEGER NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    name        TEXT NOT NULL,
    goal        TEXT NOT NULL DEFAULT '',
    starts_on   TEXT NOT NULL,               -- YYYY-MM-DD
    ends_on     TEXT NOT NULL,
    closed_at   TEXT
);
CREATE INDEX sprints_project ON sprints(project_id, starts_on);

CREATE TABLE labels (
    id          INTEGER PRIMARY KEY,
    project_id  INTEGER NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    name        TEXT NOT NULL,
    color       INTEGER NOT NULL             -- 1..7, a slot of the palette
);
CREATE INDEX labels_project ON labels(project_id);

CREATE TABLE task_labels (
    task_id     INTEGER NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
    label_id    INTEGER NOT NULL REFERENCES labels(id) ON DELETE CASCADE,
    PRIMARY KEY (task_id, label_id)
) WITHOUT ROWID;
CREATE INDEX task_labels_label ON task_labels(label_id);

CREATE TABLE checklist_items (
    id          INTEGER PRIMARY KEY,
    task_id     INTEGER NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
    text        TEXT NOT NULL,
    done        INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX checklist_items_task ON checklist_items(task_id, id);

-- Comments and what happened to a card, oldest first.
CREATE TABLE task_log (
    id          INTEGER PRIMARY KEY,
    task_id     INTEGER NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
    at          TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ','now')),
    kind        TEXT NOT NULL CHECK (kind IN ('comment','moved')),
    body        TEXT NOT NULL
);
CREATE INDEX task_log_task ON task_log(task_id, id);

ALTER TABLE tasks ADD COLUMN column_id INTEGER REFERENCES board_columns(id) ON DELETE SET NULL;
ALTER TABLE tasks ADD COLUMN sprint_id INTEGER REFERENCES sprints(id) ON DELETE SET NULL;
ALTER TABLE tasks ADD COLUMN points REAL;
ALTER TABLE tasks ADD COLUMN blocked TEXT;      -- what it waits for; NULL = not blocked
ALTER TABLE tasks ADD COLUMN started_at TEXT;   -- first time it was in progress
ALTER TABLE tasks ADD COLUMN archived_at TEXT;  -- off every list, still in its sprint's numbers
CREATE INDEX tasks_sprint ON tasks(sprint_id);
