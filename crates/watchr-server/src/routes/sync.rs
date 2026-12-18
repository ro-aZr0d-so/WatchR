use axum::Json;
use axum::extract::{Query, State};
use serde::Deserialize;
use sqlx::SqliteConnection;
use watchr_shared::sync::{
    AddonsBlob, HistoryItem, PullResponse, PushRequest, PushResponse, WatchlistItem,
};

use crate::AppState;
use crate::auth::AuthUser;
use crate::error::{AppError, AppResult};
use crate::util::now_ms;

const DEFAULT_PULL: i64 = 500;
const MAX_PULL: i64 = 1000;
const MAX_PUSH_ITEMS: usize = 1000;
const MAX_ADDONS_BYTES: usize = 256 * 1024;

#[derive(Deserialize)]
pub struct PullQuery {
    since: Option<i64>,
    limit: Option<i64>,
}

#[derive(sqlx::FromRow)]
struct HistoryRow {
    item_key: String,
    media_id: String,
    media_type: String,
    season: Option<i64>,
    episode: Option<i64>,
    name: String,
    poster: Option<String>,
    episode_title: Option<String>,
    position_secs: f64,
    duration_secs: f64,
    watched: bool,
    dismissed: bool,
    deleted: bool,
    updated_at: i64,
    server_seq: i64,
}

impl From<HistoryRow> for HistoryItem {
    fn from(r: HistoryRow) -> Self {
        HistoryItem {
            item_key: r.item_key,
            media_id: r.media_id,
            media_type: r.media_type,
            season: r.season,
            episode: r.episode,
            name: r.name,
            poster: r.poster,
            episode_title: r.episode_title,
            position_secs: r.position_secs,
            duration_secs: r.duration_secs,
            watched: r.watched,
            dismissed: r.dismissed,
            deleted: r.deleted,
            updated_at: r.updated_at,
        }
    }
}

#[derive(sqlx::FromRow)]
struct WatchlistRow {
    item_key: String,
    media_id: String,
    media_type: String,
    name: String,
    poster: Option<String>,
    deleted: bool,
    updated_at: i64,
    server_seq: i64,
}

impl From<WatchlistRow> for WatchlistItem {
    fn from(r: WatchlistRow) -> Self {
        WatchlistItem {
            item_key: r.item_key,
            media_id: r.media_id,
            media_type: r.media_type,
            name: r.name,
            poster: r.poster,
            deleted: r.deleted,
            updated_at: r.updated_at,
        }
    }
}

#[derive(sqlx::FromRow)]
struct AddonsRow {
    data: String,
    updated_at: i64,
    server_seq: i64,
}

