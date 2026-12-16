ALTER TABLE users ADD COLUMN bio TEXT NOT NULL DEFAULT '';
-- JSON array of strings.
ALTER TABLE users ADD COLUMN favorite_genres TEXT NOT NULL DEFAULT '[]';
-- '#RRGGBB' behind the avatar initial; NULL lets the client pick one.
ALTER TABLE users ADD COLUMN avatar_color TEXT;

-- Friend codes become `WR-XXXXX`; the old `Pseudo#1234` still finds the user.
ALTER TABLE users ADD COLUMN legacy_friend_code TEXT COLLATE NOCASE;
UPDATE users SET
    legacy_friend_code = friend_code,
    friend_code = 'WR-'
        || substr('ABCDEFGHJKLMNPQRSTUVWXYZ23456789', abs(random()) % 32 + 1, 1)
        || substr('ABCDEFGHJKLMNPQRSTUVWXYZ23456789', abs(random()) % 32 + 1, 1)
        || substr('ABCDEFGHJKLMNPQRSTUVWXYZ23456789', abs(random()) % 32 + 1, 1)
        || substr('ABCDEFGHJKLMNPQRSTUVWXYZ23456789', abs(random()) % 32 + 1, 1)
        || substr('ABCDEFGHJKLMNPQRSTUVWXYZ23456789', abs(random()) % 32 + 1, 1);
CREATE UNIQUE INDEX users_legacy_friend_code ON users (legacy_friend_code);

-- A title shared with a friend; party_code marks a Watch Party invitation.
CREATE TABLE recommendations (
    id           INTEGER PRIMARY KEY,
    sender_id    INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    recipient_id INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    media_id     TEXT    NOT NULL,
    media_type   TEXT    NOT NULL,
    title        TEXT    NOT NULL,
    poster       TEXT,
    message      TEXT    NOT NULL DEFAULT '',
    party_code   TEXT,
    created_at   INTEGER NOT NULL
);
CREATE INDEX recommendations_recipient ON recommendations (recipient_id, id);
