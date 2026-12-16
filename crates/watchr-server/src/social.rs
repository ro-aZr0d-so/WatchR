//! Recommendations between friends, including stored Watch Party invitations.

use sqlx::SqlitePool;
use watchr_shared::friends::Recommendation;

use crate::util::now_ms;

/// Most recommendations kept per recipient; older ones are dropped.
const KEEP_PER_RECIPIENT: i64 = 100;

pub struct NewRecommendation {
    pub media_id: String,
    pub media_type: String,
    pub title: String,
    pub poster: Option<String>,
    pub message: String,
    pub party_code: Option<String>,
}

// A macro so queries stay `&'static str` literals via `concat!`.
macro_rules! select {
    () => {
        "SELECT r.id, r.sender_id, u.username, u.avatar_color, r.media_id, r.media_type,
        r.title, r.poster, r.message, r.party_code, r.created_at
     FROM recommendations r JOIN users u ON u.id = r.sender_id"
    };
}

type Row = (
    i64,
    i64,
    String,
    Option<String>,
    String,
    String,
    String,
    Option<String>,
    String,
    Option<String>,
    i64,
);

fn from_row(r: Row) -> Recommendation {
    Recommendation {
        id: r.0,
        from_user_id: r.1,
        from_username: r.2,
        from_avatar_color: r.3,
        media_id: r.4,
        media_type: r.5,
        title: r.6,
        poster: r.7,
        message: r.8,
        party_code: r.9,
        created_at: r.10,
    }
}

/// Stores it for `recipient` (a repeated party invitation replaces the previous one).
pub async fn insert(
    db: &SqlitePool,
    sender: i64,
    recipient: i64,
    rec: NewRecommendation,
) -> Result<Recommendation, sqlx::Error> {
    let mut tx = db.begin().await?;
    if let Some(code) = &rec.party_code {
        sqlx::query(
            "DELETE FROM recommendations WHERE sender_id = ?1 AND recipient_id = ?2 AND party_code = ?3",
        )
        .bind(sender)
        .bind(recipient)
        .bind(code)
        .execute(&mut *tx)
        .await?;
    }
    let id: i64 = sqlx::query_scalar(
        "INSERT INTO recommendations
            (sender_id, recipient_id, media_id, media_type, title, poster, message, party_code, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9) RETURNING id",
    )
    .bind(sender)
    .bind(recipient)
    .bind(&rec.media_id)
    .bind(&rec.media_type)
    .bind(&rec.title)
    .bind(&rec.poster)
    .bind(&rec.message)
    .bind(&rec.party_code)
    .bind(now_ms())
    .fetch_one(&mut *tx)
    .await?;
    sqlx::query(
        "DELETE FROM recommendations WHERE recipient_id = ?1 AND id NOT IN
            (SELECT id FROM recommendations WHERE recipient_id = ?1 ORDER BY id DESC LIMIT ?2)",
    )
    .bind(recipient)
    .bind(KEEP_PER_RECIPIENT)
    .execute(&mut *tx)
    .await?;
    let row: Row = sqlx::query_as(concat!(select!(), " WHERE r.id = ?1"))
        .bind(id)
        .fetch_one(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(from_row(row))
}

/// Received recommendations, newest first. Senders who are no longer friends are hidden.
pub async fn received(db: &SqlitePool, user_id: i64) -> Result<Vec<Recommendation>, sqlx::Error> {
    let rows: Vec<Row> = sqlx::query_as(concat!(
        select!(),
        " WHERE r.recipient_id = ?1 AND EXISTS (
            SELECT 1 FROM friendships f WHERE f.status = 'accepted'
              AND ((f.requester_id = ?1 AND f.addressee_id = r.sender_id)
                OR (f.addressee_id = ?1 AND f.requester_id = r.sender_id)))
         ORDER BY r.id DESC LIMIT ?2"
    ))
    .bind(user_id)
    .bind(KEEP_PER_RECIPIENT)
    .fetch_all(db)
    .await?;
    Ok(rows.into_iter().map(from_row).collect())
}

/// Deletes one the user received; false when there is none.
pub async fn delete(db: &SqlitePool, user_id: i64, id: i64) -> Result<bool, sqlx::Error> {
    let done = sqlx::query("DELETE FROM recommendations WHERE id = ?1 AND recipient_id = ?2")
        .bind(id)
        .bind(user_id)
        .execute(db)
        .await?;
    Ok(done.rows_affected() > 0)
}
