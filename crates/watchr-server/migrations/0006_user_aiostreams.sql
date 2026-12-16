-- Personal AIOStreams configuration created for each account. The password
-- unlocks its configure page (to add a debrid service); only its owner reads it.
CREATE TABLE user_aiostreams (
    user_id      INTEGER PRIMARY KEY REFERENCES users (id) ON DELETE CASCADE,
    uuid         TEXT    NOT NULL,
    password     TEXT    NOT NULL,
    manifest_url TEXT    NOT NULL,
    created_at   INTEGER NOT NULL
);
