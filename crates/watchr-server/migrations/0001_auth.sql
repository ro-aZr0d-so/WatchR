-- Timestamps are Unix milliseconds.
CREATE TABLE users (
    id            INTEGER PRIMARY KEY,
    username      TEXT    NOT NULL UNIQUE COLLATE NOCASE,
    friend_code   TEXT    NOT NULL UNIQUE COLLATE NOCASE,
    password_hash TEXT    NOT NULL,
    role          TEXT    NOT NULL CHECK (role IN ('admin', 'user')),
    avatar_url    TEXT,
    prefs         TEXT    NOT NULL DEFAULT '{}',
    invisible     INTEGER NOT NULL DEFAULT 0,
    created_at    INTEGER NOT NULL
);

-- created_by IS NULL marks the bootstrap admin invite.
CREATE TABLE invite_codes (
    code       TEXT    PRIMARY KEY,
    role       TEXT    NOT NULL DEFAULT 'user' CHECK (role IN ('admin', 'user')),
    created_by INTEGER REFERENCES users (id) ON DELETE SET NULL,
    used_by    INTEGER REFERENCES users (id) ON DELETE SET NULL,
    created_at INTEGER NOT NULL,
    expires_at INTEGER NOT NULL,
    used_at    INTEGER
);

-- Only SHA-256 hashes of refresh tokens are stored. Rows of one login share a
-- family_id so that replaying a rotated token revokes the whole session.
CREATE TABLE refresh_tokens (
    id         INTEGER PRIMARY KEY,
    user_id    INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    token_hash BLOB    NOT NULL UNIQUE,
    family_id  TEXT    NOT NULL,
    created_at INTEGER NOT NULL,
    expires_at INTEGER NOT NULL,
    revoked_at INTEGER
);

CREATE INDEX refresh_tokens_family ON refresh_tokens (family_id);
CREATE INDEX refresh_tokens_expiry ON refresh_tokens (expires_at);
