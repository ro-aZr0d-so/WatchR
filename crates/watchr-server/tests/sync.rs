//! Multi-device sync: cursors, last-write-wins, tombstones, isolation.

mod common;

use axum::Router;
use axum::http::{Method, StatusCode};
use common::*;
use serde_json::{Value, json};

fn episode(updated_at: i64, position: f64) -> Value {
    json!({
        "item_key": "series:tt0903747:1:2",
        "media_id": "tt0903747",
        "media_type": "series",
        "season": 1,
        "episode": 2,
        "name": "Breaking Bad",
        "poster": "https://images.example/bb.jpg",
        "position_secs": position,
        "duration_secs": 2820.0,
        "updated_at": updated_at
    })
}

fn movie(key_id: &str, updated_at: i64) -> Value {
    json!({
        "item_key": format!("movie:{key_id}"),
        "media_id": key_id,
        "media_type": "movie",
        "name": key_id,
        "updated_at": updated_at
    })
}

async fn push(app: &Router, token: &str, body: Value) -> (StatusCode, Value) {
    call(app, Method::POST, "/api/sync/push", Some(token), Some(body)).await
}

async fn pull(app: &Router, token: &str, query: &str) -> Value {
    let (status, body) = call(
        app,
        Method::GET,
        &format!("/api/sync/pull?{query}"),
        Some(token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body
}

#[tokio::test]
async fn second_device_pulls_changes_then_only_new_ones() {
    let (app, pool) = setup().await;
    let token = admin(&app, &pool).await;

    let (status, res) = push(
        &app,
        &token,
        json!({
            "history": [episode(1_000, 120.0)],
            "watchlist": [movie("tt1375666", 1_000)],
            "addons": {"data": "ciphertext-v1", "updated_at": 1_000}
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{res}");
    assert_eq!(res["applied"], 3);

    let first = pull(&app, &token, "since=0").await;
    assert_eq!(first["history"][0]["position_secs"], 120.0);
    assert_eq!(first["history"][0]["season"], 1);
    assert_eq!(first["watchlist"][0]["item_key"], "movie:tt1375666");
    assert_eq!(first["addons"]["data"], "ciphertext-v1");
    assert_eq!(first["has_more"], false);
    let cursor = first["cursor"].as_i64().unwrap();
    assert!(cursor > 0);

    let nothing = pull(&app, &token, &format!("since={cursor}")).await;
    assert!(nothing["history"].as_array().unwrap().is_empty());
    assert!(nothing["addons"].is_null());
    assert_eq!(nothing["cursor"], cursor);

    push(&app, &token, json!({"history": [episode(2_000, 900.0)]})).await;
    let delta = pull(&app, &token, &format!("since={cursor}")).await;
    assert_eq!(delta["history"].as_array().unwrap().len(), 1);
    assert_eq!(delta["history"][0]["position_secs"], 900.0);
    assert!(delta["watchlist"].as_array().unwrap().is_empty());
}

#[tokio::test]
async fn older_writes_lose_and_come_back_as_stale() {
    let (app, pool) = setup().await;
    let token = admin(&app, &pool).await;
    push(&app, &token, json!({"history": [episode(5_000, 600.0)]})).await;

    let (_, res) = push(&app, &token, json!({"history": [episode(4_000, 60.0)]})).await;
    assert_eq!(res["applied"], 0);
    assert_eq!(res["stale"]["history"][0]["position_secs"], 600.0);

    // Same timestamp: the server copy is kept.
    let (_, res) = push(&app, &token, json!({"history": [episode(5_000, 61.0)]})).await;
    assert_eq!(res["applied"], 0);

    let (_, res) = push(
        &app,
        &token,
        json!({"addons": {"data": "v2", "updated_at": 9_000}}),
    )
    .await;
    assert_eq!(res["applied"], 1);
    let (_, res) = push(
        &app,
        &token,
        json!({"addons": {"data": "v1", "updated_at": 8_000}}),
    )
    .await;
    assert_eq!(res["stale"]["addons"]["data"], "v2");

    let seq_before: i64 = sqlx::query_scalar("SELECT value FROM sync_seq WHERE id = 1")
        .fetch_one(&pool)
        .await
        .unwrap();
    let (_, res) = push(
        &app,
        &token,
        json!({
            "history": [episode(4_000, 60.0)],
            "addons": {"data": "v1", "updated_at": 8_000}
        }),
    )
    .await;
    assert_eq!(res["applied"], 0);
    let seq_after: i64 = sqlx::query_scalar("SELECT value FROM sync_seq WHERE id = 1")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(
        seq_after, seq_before,
        "stale pushes must not advance sync_seq"
    );

    let state = pull(&app, &token, "since=0").await;
    assert_eq!(state["history"][0]["position_secs"], 600.0);
}

#[tokio::test]
async fn deletions_propagate_as_tombstones() {
    let (app, pool) = setup().await;
    let token = admin(&app, &pool).await;
    push(
        &app,
        &token,
        json!({"watchlist": [movie("tt0133093", 1_000)]}),
    )
    .await;
    let cursor = pull(&app, &token, "since=0").await["cursor"]
        .as_i64()
        .unwrap();

    let mut removed = movie("tt0133093", 2_000);
    removed["deleted"] = json!(true);
    push(&app, &token, json!({"watchlist": [removed]})).await;

    let delta = pull(&app, &token, &format!("since={cursor}")).await;
    assert_eq!(delta["watchlist"][0]["deleted"], true);
}

#[tokio::test]
async fn pagination_never_skips_a_change() {
    let (app, pool) = setup().await;
    let token = admin(&app, &pool).await;
    let history: Vec<Value> = (1..=3)
        .map(|i| movie(&format!("tt{i}"), 1_000 + i))
        .collect();
    let watchlist: Vec<Value> = (4..=5)
        .map(|i| movie(&format!("tt{i}"), 1_000 + i))
        .collect();
    push(
        &app,
        &token,
        json!({"history": history, "watchlist": watchlist}),
    )
    .await;

    let mut since = 0;
    let mut seen = Vec::new();
    loop {
        let page = pull(&app, &token, &format!("since={since}&limit=2")).await;
        let count =
            page["history"].as_array().unwrap().len() + page["watchlist"].as_array().unwrap().len();
        assert!(count <= 2);
        for key in page["history"]
            .as_array()
            .unwrap()
            .iter()
            .chain(page["watchlist"].as_array().unwrap())
        {
            seen.push(key["item_key"].as_str().unwrap().to_string());
        }
        since = page["cursor"].as_i64().unwrap();
        if page["has_more"] == false {
            break;
        }
    }
    seen.sort();
    assert_eq!(
        seen,
        [
            "movie:tt1",
            "movie:tt2",
            "movie:tt3",
            "movie:tt4",
            "movie:tt5"
        ]
    );
}

#[tokio::test]
async fn users_are_isolated_and_input_is_validated() {
    let (app, pool) = setup().await;
    let admin_token = admin(&app, &pool).await;
    let (other, _) = invited_user(&app, &admin_token, "Neo").await;
    push(
        &app,
        &admin_token,
        json!({"history": [episode(1_000, 10.0)]}),
    )
    .await;

    let theirs = pull(&app, &other, "since=0").await;
    assert!(theirs["history"].as_array().unwrap().is_empty());

    let (status, _) = call(&app, Method::GET, "/api/sync/pull", None, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let mut bad = episode(1_000, f64::MAX);
    bad["position_secs"] = json!(-1.0);
    assert_eq!(
        push(&app, &other, json!({"history": [bad]})).await.0,
        StatusCode::BAD_REQUEST
    );
    let mut bad = movie("tt1", 1_000);
    bad["poster"] = json!("javascript:alert(1)");
    assert_eq!(
        push(&app, &other, json!({"watchlist": [bad]})).await.0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        push(&app, &other, json!({"history": [movie("", 1_000)]}))
            .await
            .0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        push(&app, &other, json!({"history": [movie("tt1", 0)]}))
            .await
            .0,
        StatusCode::BAD_REQUEST
    );
}

#[tokio::test]
async fn future_timestamps_are_capped_to_server_time() {
    let (app, pool) = setup().await;
    let token = admin(&app, &pool).await;
    let far_future = 32_503_680_000_000_i64; // year 3000
    push(
        &app,
        &token,
        json!({"history": [episode(far_future, 10.0)]}),
    )
    .await;
    let stored = pull(&app, &token, "since=0").await["history"][0]["updated_at"]
        .as_i64()
        .unwrap();
    assert!(stored < far_future);

    // A genuine later edit still wins over the capped one.
    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    let (_, res) = push(
        &app,
        &token,
        json!({"history": [episode(stored + 1, 20.0)]}),
    )
    .await;
    assert_eq!(res["applied"], 1);
}

/// Device A pushes history and watchlist changes in separate requests while
/// device B keeps pulling: B must end up with every change, none skipped.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_pushes_never_make_a_pull_skip_a_change() {
    const ROUNDS: usize = 150;
    let (app, pool) = setup_on_file("pull-snapshot").await;
    let token = admin(&app, &pool).await;

    let writer = {
        let (app, token) = (app.clone(), token.clone());
        tokio::spawn(async move {
            for i in 0..ROUNDS {
                let at = 1_000 + i as i64;
                let h = movie(&format!("h{i}"), at);
                let (status, _) = push(&app, &token, json!({"history": [h]})).await;
                assert_eq!(status, StatusCode::OK);
                let w = movie(&format!("w{i}"), at);
                let (status, _) = push(&app, &token, json!({"watchlist": [w]})).await;
                assert_eq!(status, StatusCode::OK);
            }
        })
    };

    let mut seen = std::collections::HashSet::new();
    let mut cursor = 0;
    let mut collect = |page: &Value| {
        for key in ["history", "watchlist"] {
            for item in page[key].as_array().unwrap() {
                seen.insert(item["item_key"].as_str().unwrap().to_string());
            }
        }
        page["cursor"].as_i64().unwrap()
    };
    while !writer.is_finished() {
        let page = pull(&app, &token, &format!("since={cursor}&limit=3")).await;
        cursor = collect(&page);
    }
    writer.await.unwrap();
    loop {
        let page = pull(&app, &token, &format!("since={cursor}&limit=50")).await;
        cursor = collect(&page);
        if !page["has_more"].as_bool().unwrap() {
            break;
        }
    }
    assert_eq!(seen.len(), 2 * ROUNDS, "a pull skipped changes");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_pushes_on_wal_never_fail_with_sqlite_busy() {
    let (app, pool) = setup_on_file("concurrent-push").await;
    let token = admin(&app, &pool).await;
    let mut set = tokio::task::JoinSet::new();
    for i in 0..8 {
        let app = app.clone();
        let token = token.clone();
        set.spawn(async move {
            let body = json!({
                "history": [movie(&format!("tt{i}"), 10_000 + i as i64)],
                "watchlist": [movie(&format!("wl{i}"), 10_000 + i as i64)]
            });
            push(&app, &token, body).await
        });
    }
    while let Some(res) = set.join_next().await {
        let (status, body) = res.unwrap();
        assert_eq!(status, StatusCode::OK, "concurrent push failed: {body}");
    }
}
