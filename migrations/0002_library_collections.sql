-- Library collections (Netflix-style rows such as "Christmas Movies") and
-- one item per title across notes, list lines and the app.

-- Items added from the app's "Add title" survive their title disappearing
-- from notes (notes-only items without user data are deleted then).
ALTER TABLE library_items ADD COLUMN added_in_app INTEGER NOT NULL DEFAULT 0;
UPDATE library_items SET added_in_app = 1 WHERE source_key IS NULL;

-- Rebuilt from Notes on every sync.
CREATE TABLE library_collections (
    item_id  INTEGER NOT NULL REFERENCES library_items(id) ON DELETE CASCADE,
    coll_key TEXT NOT NULL,          -- match_key(name)
    name     TEXT NOT NULL,          -- "Christmas Movies"
    note_id  INTEGER REFERENCES notes(id) ON DELETE SET NULL,  -- the list note, if any
    position INTEGER NOT NULL,       -- order inside the row (list order)
    PRIMARY KEY (item_id, coll_key)
);
CREATE INDEX library_collections_key ON library_collections (coll_key, position);
