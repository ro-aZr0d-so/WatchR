-- 1 while a token revoked by a normal rotation may still be retried once
-- (lost response). Tokens revoked any other way never get a grace retry.
ALTER TABLE refresh_tokens ADD COLUMN rotated INTEGER NOT NULL DEFAULT 0;
