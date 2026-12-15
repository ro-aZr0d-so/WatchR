-- Monotonic change counter: every accepted write takes the next value, and
-- pulls return rows with server_seq greater than the client's cursor.
CREATE TABLE sync_seq (
    id    INTEGER PRIMARY KEY CHECK (id = 1),
    value INTEGER NOT NULL
);
INSERT INTO sync_seq (id, value) VALUES (1, 0);

CREATE TABLE watch_history (
    user_id       INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    item_key      TEXT    NOT NULL,
    media_id      TEXT    NOT NULL,
    media_type    TEXT    NOT NULL,
    season        INTEGER,
    episode       INTEGER,
    name          TEXT    NOT NULL DEFAULT '',
    poster        TEXT,
    episode_title TEXT,
    position_secs REAL    NOT NULL DEFAULT 0,
    duration_secs REAL    NOT NULL DEFAULT 0,
    watched       INTEGER NOT NULL DEFAULT 0,
    dismissed     INTEGER NOT NULL DEFAULT 0,
    deleted       INTEGER NOT NULL DEFAULT 0,
    updated_at    INTEGER NOT NULL,
    server_seq    INTEGER NOT NULL,
    PRIMARY KEY (user_id, item_key)
) WITHOUT ROWID;
CREATE INDEX watch_history_seq ON watch_history (user_id, server_seq);

CREATE TABLE watchlist (
    user_id    INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    item_key   TEXT    NOT NULL,
    media_id   TEXT    NOT NULL,
    media_type TEXT    NOT NULL,
    name       TEXT    NOT NULL DEFAULT '',
    poster     TEXT,
    deleted    INTEGER NOT NULL DEFAULT 0,
    updated_at INTEGER NOT NULL,
    server_seq INTEGER NOT NULL,
    PRIMARY KEY (user_id, item_key)
) WITHOUT ROWID;
CREATE INDEX watchlist_seq ON watchlist (user_id, server_seq);

-- Client-side encrypted addon list; the server cannot read it.
CREATE TABLE user_addons (
    user_id    INTEGER PRIMARY KEY REFERENCES users (id) ON DELETE CASCADE,
    data       TEXT    NOT NULL,
    updated_at INTEGER NOT NULL,
    server_seq INTEGER NOT NULL
);
