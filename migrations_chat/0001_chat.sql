CREATE TABLE conversations (
    id         INTEGER PRIMARY KEY,
    title      TEXT NOT NULL,
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ','now')),
    updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ','now'))
);
CREATE INDEX conversations_recent ON conversations(updated_at DESC);

CREATE TABLE messages (
    id              INTEGER PRIMARY KEY,
    conversation_id INTEGER NOT NULL REFERENCES conversations(id) ON DELETE CASCADE,
    role            TEXT NOT NULL CHECK (role IN ('user','assistant','tool')),
    content         TEXT NOT NULL DEFAULT '',
    context         TEXT,          -- user: the page that was open; sent to the model, not shown
    tool_calls      TEXT,          -- assistant: JSON array of the calls it made
    tool_call_id    TEXT,          -- tool: the call this answers
    tool_name       TEXT,
    label           TEXT,          -- tool: what happened, in words
    href            TEXT,          -- tool: the thing it touched
    undo            TEXT,          -- tool: JSON of service-level steps that revert it
    undone          INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX messages_conversation ON messages(conversation_id, id);
