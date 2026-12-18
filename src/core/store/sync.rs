use super::sqlite::to_json;
use super::{library_item_key, progress_item_key, LocalStandaloneStore, SERVER_SETTINGS_KEY};
use chrono::Utc;
use rusqlite::params;
use serde_json::Value;

/// `updatedAt` (or `addedAt`) of a progress or library item, in Unix ms; 0 if absent.
pub fn item_updated_ms(item: &Value) -> i64 {
    ["updatedAt", "addedAt"]
        .iter()
        .find_map(|k| item.get(*k).and_then(Value::as_str))
        .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
        .map(|d| d.timestamp_millis())
        .unwrap_or(0)
}

/// Removed items waiting to be pushed to the server, with the removed data
/// (ids can contain ':' so the key alone cannot be parsed back).
#[derive(Debug, Clone, PartialEq)]
pub struct Tombstone {
    pub kind: String,
    pub key: String,
    pub deleted_at: i64,
    pub data: Value,
}

impl LocalStandaloneStore {
    pub(super) fn server_sync_enabled(&self) -> bool {
        self.state
            .settings
            .get(SERVER_SETTINGS_KEY)
            .and_then(|s| s.get("refreshToken"))
            .and_then(Value::as_str)
            .is_some_and(|t| !t.trim().is_empty())
    }

    /// Remembers a removal so the next sync can propagate it (only while a
    /// server is configured: offline-only installs keep no trace).
    pub(super) fn record_tombstone(&self, kind: &str, key: &str, data: &Value) {
        if !self.server_sync_enabled() {
            return;
        }
        let Ok(json) = to_json(data) else { return };
        if let Err(err) = self.db.execute(
            "INSERT INTO sync_tombstones (kind, item_key, deleted_at, data) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT (kind, item_key) DO UPDATE SET deleted_at = excluded.deleted_at, data = excluded.data",
            params![kind, key, Utc::now().timestamp_millis(), json],
        ) {
            self.log_db_err("record_tombstone", err);
        }
    }

