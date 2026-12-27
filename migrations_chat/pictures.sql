-- Not a numbered migration: an AndreiOS from before this table refuses to start
-- on migrations it does not know. It never notices a table.
CREATE TABLE IF NOT EXISTS pictures (
    id         INTEGER PRIMARY KEY AUTOINCREMENT, -- browsers cache by it, so never used twice
    message_id INTEGER REFERENCES messages(id) ON DELETE CASCADE, -- NULL until it is sent
    width      INTEGER NOT NULL,
    height     INTEGER NOT NULL,
    jpeg       BLOB NOT NULL,
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ','now'))
);
CREATE INDEX IF NOT EXISTS pictures_message ON pictures(message_id);
