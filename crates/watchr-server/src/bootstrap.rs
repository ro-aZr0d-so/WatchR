use sqlx::SqlitePool;

use crate::error::AppResult;
use crate::util::{invite_code, now_ms};

const BOOTSTRAP_TTL_MS: i64 = 7 * 24 * 3600 * 1000;

/// While the server has no user, keeps exactly one single-use admin invite
/// (`configured`, or a fresh random code) and returns it. Once someone has
/// registered, leftover bootstrap invites are removed and `None` is returned.
pub async fn ensure_bootstrap_invite(
    db: &SqlitePool,
    configured: Option<&str>,
) -> AppResult<Option<String>> {
    let mut tx = db.begin().await?;
    sqlx::query(
        "DELETE FROM invite_codes WHERE created_by IS NULL AND used_at IS NULL AND role = 'admin'",
    )
    .execute(&mut *tx)
    .await?;
    let users: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM users")
        .fetch_one(&mut *tx)
        .await?;
    if users > 0 {
        tx.commit().await?;
        return Ok(None);
    }
    let code = match configured {
        Some(code) => normalize_invite(code),
        None => invite_code()?,
    };
    let now = now_ms();
    sqlx::query(
        "INSERT INTO invite_codes (code, role, created_by, created_at, expires_at)
         VALUES (?1, 'admin', NULL, ?2, ?3)
         ON CONFLICT (code) DO UPDATE SET used_at = NULL, used_by = NULL, expires_at = excluded.expires_at",
    )
    .bind(&code)
    .bind(now)
    .bind(now + BOOTSTRAP_TTL_MS)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(Some(code))
}

pub fn normalize_invite(code: &str) -> String {
    code.trim().to_ascii_uppercase()
}