/// Changes after `since`, oldest first, at most `limit` rows across all tables.
pub async fn pull(
    user: AuthUser,
    State(state): State<AppState>,
    Query(q): Query<PullQuery>,
) -> AppResult<Json<PullResponse>> {
    let since = q.since.unwrap_or(0).max(0);
    let limit = q.limit.unwrap_or(DEFAULT_PULL).clamp(1, MAX_PULL);
    // One read transaction, so the three tables come from the same snapshot:
    // otherwise a push committed between two queries could put the cursor past
    // a change of the table read first, which this device would then never see.
    let mut tx = state.db.begin().await?;

    let history: Vec<HistoryRow> = sqlx::query_as(
        "SELECT item_key, media_id, media_type, season, episode, name, poster, episode_title,
                position_secs, duration_secs, watched, dismissed, deleted, updated_at, server_seq
         FROM watch_history WHERE user_id = ?1 AND server_seq > ?2
         ORDER BY server_seq LIMIT ?3",
    )
    .bind(user.id)
    .bind(since)
    .bind(limit + 1)
    .fetch_all(&mut *tx)
    .await?;
    let watchlist: Vec<WatchlistRow> = sqlx::query_as(
        "SELECT item_key, media_id, media_type, name, poster, deleted, updated_at, server_seq
         FROM watchlist WHERE user_id = ?1 AND server_seq > ?2
         ORDER BY server_seq LIMIT ?3",
    )
    .bind(user.id)
    .bind(since)
    .bind(limit + 1)
    .fetch_all(&mut *tx)
    .await?;
    let addons: Option<AddonsRow> = sqlx::query_as(
        "SELECT data, updated_at, server_seq FROM user_addons
         WHERE user_id = ?1 AND server_seq > ?2",
    )
    .bind(user.id)
    .bind(since)
    .fetch_optional(&mut *tx)
    .await?;
    tx.commit().await?;

    // Each table returned its `limit + 1` oldest changes, so the global `limit`
    // oldest are all among them: cut at the limit-th sequence number.
    let mut seqs: Vec<i64> = history
        .iter()
        .map(|r| r.server_seq)
        .chain(watchlist.iter().map(|r| r.server_seq))
        .chain(addons.iter().map(|r| r.server_seq))
        .collect();
    seqs.sort_unstable();
    let has_more = seqs.len() as i64 > limit;
    let cursor = if has_more {
        seqs[(limit - 1) as usize]
    } else {
        seqs.last().copied().unwrap_or(since)
    };

    Ok(Json(PullResponse {
        history: history
            .into_iter()
            .filter(|r| r.server_seq <= cursor)
            .map(Into::into)
            .collect(),
        watchlist: watchlist
            .into_iter()
            .filter(|r| r.server_seq <= cursor)
            .map(Into::into)
            .collect(),
        addons: addons
            .filter(|r| r.server_seq <= cursor)
            .map(|r| AddonsBlob {
                data: r.data,
                updated_at: r.updated_at,
            }),
        cursor,
        has_more,
    }))
}

/// Applies each pushed item only if it is newer than the stored one.
pub async fn push(
    user: AuthUser,
    State(state): State<AppState>,
    Json(mut req): Json<PushRequest>,
) -> AppResult<Json<PushResponse>> {
    if req.history.len() + req.watchlist.len() > MAX_PUSH_ITEMS {
        return Err(AppError::BadRequest("push: at most 1000 items per request"));
    }
    let now = now_ms();
    for item in &mut req.history {
        validate_history(item, now)?;
    }
    for item in &mut req.watchlist {
        validate_watchlist(item, now)?;
    }
    if let Some(addons) = &mut req.addons {
        if addons.data.len() > MAX_ADDONS_BYTES {
            return Err(AppError::BadRequest("addons: at most 256 KiB"));
        }
        addons.updated_at = clamp_time(addons.updated_at, now)?;
    }

    let mut res = PushResponse::default();
    let mut tx = state.db.begin_with("BEGIN IMMEDIATE").await?;
    for item in req.history {
        if upsert_history(&mut tx, user.id, &item).await? {
            res.applied += 1;
        } else {
            let current: HistoryRow = sqlx::query_as(
                "SELECT item_key, media_id, media_type, season, episode, name, poster, episode_title,
                        position_secs, duration_secs, watched, dismissed, deleted, updated_at, server_seq
                 FROM watch_history WHERE user_id = ?1 AND item_key = ?2",
            )
            .bind(user.id)
            .bind(&item.item_key)
            .fetch_one(&mut *tx)
            .await?;
            res.stale.history.push(current.into());
        }
    }
    for item in req.watchlist {
        if upsert_watchlist(&mut tx, user.id, &item).await? {
            res.applied += 1;
        } else {
            let current: WatchlistRow = sqlx::query_as(
                "SELECT item_key, media_id, media_type, name, poster, deleted, updated_at, server_seq
                 FROM watchlist WHERE user_id = ?1 AND item_key = ?2",
            )
            .bind(user.id)
            .bind(&item.item_key)
            .fetch_one(&mut *tx)
            .await?;
            res.stale.watchlist.push(current.into());
        }
    }
    if let Some(addons) = req.addons {
        let existing_updated: Option<i64> =
            sqlx::query_scalar("SELECT updated_at FROM user_addons WHERE user_id = ?1")
                .bind(user.id)
                .fetch_optional(&mut *tx)
                .await?;
        let applied = if existing_updated.is_some_and(|cur| cur >= addons.updated_at) {
            false
        } else {
            let seq = next_seq(&mut tx).await?;
            sqlx::query(
                "INSERT INTO user_addons (user_id, data, updated_at, server_seq) VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT (user_id) DO UPDATE SET
                    data = excluded.data, updated_at = excluded.updated_at, server_seq = excluded.server_seq
                 WHERE excluded.updated_at > user_addons.updated_at",
            )
            .bind(user.id)
            .bind(&addons.data)
            .bind(addons.updated_at)
            .bind(seq)
            .execute(&mut *tx)
            .await?
            .rows_affected()
                == 1
        };
        if applied {
            res.applied += 1;
        } else {
            let current: AddonsRow = sqlx::query_as(
                "SELECT data, updated_at, server_seq FROM user_addons WHERE user_id = ?1",
            )
            .bind(user.id)
            .fetch_one(&mut *tx)
            .await?;
            res.stale.addons = Some(AddonsBlob {
                data: current.data,
                updated_at: current.updated_at,
            });
        }
    }
    tx.commit().await?;
    Ok(Json(res))
}

