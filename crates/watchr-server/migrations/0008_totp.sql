-- Optional two-factor login. The secret is sealed with the data key; it exists
-- before `totp_enabled` while the user confirms their authenticator app.
-- `totp_last_step` refuses a code that was already used.
ALTER TABLE users ADD COLUMN totp_secret TEXT;
ALTER TABLE users ADD COLUMN totp_enabled INTEGER NOT NULL DEFAULT 0;
ALTER TABLE users ADD COLUMN totp_last_step INTEGER NOT NULL DEFAULT 0;