    pub fn pending_tombstones(&self) -> Vec<Tombstone> {
        let query = || -> rusqlite::Result<Vec<Tombstone>> {
            let mut stmt = self
                .db
                .prepare("SELECT kind, item_key, deleted_at, data FROM sync_tombstones")?;
            let rows = stmt.query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, i64>(2)?,
                    r.get::<_, String>(3)?,
                ))
            })?;
            Ok(rows
                .filter_map(Result::ok)
                .filter_map(|(kind, key, deleted_at, data)| {
                    Some(Tombstone {
                        kind,
                        key,
                        deleted_at,
                        data: serde_json::from_str(&data).ok()?,
                    })
                })
                .collect())
        };
        query().unwrap_or_else(|err| {
            self.log_db_err("pending_tombstones", err);
            Vec::new()
        })
    }

    pub(super) fn delete_tombstone(&self, kind: &str, key: &str) {
        if let Err(err) = self.db.execute(
            "DELETE FROM sync_tombstones WHERE kind = ?1 AND item_key = ?2",
            params![kind, key],
        ) {
            self.log_db_err("delete_tombstone", err);
        }
    }

    /// Forgets removals already pushed (recorded up to `until_ms`).
    pub fn clear_tombstones_until(&self, until_ms: i64) {
        if let Err(err) = self.db.execute(
            "DELETE FROM sync_tombstones WHERE deleted_at <= ?1",
            params![until_ms],
        ) {
            self.log_db_err("clear_tombstones_until", err);
        }
    }

    /// Brings timestamps written while the clock ran ahead back to `now_ms`.
    /// Left in the future they would win every conflict, and the server, which
    /// caps them at its own time on each push, would let them overwrite newer
    /// changes from other devices again and again. Returns how many were fixed.
    pub fn repair_future_timestamps(&mut self, now_ms: i64) -> usize {
        const TOLERANCE_MS: i64 = 60_000;
        let now = crate::core::cloud_sync::ms_to_rfc3339(now_ms);
        let mut fixed = Vec::new();
        for (table, items) in [
            ("progress", &mut self.state.progress),
            ("library", &mut self.state.library),
        ] {
            for item in items.iter_mut() {
                if item_updated_ms(item) <= now_ms + TOLERANCE_MS {
                    continue;
                }
                let key = if table == "progress" {
                    progress_item_key(item)
                } else {
                    library_item_key(item)
                };
                if let (Some(key), Some(obj)) = (key, item.as_object_mut()) {
                    obj.insert("updatedAt".into(), Value::String(now.clone()));
                    fixed.push((table, key, to_json(item)));
                }
            }
        }
        for (table, key, json) in &fixed {
            let sql = if *table == "progress" {
                "UPDATE progress SET data = ?2 WHERE key = ?1"
            } else {
                "UPDATE library SET data = ?2 WHERE item_key = ?1"
            };
            if let Ok(json) = json {
                if let Err(err) = self.db.execute(sql, params![key, json]) {
                    self.log_db_err("repair_future_timestamps", err);
                }
            }
        }
        let repaired_tombstones = match self.db.execute(
            "UPDATE sync_tombstones SET deleted_at = ?1 WHERE deleted_at > ?2",
            params![now_ms, now_ms + TOLERANCE_MS],
        ) {
            Ok(n) => n,
            Err(err) => {
                self.log_db_err("repair_future_timestamps(tombstones)", err);
                0
            }
        };
        fixed.len() + repaired_tombstones
    }

    /// Progress and library items changed at or after `since_ms` (re-sending
    /// one is harmless, missing one written in the same millisecond is not).
    pub fn changes_since(&self, since_ms: i64) -> (Vec<Value>, Vec<Value>) {
        let newer = |items: &[Value]| {
            items
                .iter()
                .filter(|item| item_updated_ms(item) >= since_ms)
                .cloned()
                .collect()
        };
        (newer(&self.state.progress), newer(&self.state.library))
    }

    /// Applies a progress entry from the server if it is newer than the local
    /// one (`None` = remote deletion). Returns whether anything changed.
    #[cfg(test)]
    pub fn merge_remote_progress(
        &mut self,
        key: &str,
        remote: Option<Value>,
        remote_ms: i64,
    ) -> bool {
        let local = self
            .state
            .progress
            .iter()
            .position(|existing| progress_item_key(existing).as_deref() == Some(key));
        if local.is_some_and(|i| item_updated_ms(&self.state.progress[i]) >= remote_ms) {
            return false;
        }
        if let Some(i) = local {
            self.state.progress.remove(i);
        }
        let result = match remote {
            Some(mut item) => {
                if let Some(obj) = item.as_object_mut() {
                    obj.remove("lastStreamUrl");
                }
                let at = self
                    .state
                    .progress
                    .iter()
                    .position(|existing| item_updated_ms(existing) < remote_ms)
                    .unwrap_or(self.state.progress.len());
                let json = to_json(&item);
                self.state.progress.insert(at, item);
                let pos = self.next_progress_pos;
                self.next_progress_pos += 1;
                json.map_err(|_| ()).and_then(|json| {
                    self.db
                        .execute(
                            "INSERT INTO progress (key, pos, data) VALUES (?1, ?2, ?3)
                             ON CONFLICT(key) DO UPDATE SET pos = excluded.pos, data = excluded.data",
                            params![key, pos, json],
                        )
                        .map(drop)
                        .map_err(|err| self.log_db_err("merge_remote_progress", err))
                })
                .map(|()| self.delete_tombstone("progress", key))
            }
            None if local.is_some() => self
                .db
                .execute("DELETE FROM progress WHERE key = ?1", params![key])
                .map(drop)
                .map_err(|err| self.log_db_err("merge_remote_progress", err)),
            None => return false,
        };
        let _ = result;
        true
    }

    /// Library counterpart of [`Self::merge_remote_progress`]; `key` is `type:id`.
    #[cfg(test)]
    pub fn merge_remote_library(
        &mut self,
        key: &str,
        remote: Option<Value>,
        remote_ms: i64,
    ) -> bool {
        let local = self
            .state
            .library
            .iter()
            .position(|existing| library_item_key(existing).as_deref() == Some(key));
        if local.is_some_and(|i| item_updated_ms(&self.state.library[i]) >= remote_ms) {
            return false;
        }
        if let Some(i) = local {
            self.state.library.remove(i);
        }
        match remote {
            Some(item) => {
                let json = to_json(&item);
                self.state.library.insert(0, item);
                let pos = self.next_library_pos;
                self.next_library_pos += 1;
                if let Ok(json) = json {
                    if let Err(err) = self.db.execute(
                        "INSERT INTO library (item_key, pos, data) VALUES (?1, ?2, ?3)
                         ON CONFLICT(item_key) DO UPDATE SET pos = excluded.pos, data = excluded.data",
                        params![key, pos, json],
                    ) {
                        self.log_db_err("merge_remote_library", err);
                    }
                }
                self.delete_tombstone("library", key);
            }
            None if local.is_some() => {
                if let Err(err) = self
                    .db
                    .execute("DELETE FROM library WHERE item_key = ?1", params![key])
                {
                    self.log_db_err("merge_remote_library", err);
                }
            }
            None => return false,
        }
        true
    }

    /// Applies an entire remote pull batch in a single SQLite transaction,
    /// mutating in-memory state only if the commit succeeds.
    pub fn apply_remote_batch(
        &mut self,
        history: &[(String, Option<Value>, i64)],
        watchlist: &[(String, Option<Value>, i64)],
    ) -> usize {
        if history.is_empty() && watchlist.is_empty() {
            return 0;
        }
        let mut next_progress = self.state.progress.clone();
        let mut next_library = self.state.library.clone();
        let mut prog_pos = self.next_progress_pos;
        let mut lib_pos = self.next_library_pos;
        let mut changed = 0usize;

        enum Op {
            UpsertProgress { key: String, pos: i64, json: String },
            DeleteProgress { key: String },
            UpsertLibrary { key: String, pos: i64, json: String },
            DeleteLibrary { key: String },
        }
        let mut ops = Vec::new();

        for (key, remote, remote_ms) in history {
            let local = next_progress
                .iter()
                .position(|existing| progress_item_key(existing).as_deref() == Some(key.as_str()));
            if local.is_some_and(|i| item_updated_ms(&next_progress[i]) >= *remote_ms) {
                continue;
            }
            match remote {
                Some(raw) => {
                    let mut item = raw.clone();
                    if let Some(obj) = item.as_object_mut() {
                        obj.remove("lastStreamUrl");
                    }
                    let Ok(json) = to_json(&item) else { continue };
                    if let Some(i) = local {
                        next_progress.remove(i);
                    }
                    let at = next_progress
                        .iter()
                        .position(|existing| item_updated_ms(existing) < *remote_ms)
                        .unwrap_or(next_progress.len());
                    next_progress.insert(at, item);
                    ops.push(Op::UpsertProgress {
                        key: key.clone(),
                        pos: prog_pos,
                        json,
                    });
                    prog_pos += 1;
                    changed += 1;
                }
                None if local.is_some() => {
                    if let Some(i) = local {
                        next_progress.remove(i);
                    }
                    ops.push(Op::DeleteProgress { key: key.clone() });
                    changed += 1;
                }
                None => {}
            }
        }

        for (key, remote, remote_ms) in watchlist {
            let local = next_library
                .iter()
                .position(|existing| library_item_key(existing).as_deref() == Some(key.as_str()));
            if local.is_some_and(|i| item_updated_ms(&next_library[i]) >= *remote_ms) {
                continue;
            }
            match remote {
                Some(raw) => {
                    let item = raw.clone();
                    let Ok(json) = to_json(&item) else { continue };
                    if let Some(i) = local {
                        next_library.remove(i);
                    }
                    next_library.insert(0, item);
                    ops.push(Op::UpsertLibrary {
                        key: key.clone(),
                        pos: lib_pos,
                        json,
                    });
                    lib_pos += 1;
                    changed += 1;
                }
                None if local.is_some() => {
                    if let Some(i) = local {
                        next_library.remove(i);
                    }
                    ops.push(Op::DeleteLibrary { key: key.clone() });
                    changed += 1;
                }
                None => {}
            }
        }

        if ops.is_empty() {
            return 0;
        }

        let res = (|| -> rusqlite::Result<()> {
            let tx = self.db.unchecked_transaction()?;
            for op in &ops {
                match op {
                    Op::UpsertProgress { key, pos, json } => {
                        tx.execute(
                            "INSERT INTO progress (key, pos, data) VALUES (?1, ?2, ?3)
                             ON CONFLICT(key) DO UPDATE SET pos = excluded.pos, data = excluded.data",
                            params![key, pos, json],
                        )?;
                        tx.execute(
                            "DELETE FROM sync_tombstones WHERE kind = 'progress' AND item_key = ?1",
                            params![key],
                        )?;
                    }
                    Op::DeleteProgress { key } => {
                        tx.execute("DELETE FROM progress WHERE key = ?1", params![key])?;
                    }
                    Op::UpsertLibrary { key, pos, json } => {
                        tx.execute(
                            "INSERT INTO library (item_key, pos, data) VALUES (?1, ?2, ?3)
                             ON CONFLICT(item_key) DO UPDATE SET pos = excluded.pos, data = excluded.data",
                            params![key, pos, json],
                        )?;
                        tx.execute(
                            "DELETE FROM sync_tombstones WHERE kind = 'library' AND item_key = ?1",
                            params![key],
                        )?;
                    }
                    Op::DeleteLibrary { key } => {
                        tx.execute("DELETE FROM library WHERE item_key = ?1", params![key])?;
                    }
                }
            }
            tx.commit()
        })();

        match res {
            Ok(()) => {
                self.state.progress = next_progress;
                self.state.library = next_library;
                self.next_progress_pos = prog_pos;
                self.next_library_pos = lib_pos;
                changed
            }
            Err(err) => {
                self.log_db_err("apply_remote_batch", err);
                0
            }
        }
    }
}