async fn next_seq(conn: &mut SqliteConnection) -> AppResult<i64> {
    Ok(
        sqlx::query_scalar("UPDATE sync_seq SET value = value + 1 WHERE id = 1 RETURNING value")
            .fetch_one(conn)
            .await?,
    )
}

/// Last-write-wins: the row changes only if `updated_at` is strictly newer.
async fn upsert_history(
    conn: &mut SqliteConnection,
    user_id: i64,
    item: &HistoryItem,
) -> AppResult<bool> {
    let existing_updated: Option<i64> = sqlx::query_scalar(
        "SELECT updated_at FROM watch_history WHERE user_id = ?1 AND item_key = ?2",
    )
    .bind(user_id)
    .bind(&item.item_key)
    .fetch_optional(&mut *conn)
    .await?;
    if existing_updated.is_some_and(|cur| cur >= item.updated_at) {
        return Ok(false);
    }
    let seq = next_seq(conn).await?;
    let done = sqlx::query(
        "INSERT INTO watch_history (user_id, item_key, media_id, media_type, season, episode, name,
            poster, episode_title, position_secs, duration_secs, watched, dismissed, deleted,
            updated_at, server_seq)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)
         ON CONFLICT (user_id, item_key) DO UPDATE SET
            media_id = excluded.media_id, media_type = excluded.media_type,
            season = excluded.season, episode = excluded.episode, name = excluded.name,
            poster = excluded.poster, episode_title = excluded.episode_title,
            position_secs = excluded.position_secs, duration_secs = excluded.duration_secs,
            watched = excluded.watched, dismissed = excluded.dismissed, deleted = excluded.deleted,
            updated_at = excluded.updated_at, server_seq = excluded.server_seq
         WHERE excluded.updated_at > watch_history.updated_at",
    )
    .bind(user_id)
    .bind(&item.item_key)
    .bind(&item.media_id)
    .bind(&item.media_type)
    .bind(item.season)
    .bind(item.episode)
    .bind(&item.name)
    .bind(&item.poster)
    .bind(&item.episode_title)
    .bind(item.position_secs)
    .bind(item.duration_secs)
    .bind(item.watched)
    .bind(item.dismissed)
    .bind(item.deleted)
    .bind(item.updated_at)
    .bind(seq)
    .execute(conn)
    .await?;
    Ok(done.rows_affected() == 1)
}

