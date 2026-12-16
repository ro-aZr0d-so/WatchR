-- Addon list the admin publishes to every user (single row). Stored readable:
-- the clients of all users must install it.
CREATE TABLE shared_addons (
    id         INTEGER PRIMARY KEY CHECK (id = 1),
    data       TEXT    NOT NULL,
    updated_at INTEGER NOT NULL,
    updated_by INTEGER REFERENCES users (id) ON DELETE SET NULL
);
