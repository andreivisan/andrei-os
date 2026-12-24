-- Expenses, imported from spreadsheets or typed in. Amounts are in hundredths
-- (cents, bani); positive = money spent, negative = money received.

CREATE TABLE expense_categories (
    id      INTEGER PRIMARY KEY,
    name    TEXT NOT NULL,
    kind    TEXT NOT NULL DEFAULT 'expense' CHECK (kind IN ('expense','income','ignore')),
    budget  INTEGER,                -- per month, NULL = none
    slot    INTEGER                 -- chart colour 1..7; NULL = drawn as "Other"
);

-- Every spelling that leads to a category. Renaming or merging one in the app
-- keeps the old name here, so the next import of the same file still finds it.
CREATE TABLE expense_category_names (
    key         TEXT PRIMARY KEY,   -- match_key(name)
    category_id INTEGER NOT NULL REFERENCES expense_categories(id) ON DELETE CASCADE
);

CREATE TABLE expense_imports (
    id          INTEGER PRIMARY KEY,
    file_name   TEXT NOT NULL,
    imported_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ','now'))
);

CREATE TABLE expenses (
    id          INTEGER PRIMARY KEY,
    import_id   INTEGER REFERENCES expense_imports(id) ON DELETE CASCADE,  -- NULL = typed in
    key         TEXT NOT NULL UNIQUE,       -- recognises the same payment in another file
    day         TEXT NOT NULL,              -- YYYY-MM-DD
    amount      INTEGER NOT NULL,
    currency    TEXT NOT NULL,
    description TEXT NOT NULL DEFAULT '',
    merchant    TEXT NOT NULL DEFAULT '',   -- description without the noise, to group by
    category_id INTEGER NOT NULL REFERENCES expense_categories(id),
    by_hand     INTEGER NOT NULL DEFAULT 0  -- category chosen in the app: imports keep it
);
CREATE INDEX expenses_day ON expenses(currency, day);
CREATE INDEX expenses_category ON expenses(category_id, day);
CREATE INDEX expenses_merchant ON expenses(merchant, day);
CREATE INDEX expenses_import ON expenses(import_id);