async fn upsert_watchlist(
    conn: &mut SqliteConnection,
    user_id: i64,
    item: &WatchlistItem,
) -> AppResult<bool> {
    let existing_updated: Option<i64> =
        sqlx::query_scalar("SELECT updated_at FROM watchlist WHERE user_id = ?1 AND item_key = ?2")
            .bind(user_id)
            .bind(&item.item_key)
            .fetch_optional(&mut *conn)
            .await?;
    if existing_updated.is_some_and(|cur| cur >= item.updated_at) {
        return Ok(false);
    }
    let seq = next_seq(conn).await?;
    let done = sqlx::query(
        "INSERT INTO watchlist (user_id, item_key, media_id, media_type, name, poster, deleted,
            updated_at, server_seq)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
         ON CONFLICT (user_id, item_key) DO UPDATE SET
            media_id = excluded.media_id, media_type = excluded.media_type, name = excluded.name,
            poster = excluded.poster, deleted = excluded.deleted,
            updated_at = excluded.updated_at, server_seq = excluded.server_seq
         WHERE excluded.updated_at > watchlist.updated_at",
    )
    .bind(user_id)
    .bind(&item.item_key)
    .bind(&item.media_id)
    .bind(&item.media_type)
    .bind(&item.name)
    .bind(&item.poster)
    .bind(item.deleted)
    .bind(item.updated_at)
    .bind(seq)
    .execute(conn)
    .await?;
    Ok(done.rows_affected() == 1)
}

/// A timestamp from the future would win every later conflict: cap it at now.
fn clamp_time(updated_at: i64, now: i64) -> AppResult<i64> {
    if updated_at <= 0 {
        return Err(AppError::BadRequest(
            "updated_at: positive Unix milliseconds",
        ));
    }
    Ok(updated_at.min(now))
}

fn text_ok(value: &str, max: usize) -> bool {
    value.chars().count() <= max && !value.chars().any(char::is_control)
}

fn id_ok(value: &str, max: usize) -> bool {
    !value.trim().is_empty() && text_ok(value, max)
}

fn poster_ok(poster: &Option<String>) -> bool {
    poster
        .as_deref()
        .is_none_or(|p| (p.starts_with("https://") || p.starts_with("http://")) && text_ok(p, 2048))
}

fn validate_common(key: &str, media_id: &str, media_type: &str, name: &str) -> AppResult<()> {
    if id_ok(key, 256) && id_ok(media_id, 128) && id_ok(media_type, 32) && text_ok(name, 512) {
        Ok(())
    } else {
        Err(AppError::BadRequest(
            "item: item_key (256), media_id (128), media_type (32) required, name at most 512",
        ))
    }
}

fn validate_history(item: &mut HistoryItem, now: i64) -> AppResult<()> {
    validate_common(&item.item_key, &item.media_id, &item.media_type, &item.name)?;
    let number_ok = |n: Option<i64>| n.is_none_or(|n| (0..=100_000).contains(&n));
    let secs_ok = |s: f64| s.is_finite() && (0.0..=1e7).contains(&s);
    let valid = number_ok(item.season)
        && number_ok(item.episode)
        && secs_ok(item.position_secs)
        && secs_ok(item.duration_secs)
        && poster_ok(&item.poster)
        && item
            .episode_title
            .as_deref()
            .is_none_or(|t| text_ok(t, 512));
    if !valid {
        return Err(AppError::BadRequest(
            "history item: invalid season, episode, position, duration, poster or episode_title",
        ));
    }
    item.updated_at = clamp_time(item.updated_at, now)?;
    Ok(())
}

fn validate_watchlist(item: &mut WatchlistItem, now: i64) -> AppResult<()> {
    validate_common(&item.item_key, &item.media_id, &item.media_type, &item.name)?;
    if !poster_ok(&item.poster) {
        return Err(AppError::BadRequest("watchlist item: invalid poster URL"));
    }
    item.updated_at = clamp_time(item.updated_at, now)?;
    Ok(())
}
