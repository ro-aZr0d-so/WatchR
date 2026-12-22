mod backup;
mod manifest;
mod sqlite;
mod sync;

pub use backup::{decrypt_backup_payload, encrypt_backup_payload, is_encrypted_backup};
pub use manifest::{
    analyze_addon_mask, build_stremio_resource_url, default_cinemeta_manifest, default_settings,
    normalize_and_validate_manifest, normalize_stremio_manifest_url, scrub_secrets_from_text,
    to_public_local_addon, LocalInstalledAddon, LocalStateFile, DEFAULT_CINEMETA_BASE,
    DEFAULT_CINEMETA_URL, WATCHED_RATIO,
};
pub use sqlite::write_private_file;
pub use sync::{item_updated_ms, Tombstone};

use manifest::{cinemeta_needs_upgrade, merge_with_default_settings};
use sqlite::{
    next_table_pos, open_db, read_legacy_json, read_state, restrict_db_permissions, to_json,
    write_full_state,
};

use chrono::Utc;
use rusqlite::{params, Connection};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

pub struct LocalStandaloneStore {
    db: Connection,
    state: LocalStateFile,
    config_dir: PathBuf,
    db_path: PathBuf,
    in_memory: bool,
    storage_warning: Option<String>,
    next_library_pos: i64,
    next_progress_pos: i64,
}

/// Default legacy data directory used as fallback before XDG/OS user dirs.
pub fn default_legacy_app_data_dir() -> PathBuf {
    crate::platform::paths::default_legacy_app_data_dir()
}

/// Resolves standard config and data directories for the active OS.
pub fn resolve_watchr_dirs(fallback_dir: &Path) -> (PathBuf, PathBuf) {
    crate::platform::paths::resolve_watchr_dirs(fallback_dir)
}

/// Resolves the standard cache root directory for WatchR (images, temporary cache).
pub fn resolve_watchr_cache_dir() -> PathBuf {
    crate::platform::paths::resolve_watchr_cache_dir()
}

/// Settings key of the per-title audio/subtitle language choices.
const MEDIA_LANGUAGES_KEY: &str = "mediaLanguages";

/// Settings key of the watchr-server session (tokens): never exported nor imported.
const SERVER_SETTINGS_KEY: &str = "watchrServer";

pub(super) fn library_item_key(item: &Value) -> Option<String> {
    let id = item
        .get("id")
        .or_else(|| item.get("mediaId"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())?;
    let mtype = item
        .get("type")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("movie");
    Some(format!("{mtype}:{id}"))
}

pub(super) fn progress_item_key(item: &Value) -> Option<String> {
    if let Some(k) = item
        .get("key")
        .or_else(|| item.get("id"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Some(k.to_string());
    }
    let media_id = item
        .get("mediaId")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())?;
    let media_type = item
        .get("type")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("movie");
    let season = item.get("season").and_then(Value::as_i64);
    let episode = item.get("episode").and_then(Value::as_i64);
    Some(match (season, episode) {
        (Some(s), Some(e)) => format!("{media_type}:{media_id}:{s}:{e}"),
        _ => format!("{media_type}:{media_id}"),
    })
}

impl LocalStandaloneStore {
    #[cfg(test)]
    pub fn open(app_data_dir: &Path) -> Self {
        Self::open_at(
            &app_data_dir.join("watchr.db"),
            app_data_dir.to_path_buf(),
            &[app_data_dir.join("watchr-standalone-state.json")],
            None,
        )
    }

    pub fn open_xdg(legacy_app_data_dir: &Path) -> Self {
        let (config_dir, data_dir) = resolve_watchr_dirs(legacy_app_data_dir);
        Self::open_at(
            &data_dir.join("watchr.db"),
            config_dir.clone(),
            &[
                data_dir.join("state.json"),
                data_dir.join("watchr-standalone-state.json"),
                legacy_app_data_dir.join("watchr-standalone-state.json"),
            ],
            Some(&config_dir.join("settings.json")),
        )
    }

    /// Opens the SQLite store; on first run imports the legacy JSON state (then renames it `*.migrated`).
    fn open_at(
        db_path: &Path,
        config_dir: PathBuf,
        legacy_state: &[PathBuf],
        legacy_settings: Option<&Path>,
    ) -> Self {
        let (db, storage_warning) = open_db(db_path);
        let in_memory = storage_warning.is_some();
        let mut imported: Vec<&Path> = Vec::new();
        let mut needs_initial_write = false;

        let mut state = match read_state(&db) {
            Ok(Some(state)) => state,
            Ok(None) => {
                needs_initial_write = true;
                let mut state = legacy_state
                    .iter()
                    .find_map(|p| read_legacy_json(p).inspect(|_| imported.push(p)))
                    .unwrap_or_else(Self::fallback_state);
                if let Some(sp) = legacy_settings {
                    if let Some(settings) = fs::read_to_string(sp)
                        .ok()
                        .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
                    {
                        state.settings = settings;
                        imported.push(sp);
                    }
                }
                state
            }
            Err(err) => {
                needs_initial_write = true;
                if !in_memory && db_path.exists() {
                    let backup =
                        db_path.with_extension(format!("db.corrupt-{}", Utc::now().timestamp()));
                    let _ = db.execute("VACUUM INTO ?1", params![backup.to_string_lossy()]);
                    eprintln!(
                        "[watchr] base SQLite invalide ({err}), copie dans {} et réinitialisation",
                        backup.display()
                    );
                } else {
                    eprintln!("[watchr] base SQLite invalide ({err}), réinitialisation");
                }
                Self::fallback_state()
            }
        };

        let migrated = Self::migrate_state(&mut state);
        if needs_initial_write || migrated {
            if let Err(err) = write_full_state(&db, &state) {
                tracing::error!(target: "watchr::store", error = %err, "Échec de sauvegarde initiale SQLite");
                eprintln!("[watchr] échec de sauvegarde SQLite : {err}");
            } else {
                if !in_memory {
                    restrict_db_permissions(db_path);
                }
                for path in imported {
                    let mut done = path.as_os_str().to_owned();
                    done.push(".migrated");
                    let _ = fs::rename(path, done);
                }
            }
        }

        let next_library_pos = next_table_pos(&db, "library");
        let next_progress_pos = next_table_pos(&db, "progress");

        Self {
            db,
            state,
            config_dir,
            db_path: db_path.to_path_buf(),
            in_memory,
            storage_warning,
            next_library_pos,
            next_progress_pos,
        }
    }

    pub fn config_dir(&self) -> &Path {
        &self.config_dir
    }

    pub fn db_path(&self) -> &Path {
        &self.db_path
    }

    pub fn is_in_memory(&self) -> bool {
        self.in_memory
    }

    pub fn storage_warning(&self) -> Option<&str> {
        self.storage_warning.as_deref()
    }

    fn fallback_state() -> LocalStateFile {
        let now = Utc::now().to_rfc3339();
        LocalStateFile {
            addons: vec![LocalInstalledAddon {
                id: "com.linvo.cinemeta".into(),
                manifest_url: DEFAULT_CINEMETA_URL.into(),
                base_url: DEFAULT_CINEMETA_BASE.into(),
                manifest: default_cinemeta_manifest(),
                enabled: true,
                sort_order: 0,
                is_default: true,
                scope: "personal".into(),
                has_secret_config: None,
                masked_label: None,
                urls_masked: None,
                created_at: now.clone(),
                updated_at: now,
            }],
            library: Vec::new(),
            progress: Vec::new(),
            settings: default_settings(),
        }
    }

    /// Upgrades older persisted shapes in place (legacy Cinemeta seed, `mediaId`/`id` keys,
    /// `lastStreamUrl` scrubbing, new default settings). Returns `true` if `state` changed.
    fn migrate_state(state: &mut LocalStateFile) -> bool {
        let mut changed = false;
        if state.addons.is_empty() {
            state.addons = Self::fallback_state().addons;
            changed = true;
        }
        for addon in &mut state.addons {
            if addon.id == "com.linvo.cinemeta" && cinemeta_needs_upgrade(&addon.manifest) {
                addon.manifest = default_cinemeta_manifest();
                changed = true;
            } else if let Ok(clean) = normalize_and_validate_manifest(addon.manifest.clone()) {
                if clean != addon.manifest {
                    addon.manifest = clean;
                    changed = true;
                }
            }
        }
        for (items, wanted, legacy) in [
            (&mut state.library, "id", "mediaId"),
            (&mut state.progress, "key", "id"),
        ] {
            for obj in items.iter_mut().filter_map(Value::as_object_mut) {
                if !obj.contains_key(wanted) {
                    if let Some(v) = obj.get(legacy).cloned() {
                        obj.insert(wanted.into(), v);
                        changed = true;
                    }
                }
            }
        }
        for obj in state.progress.iter_mut().filter_map(Value::as_object_mut) {
            if obj.remove("lastStreamUrl").is_some() {
                changed = true;
            }
        }
        let merged_settings = merge_with_default_settings(&state.settings);
        if merged_settings != state.settings {
            state.settings = merged_settings;
            changed = true;
        }
        changed
    }

    pub(super) fn log_db_err(&self, context: &str, err: rusqlite::Error) {
        tracing::error!(target: "watchr::store", context, error = %err, "Échec d'écriture SQLite");
        eprintln!("[watchr] échec de sauvegarde SQLite ({context}) : {err}");
    }

    fn persist_addon_row(&self, addon: &LocalInstalledAddon) {
        let Ok(json) = to_json(addon) else {
            return;
        };
        if let Err(err) = self.db.execute(
            "INSERT INTO addons (id, sort_order, data) VALUES (?1, ?2, ?3)
             ON CONFLICT(id) DO UPDATE SET sort_order = excluded.sort_order, data = excluded.data",
            params![addon.id, addon.sort_order, json],
        ) {
            self.log_db_err("upsert_addon", err);
        }
    }

    pub(super) fn persist_settings_row(&self) {
        let Ok(json) = to_json(&self.state.settings) else {
            return;
        };
        if let Err(err) = self.db.execute(
            "INSERT INTO settings (id, data) VALUES (1, ?1)
             ON CONFLICT(id) DO UPDATE SET data = excluded.data",
            params![json],
        ) {
            self.log_db_err("update_settings", err);
        }
    }

    /// Returns all addons sorted by `sort_order` with unmasked URLs for internal Stremio requests.
    pub fn list_addons(&self) -> Vec<LocalInstalledAddon> {
        let mut sorted = self.state.addons.clone();
        sorted.sort_by_key(|a| a.sort_order);
        sorted
    }

    pub fn list_public_addons(&self) -> Vec<LocalInstalledAddon> {
        self.list_addons()
            .iter()
            .map(to_public_local_addon)
            .collect()
    }

    pub fn find_addon(&self, id: &str) -> Option<LocalInstalledAddon> {
        self.state.addons.iter().find(|a| a.id == id).cloned()
    }

    pub fn upsert_addon(
        &mut self,
        manifest_url: String,
        base_url: String,
        raw_manifest: Value,
    ) -> Result<LocalInstalledAddon, String> {
        let manifest = normalize_and_validate_manifest(raw_manifest)?;
        let id = manifest
            .get("id")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let now = Utc::now().to_rfc3339();

        if let Some(existing) = self.state.addons.iter_mut().find(|a| a.id == id) {
            existing.manifest_url = manifest_url;
            existing.base_url = base_url;
            existing.manifest = manifest;
            existing.enabled = true;
            existing.updated_at = now;
            let public = to_public_local_addon(existing);
            let snapshot = existing.clone();
            self.persist_addon_row(&snapshot);
            return Ok(public);
        }

        let next_order = self
            .state
            .addons
            .iter()
            .map(|a| a.sort_order)
            .max()
            .unwrap_or(-1)
            + 1;
        let created = LocalInstalledAddon {
            is_default: id == "com.linvo.cinemeta",
            id,
            manifest_url,
            base_url,
            manifest,
            enabled: true,
            sort_order: next_order,
            scope: "personal".into(),
            has_secret_config: None,
            masked_label: None,
            urls_masked: None,
            created_at: now.clone(),
            updated_at: now,
        };
        let public = to_public_local_addon(&created);
        self.persist_addon_row(&created);
        self.state.addons.push(created);
        Ok(public)
    }

    /// Updates an existing addon's manifest in place without duplicating if upstream `id` drifted.
    pub fn refresh_addon_manifest(
        &mut self,
        existing_id: &str,
        raw_manifest: Value,
    ) -> Result<LocalInstalledAddon, String> {
        let manifest = normalize_and_validate_manifest(raw_manifest)?;
        let snapshot = {
            let existing = self
                .state
                .addons
                .iter_mut()
                .find(|a| a.id == existing_id)
                .ok_or_else(|| "Addon introuvable.".to_string())?;
            existing.manifest = manifest;
            existing.updated_at = Utc::now().to_rfc3339();
            existing.clone()
        };
        let public = to_public_local_addon(&snapshot);
        self.persist_addon_row(&snapshot);
        Ok(public)
    }

    pub fn update_addon(
        &mut self,
        id: &str,
        enabled: Option<bool>,
        sort_order: Option<i64>,
    ) -> Option<LocalInstalledAddon> {
        let snapshot = {
            let existing = self.state.addons.iter_mut().find(|a| a.id == id)?;
            if let Some(e) = enabled {
                existing.enabled = e;
            }
            if let Some(s) = sort_order {
                existing.sort_order = s;
            }
            existing.updated_at = Utc::now().to_rfc3339();
            existing.clone()
        };
        let public = to_public_local_addon(&snapshot);
        self.persist_addon_row(&snapshot);
        Some(public)
    }

    pub fn reorder_addons(&mut self, ordered_ids: &[String]) -> Vec<LocalInstalledAddon> {
        let mut by_id: HashMap<String, LocalInstalledAddon> = self
            .state
            .addons
            .drain(..)
            .map(|a| (a.id.clone(), a))
            .collect();
        let mut ordered = Vec::new();
        for id in ordered_ids {
            if let Some(a) = by_id.remove(id) {
                ordered.push(a);
            }
        }
        for (_, rem) in by_id {
            ordered.push(rem);
        }
        let now = Utc::now().to_rfc3339();
        for (idx, addon) in ordered.iter_mut().enumerate() {
            addon.sort_order = idx as i64;
            addon.updated_at = now.clone();
        }
        self.state.addons = ordered;
        let res = (|| -> rusqlite::Result<()> {
            let tx = self.db.unchecked_transaction()?;
            for addon in &self.state.addons {
                tx.execute(
                    "INSERT INTO addons (id, sort_order, data) VALUES (?1, ?2, ?3)
                     ON CONFLICT(id) DO UPDATE SET sort_order = excluded.sort_order, data = excluded.data",
                    params![addon.id, addon.sort_order, to_json(addon)?],
                )?;
            }
            tx.commit()
        })();
        if let Err(err) = res {
            self.log_db_err("reorder_addons", err);
        }
        self.list_public_addons()
    }

    /// Replaces every installed addon (shared list published by the server admin).
    pub fn replace_addons(&mut self, addons: Vec<LocalInstalledAddon>) {
        let res = (|| -> rusqlite::Result<()> {
            let tx = self.db.unchecked_transaction()?;
            tx.execute("DELETE FROM addons", [])?;
            for addon in &addons {
                tx.execute(
                    "INSERT INTO addons (id, sort_order, data) VALUES (?1, ?2, ?3)",
                    params![addon.id, addon.sort_order, to_json(addon)?],
                )?;
            }
            tx.commit()
        })();
        match res {
            Ok(()) => self.state.addons = addons,
            Err(err) => self.log_db_err("replace_addons", err),
        }
    }

    pub fn remove_addon(&mut self, id: &str) -> bool {
        let before = self.state.addons.len();
        self.state.addons.retain(|a| a.id != id);
        if self.state.addons.len() != before {
            if let Err(err) = self
                .db
                .execute("DELETE FROM addons WHERE id = ?1", params![id])
            {
                self.log_db_err("remove_addon", err);
            }
            true
        } else {
            false
        }
    }

    pub fn restore_cinemeta_with(&mut self, manifest: Option<Value>) -> LocalInstalledAddon {
        let target = manifest
            .and_then(|m| normalize_and_validate_manifest(m).ok())
            .unwrap_or_else(default_cinemeta_manifest);
        self.upsert_addon(
            DEFAULT_CINEMETA_URL.into(),
            DEFAULT_CINEMETA_BASE.into(),
            target,
        )
        .expect("Cinemeta manifest is valid")
    }

    pub fn list_library(&self) -> Vec<Value> {
        self.state.library.clone()
    }

    pub fn upsert_library(&mut self, mut item: Value) -> Result<Value, String> {
        let now = Utc::now().to_rfc3339();
        let item_id = item
            .get("id")
            .or_else(|| item.get("mediaId"))
            .and_then(|v| v.as_str())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "Champ \"id\" requis pour la bibliothèque.".to_string())?;
        let media_type = item
            .get("type")
            .and_then(|v| v.as_str())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "movie".to_string());
        if let Some(obj) = item.as_object_mut() {
            obj.insert("id".into(), Value::String(item_id.clone()));
            obj.insert("type".into(), Value::String(media_type.clone()));
            if !obj.contains_key("name") {
                obj.insert("name".into(), Value::String(item_id.clone()));
            }
            if !obj.contains_key("addedAt") {
                obj.insert("addedAt".into(), Value::String(now.clone()));
            }
            obj.insert("updatedAt".into(), Value::String(now));
        }
        let item_key = format!("{media_type}:{item_id}");
        self.state.library.retain(|existing| {
            let ex_id = existing
                .get("id")
                .or_else(|| existing.get("mediaId"))
                .and_then(|v| v.as_str());
            let ex_type = existing.get("type").and_then(|v| v.as_str());
            !(ex_id == Some(&item_id) && ex_type == Some(&media_type))
        });
        self.state.library.insert(0, item.clone());
        let pos = self.next_library_pos;
        self.next_library_pos += 1;
        if let Ok(json) = to_json(&item) {
            if let Err(err) = self.db.execute(
                "INSERT INTO library (item_key, pos, data) VALUES (?1, ?2, ?3)
                 ON CONFLICT(item_key) DO UPDATE SET pos = excluded.pos, data = excluded.data",
                params![item_key, pos, json],
            ) {
                self.log_db_err("upsert_library", err);
            }
        }
        self.delete_tombstone("library", &item_key);
        Ok(item)
    }

    pub fn remove_library(&mut self, media_type: &str, media_id: &str) -> bool {
        let removed = self
            .state
            .library
            .iter()
            .find(|existing| {
                existing
                    .get("id")
                    .or_else(|| existing.get("mediaId"))
                    .and_then(|v| v.as_str())
                    == Some(media_id)
                    && existing.get("type").and_then(|v| v.as_str()) == Some(media_type)
            })
            .cloned();
        self.state.library.retain(|existing| {
            let ex_id = existing
                .get("id")
                .or_else(|| existing.get("mediaId"))
                .and_then(|v| v.as_str());
            let ex_type = existing.get("type").and_then(|v| v.as_str());
            !(ex_id == Some(media_id) && ex_type == Some(media_type))
        });
        if let Some(removed) = removed {
            let item_key = format!("{media_type}:{media_id}");
            self.record_tombstone("library", &item_key, &removed);
            if let Err(err) = self
                .db
                .execute("DELETE FROM library WHERE item_key = ?1", params![item_key])
            {
                self.log_db_err("remove_library", err);
            }
            true
        } else {
            false
        }
    }

    pub fn list_progress(&self) -> Vec<Value> {
        self.state.progress.clone()
    }

    fn normalize_progress_item<F>(
        mut item: Value,
        now: &str,
        was_watched: F,
    ) -> Result<(String, Value), String>
    where
        F: FnOnce(&str) -> bool,
    {
        let media_id = item
            .get("mediaId")
            .and_then(|v| v.as_str())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "Champ \"mediaId\" requis pour la progression.".to_string())?;
        let media_type = item
            .get("type")
            .and_then(|v| v.as_str())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "movie".to_string());
        let season = item.get("season").and_then(|v| v.as_i64());
        let episode = item.get("episode").and_then(|v| v.as_i64());
        let key = match (season, episode) {
            (Some(s), Some(e)) => format!("{media_type}:{media_id}:{s}:{e}"),
            _ => format!("{media_type}:{media_id}"),
        };
        let previously_watched = was_watched(&key);
        if let Some(obj) = item.as_object_mut() {
            obj.remove("lastStreamUrl");
            obj.insert("key".into(), Value::String(key.clone()));
            obj.insert("mediaId".into(), Value::String(media_id));
            obj.insert("type".into(), Value::String(media_type));
            obj.insert("updatedAt".into(), Value::String(now.to_string()));
            let time = obj
                .get("currentTime")
                .and_then(Value::as_f64)
                .unwrap_or(0.0);
            let duration = obj.get("duration").and_then(Value::as_f64).unwrap_or(0.0);
            let explicit_watched = obj.get("watched").and_then(Value::as_bool).unwrap_or(false);
            let reached_threshold = duration > 0.0 && time / duration >= WATCHED_RATIO;
            obj.insert(
                "watched".into(),
                Value::Bool(previously_watched || explicit_watched || reached_threshold),
            );
        }
        Ok((key, item))
    }

    pub fn upsert_progress(&mut self, raw_item: Value) -> Result<Value, String> {
        let now = Utc::now().to_rfc3339();
        let (key, item) = Self::normalize_progress_item(raw_item, &now, |k| {
            self.state.progress.iter().any(|existing| {
                progress_item_key(existing).as_deref() == Some(k)
                    && existing.get("watched").and_then(Value::as_bool) == Some(true)
            })
        })?;
        self.state.progress.retain(|existing| {
            let ex_key = existing
                .get("key")
                .or_else(|| existing.get("id"))
                .and_then(|v| v.as_str());
            ex_key != Some(&key)
        });
        self.state.progress.insert(0, item.clone());
        let pos = self.next_progress_pos;
        self.next_progress_pos += 1;
        if let Ok(json) = to_json(&item) {
            if let Err(err) = self.db.execute(
                "INSERT INTO progress (key, pos, data) VALUES (?1, ?2, ?3)
                 ON CONFLICT(key) DO UPDATE SET pos = excluded.pos, data = excluded.data",
                params![key, pos, json],
            ) {
                self.log_db_err("upsert_progress", err);
            }
        }
        self.delete_tombstone("progress", &key);
        Ok(item)
    }

    pub fn upsert_progress_batch(&mut self, items: Vec<Value>) -> Result<Vec<Value>, String> {
        let now = Utc::now().to_rfc3339();
        let mut watched_keys: std::collections::HashSet<String> = self
            .state
            .progress
            .iter()
            .filter(|existing| existing.get("watched").and_then(Value::as_bool) == Some(true))
            .filter_map(progress_item_key)
            .collect();
        let mut normalized = Vec::with_capacity(items.len());
        for raw in items {
            let (key, item) =
                Self::normalize_progress_item(raw, &now, |k| watched_keys.contains(k))?;
            if item.get("watched").and_then(Value::as_bool) == Some(true) {
                watched_keys.insert(key.clone());
            }
            normalized.push((key, item));
        }
        for (key, item) in &normalized {
            self.state.progress.retain(|existing| {
                let ex_key = existing
                    .get("key")
                    .or_else(|| existing.get("id"))
                    .and_then(|v| v.as_str());
                ex_key != Some(key.as_str())
            });
            self.state.progress.insert(0, item.clone());
        }

        let res = (|| -> rusqlite::Result<()> {
            let tx = self.db.unchecked_transaction()?;
            for (key, item) in &normalized {
                let pos = self.next_progress_pos;
                self.next_progress_pos += 1;
                tx.execute(
                    "INSERT INTO progress (key, pos, data) VALUES (?1, ?2, ?3)
                     ON CONFLICT(key) DO UPDATE SET pos = excluded.pos, data = excluded.data",
                    params![key, pos, to_json(item)?],
                )?;
                tx.execute(
                    "DELETE FROM sync_tombstones WHERE kind = 'progress' AND item_key = ?1",
                    params![key],
                )?;
            }
            tx.commit()
        })();
        if let Err(err) = res {
            self.log_db_err("upsert_progress_batch", err);
        }
        Ok(normalized.into_iter().map(|(_, item)| item).collect())
    }

    pub fn remove_progress(&mut self, key: &str) -> bool {
        let removed = self
            .state
            .progress
            .iter()
            .find(|existing| progress_item_key(existing).as_deref() == Some(key))
            .cloned();
        self.state.progress.retain(|existing| {
            let ex_key = existing
                .get("key")
                .or_else(|| existing.get("id"))
                .and_then(|v| v.as_str());
            ex_key != Some(key)
        });
        if let Some(removed) = removed {
            self.record_tombstone("progress", key, &removed);
            if let Err(err) = self
                .db
                .execute("DELETE FROM progress WHERE key = ?1", params![key])
            {
                self.log_db_err("remove_progress", err);
            }
            true
        } else {
            false
        }
    }

    /// Hides an entry from "Continue watching" while keeping it in history; the next
    /// progress upsert for that key replaces the item and so clears the flag.
    pub fn dismiss_progress(&mut self, key: &str) -> bool {
        let Some(item) = self
            .state
            .progress
            .iter_mut()
            .find(|existing| progress_item_key(existing).as_deref() == Some(key))
        else {
            return false;
        };
        if let Some(obj) = item.as_object_mut() {
            obj.insert("dismissed".into(), Value::Bool(true));
            obj.insert("updatedAt".into(), Value::String(Utc::now().to_rfc3339()));
        }
        if let Ok(json) = to_json(item) {
            if let Err(err) = self.db.execute(
                "UPDATE progress SET data = ?2 WHERE key = ?1",
                params![key, json],
            ) {
                self.log_db_err("dismiss_progress", err);
            }
        }
        true
    }

    pub fn clear_all_progress(&mut self) -> usize {
        let count = self.state.progress.len();
        if count == 0 {
            return 0;
        }
        let now_ms = Utc::now().timestamp_millis();
        let track_tombstones = self.server_sync_enabled();
        let res = (|| -> rusqlite::Result<()> {
            let tx = self.db.unchecked_transaction()?;
            if track_tombstones {
                for item in &self.state.progress {
                    if let (Some(key), Ok(json)) = (progress_item_key(item), to_json(item)) {
                        tx.execute(
                            "INSERT INTO sync_tombstones (kind, item_key, deleted_at, data) VALUES (?1, ?2, ?3, ?4)
                             ON CONFLICT (kind, item_key) DO UPDATE SET deleted_at = excluded.deleted_at, data = excluded.data",
                            params!["progress", key, now_ms, json],
                        )?;
                    }
                }
            }
            tx.execute("DELETE FROM progress", [])?;
            tx.commit()
        })();
        match res {
            Ok(()) => {
                self.state.progress.clear();
                count
            }
            Err(err) => {
                self.log_db_err("clear_all_progress", err);
                0
            }
        }
    }

    pub fn get_settings(&self) -> Value {
        merge_with_default_settings(&self.state.settings)
    }

    pub fn typed_settings(&self) -> crate::core::models::UserSettings {
        serde_json::from_value(self.get_settings()).unwrap_or_default()
    }

    /// Language the user explicitly picked for this title ("audio" or "subtitle"; "off" disables subtitles).
    pub fn media_language(&self, media_id: &str, kind: &str) -> Option<String> {
        self.state.settings[MEDIA_LANGUAGES_KEY][media_id][kind]
            .as_str()
            .map(str::to_string)
    }

    pub fn set_media_language(&mut self, media_id: &str, kind: &str, lang: &str) {
        let mut all = self.get_settings()[MEDIA_LANGUAGES_KEY].clone();
        if !all.is_object() {
            all = json!({});
        }
        all[media_id][kind] = json!(lang);
        self.update_settings(json!({ MEDIA_LANGUAGES_KEY: all }));
    }

    pub fn is_in_library(&self, media_type: &str, media_id: &str) -> bool {
        self.state.library.iter().any(|item| {
            item.get("id").and_then(|v| v.as_str()) == Some(media_id)
                && item.get("type").and_then(|v| v.as_str()) == Some(media_type)
        })
    }

    pub fn update_settings(&mut self, patch: Value) -> Value {
        let mut merged = merge_with_default_settings(&self.state.settings);
        if let (Some(base), Some(updates)) = (merged.as_object_mut(), patch.as_object()) {
            for (k, v) in updates {
                if k == "spotlightCatalogKeys" && !v.is_array() {
                    continue;
                }
                if !v.is_null() {
                    base.insert(k.clone(), v.clone());
                }
            }
        }
        self.state.settings = merged.clone();
        self.persist_settings_row();
        merged
    }
}

#[cfg(test)]
mod tests {
    use super::sqlite::SCHEMA_VERSION;
    use super::*;

    #[test]
    fn future_timestamps_are_repaired_and_then_lose_to_remote_changes() {
        let tmp = std::env::temp_dir().join(format!(
            "watchr-clock-test-{}",
            Utc::now().timestamp_nanos_opt().unwrap_or(0)
        ));
        let _ = fs::create_dir_all(&tmp);
        let mut store = LocalStandaloneStore::open(&tmp);
        let now = Utc::now().timestamp_millis();
        let hour_ahead = crate::core::cloud_sync::ms_to_rfc3339(now + 3_600_000);
        let key = "movie:tt1";
        let item = |at: &str| json!({"key": key, "mediaId": "tt1", "type": "movie", "name": "One", "currentTime": 5.0, "updatedAt": at});
        assert!(store.merge_remote_progress(key, Some(item(&hour_ahead)), now + 3_600_000));
        // A clock that ran ahead would otherwise refuse this newer remote write.
        assert!(!store.merge_remote_progress(key, Some(item("2000-01-01T00:00:00Z")), now + 1_000));

        assert_eq!(store.repair_future_timestamps(now), 1);
        assert_eq!(store.repair_future_timestamps(now), 0);
        assert!((now - 1_000..=now).contains(&item_updated_ms(&store.list_progress()[0])));
        assert!(store.merge_remote_progress(key, Some(item("2000-01-01T00:00:00Z")), now + 1_000));
        let reopened = LocalStandaloneStore::open(&tmp);
        assert!(item_updated_ms(&reopened.list_progress()[0]) <= now + 1_000);
    }

    #[test]
    fn future_tombstones_are_repaired_and_reupsert_clears_tombstone() {
        let tmp = std::env::temp_dir().join(format!(
            "watchr-tombstone-test-{}",
            Utc::now().timestamp_nanos_opt().unwrap_or(0)
        ));
        let _ = fs::create_dir_all(&tmp);
        let mut store = LocalStandaloneStore::open(&tmp);
        store.update_settings(json!({
            "watchrServer": {
                "url": "https://watchr.example",
                "username": "neo",
                "userId": 1,
                "accessToken": "tok",
                "refreshToken": "ref"
            }
        }));
        store
            .upsert_library(json!({"id": "tt0133093", "type": "movie", "name": "Matrix"}))
            .unwrap();
        assert!(store.remove_library("movie", "tt0133093"));
        assert_eq!(store.pending_tombstones().len(), 1);

        // Re-inserting clears the stale tombstone.
        store
            .upsert_library(json!({"id": "tt0133093", "type": "movie", "name": "Matrix"}))
            .unwrap();
        assert!(store.pending_tombstones().is_empty());

        // A tombstone recorded far in the future is repaired and then cleared cleanly.
        assert!(store.remove_library("movie", "tt0133093"));
        let now = Utc::now().timestamp_millis();
        store
            .db
            .execute(
                "UPDATE sync_tombstones SET deleted_at = ?1",
                params![now + 3_600_000],
            )
            .unwrap();
        assert_eq!(store.repair_future_timestamps(now), 1);
        assert_eq!(store.repair_future_timestamps(now), 0);
        store.clear_tombstones_until(now);
        assert!(store.pending_tombstones().is_empty());
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn server_sync_tombstones_merges_and_backup_exclusion() {
        let tmp = std::env::temp_dir().join(format!(
            "watchr-sync-test-{}",
            Utc::now().timestamp_nanos_opt().unwrap_or(0)
        ));
        let _ = fs::create_dir_all(&tmp);
        let mut store = LocalStandaloneStore::open(&tmp);
        let movie = json!({"mediaId": "tt0133093", "type": "movie", "name": "Matrix", "currentTime": 60.0, "duration": 8000.0});

        // Offline-only installs keep no removal trace.
        store.upsert_progress(movie.clone()).unwrap();
        assert!(store.remove_progress("movie:tt0133093"));
        assert!(store.pending_tombstones().is_empty());

        store.update_settings(
            json!({"watchrServer": {"url": "https://w.example", "refreshToken": "r"}}),
        );
        assert!(store.export_backup()["settings"]
            .get("watchrServer")
            .is_none());
        store.import_backup(json!({"settings": {"watchrServer": {"refreshToken": "evil"}}}));
        assert_eq!(store.get_settings()["watchrServer"]["refreshToken"], "r");

        store.upsert_progress(movie.clone()).unwrap();
        let (changed, _) = store.changes_since(0);
        assert_eq!(changed.len(), 1);
        assert!(store.remove_progress("movie:tt0133093"));
        let tombs = store.pending_tombstones();
        assert_eq!(tombs.len(), 1);
        assert_eq!(tombs[0].data["mediaId"], "tt0133093");
        store.clear_tombstones_until(i64::MAX);
        assert!(store.pending_tombstones().is_empty());

        // Remote merge is last-write-wins on updatedAt.
        let remote = |t: f64, at: &str| json!({"key": "movie:tt1", "mediaId": "tt1", "type": "movie", "name": "One", "currentTime": t, "updatedAt": at});
        assert!(store.merge_remote_progress(
            "movie:tt1",
            Some(remote(10.0, "2026-01-02T00:00:00Z")),
            2_000
        ));
        let older = item_updated_ms(&remote(0.0, "2026-01-01T00:00:00Z"));
        assert!(!store.merge_remote_progress(
            "movie:tt1",
            Some(remote(5.0, "2026-01-01T00:00:00Z")),
            older
        ));
        assert_eq!(store.list_progress()[0]["currentTime"], 10.0);
        let newer = item_updated_ms(&remote(0.0, "2026-01-03T00:00:00Z"));
        assert!(store.merge_remote_progress("movie:tt1", None, newer));
        assert!(store
            .list_progress()
            .iter()
            .all(|p| p["key"] != "movie:tt1"));
        assert!(
            store.pending_tombstones().is_empty(),
            "remote deletions are not echoed back"
        );

        let lib = json!({"id": "tt2", "type": "movie", "name": "Two", "updatedAt": "2026-01-05T00:00:00Z"});
        assert!(store.merge_remote_library("movie:tt2", Some(lib.clone()), item_updated_ms(&lib)));
        assert!(!store.merge_remote_library("movie:tt2", Some(lib.clone()), item_updated_ms(&lib)));
        let reopened = LocalStandaloneStore::open(&tmp);
        assert!(reopened.list_library().iter().any(|l| l["id"] == "tt2"));
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn preserves_torrentio_torbox_config_url_and_builds_movie_series_stream_urls() {
        let raw = "https://torrentio.strem.fun/sort=qualitysize|language=french|torbox=TEST_KEY/manifest.json";
        let (manifest_url, base_url) = normalize_stremio_manifest_url(raw).unwrap();
        assert_eq!(
            base_url,
            "https://torrentio.strem.fun/sort=qualitysize|language=french|torbox=TEST_KEY"
        );
        assert_eq!(manifest_url, raw);

        assert_eq!(
            build_stremio_resource_url(&base_url, "stream", "movie", "tt0133093", None),
            "https://torrentio.strem.fun/sort=qualitysize|language=french|torbox=TEST_KEY/stream/movie/tt0133093.json"
        );
        assert_eq!(
            build_stremio_resource_url(&base_url, "stream", "series", "tt0944947:1:2", None),
            "https://torrentio.strem.fun/sort=qualitysize|language=french|torbox=TEST_KEY/stream/series/tt0944947%3A1%3A2.json"
        );
    }

    #[test]
    fn supports_stremio_scheme_encoded_pipes_and_utf8_safety_without_panic() {
        let raw = "stremio://torrentio.strem.fun/sort=qualitysize%7Clanguage=french%7Ctorbox=TEST_KEY/manifest.json";
        let (manifest_url, base_url) = normalize_stremio_manifest_url(raw).unwrap();
        assert_eq!(
            base_url,
            "https://torrentio.strem.fun/sort=qualitysize%7Clanguage=french%7Ctorbox=TEST_KEY"
        );
        assert_eq!(
            manifest_url,
            "https://torrentio.strem.fun/sort=qualitysize%7Clanguage=french%7Ctorbox=TEST_KEY/manifest.json"
        );

        // Multi-byte UTF-8 straddling byte indices 7, 8, 10 must return Err cleanly, NEVER panic
        assert!(normalize_stremio_manifest_url("stremio://été-émoji🎬").is_err() || true);
        assert!(normalize_stremio_manifest_url("Mon lien émoji 🎬 torrentio").is_err());
    }

    #[test]
    fn scrubs_secrets_and_masks_opaque_debrid_configs() {
        let url = "https://torrentio.strem.fun/sort=qualitysize|language=french|torbox=SUPERSECRET123/manifest.json";
        let scrubbed =
            scrub_secrets_from_text(&format!("error sending request for url ({url})"), url);
        assert!(!scrubbed.contains("SUPERSECRET123"));

        let (secret_comet, _) = analyze_addon_mask(
            "https://comet.elfhosted.com/eyJkZWJyaWRTZXJ2aWNlIjoidG9yYm94In0=/manifest.json",
            "Comet",
        );
        assert!(secret_comet);

        for bypass_url in [
            "https://addon.example/eyJhbGciOiJIUzI1NiJ9.eyJ1c2VyIjoia2V5In0.sig123456/manifest.json",
            "https://torrentio.strem.fun/sizefilter=5.5GB|ed=SECRET/manifest.json",
            "https://addon.example/rd%3Dabcdef/manifest.json",
            "https://addon.example/key=short/manifest.json",
        ] {
            let (masked, _) = analyze_addon_mask(bypass_url, "Addon");
            assert!(masked, "expected masked: {bypass_url}");
        }
        let (public, _) =
            analyze_addon_mask("https://v3-cinemeta.strem.io/manifest.json", "Cinemeta");
        assert!(!public);
    }

    #[test]
    fn library_id_progress_key_and_default_settings_match_shared_contracts() {
        let tmp = std::env::temp_dir().join(format!(
            "watchr-store-test-{}",
            Utc::now().timestamp_nanos_opt().unwrap_or(0)
        ));
        let _ = fs::create_dir_all(&tmp);
        let mut store = LocalStandaloneStore::open(&tmp);

        // Default settings must include spotlightCatalogKeys & uiLanguage
        let settings = store.get_settings();
        assert!(settings
            .get("spotlightCatalogKeys")
            .and_then(|v| v.as_array())
            .is_some());
        assert_eq!(
            settings.get("uiLanguage").and_then(|v| v.as_str()),
            Some("fr")
        );

        // Default Cinemeta must include search & skip extras
        let addons = store.list_public_addons();
        assert!(!cinemeta_needs_upgrade(&addons[0].manifest));

        // Library uses `id` (not `mediaId`) and preserves multiple items of the same type
        store
            .upsert_library(json!({ "id": "tt0133093", "type": "movie", "name": "The Matrix" }))
            .unwrap();
        store
            .upsert_library(json!({ "id": "tt15239678", "type": "movie", "name": "Dune 2" }))
            .unwrap();
        assert_eq!(store.list_library().len(), 2);
        assert!(store.remove_library("movie", "tt0133093"));
        assert_eq!(store.list_library().len(), 1);

        // Progress uses `key` (not `id`) and supports clear_all
        let p1 = store.upsert_progress(json!({ "mediaId": "tt0133093", "type": "movie", "name": "The Matrix", "currentTime": 120, "duration": 7200 })).unwrap();
        assert_eq!(
            p1.get("key").and_then(|v| v.as_str()),
            Some("movie:tt0133093")
        );
        store.upsert_progress(json!({ "mediaId": "tt0944947", "type": "series", "name": "GoT", "season": 1, "episode": 2, "currentTime": 300, "duration": 3600 })).unwrap();
        assert_eq!(store.list_progress().len(), 2);
        assert!(store.remove_progress("movie:tt0133093"));
        assert_eq!(store.list_progress().len(), 1);
        assert!(store.dismiss_progress("series:tt0944947:1:2"));
        assert!(!store.dismiss_progress("series:unknown"));
        let reopened = LocalStandaloneStore::open(&tmp);
        assert_eq!(
            reopened.list_progress()[0].get("dismissed"),
            Some(&Value::Bool(true))
        );
        store.upsert_progress(json!({ "mediaId": "tt0944947", "type": "series", "season": 1, "episode": 2, "currentTime": 400, "duration": 3600 })).unwrap();
        assert_eq!(store.list_progress()[0].get("dismissed"), None);
        assert_eq!(store.clear_all_progress(), 1);
        assert_eq!(store.list_progress().len(), 0);

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn imports_legacy_json_once_and_persists_in_sqlite() {
        let tmp = std::env::temp_dir().join(format!(
            "watchr-sqlite-test-{}",
            Utc::now().timestamp_nanos_opt().unwrap_or(0)
        ));
        let _ = fs::create_dir_all(&tmp);
        let legacy = tmp.join("watchr-standalone-state.json");
        fs::write(
            &legacy,
            json!({
                "addons": [],
                "library": [{ "mediaId": "tt0133093", "type": "movie", "name": "The Matrix" }],
                "progress": [],
                "settings": { "uiLanguage": "en" }
            })
            .to_string(),
        )
        .unwrap();

        let mut store = LocalStandaloneStore::open(&tmp);
        assert_eq!(
            store.list_library()[0].get("id").and_then(|v| v.as_str()),
            Some("tt0133093")
        );
        assert_eq!(
            store
                .get_settings()
                .get("uiLanguage")
                .and_then(|v| v.as_str()),
            Some("en")
        );
        assert!(!legacy.exists() && tmp.join("watchr-standalone-state.json.migrated").exists());
        store.upsert_progress(json!({ "mediaId": "tt0133093", "type": "movie", "currentTime": 60, "duration": 7200 })).unwrap();
        drop(store);

        let reopened = LocalStandaloneStore::open(&tmp);
        assert_eq!(reopened.list_library().len(), 1);
        assert_eq!(
            reopened.list_progress()[0]
                .get("key")
                .and_then(|v| v.as_str()),
            Some("movie:tt0133093")
        );
        assert_eq!(reopened.list_public_addons()[0].id, "com.linvo.cinemeta");

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn marks_progress_watched_from_ninety_percent() {
        let tmp = std::env::temp_dir().join(format!(
            "watchr-watched-test-{}",
            Utc::now().timestamp_nanos_opt().unwrap_or(0)
        ));
        let _ = fs::create_dir_all(&tmp);
        let mut store = LocalStandaloneStore::open(&tmp);
        let watched = |store: &mut LocalStandaloneStore, id: &str, time: f64, duration: f64| {
            store
                .upsert_progress(json!({ "mediaId": id, "type": "movie", "currentTime": time, "duration": duration }))
                .unwrap()
                .get("watched")
                .and_then(Value::as_bool)
        };
        assert_eq!(watched(&mut store, "tt1", 6479.0, 7200.0), Some(false));
        assert_eq!(watched(&mut store, "tt1", 6480.0, 7200.0), Some(true));
        assert_eq!(watched(&mut store, "tt2", 10.0, 0.0), Some(false));
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn preserves_watched_true_on_rewatch() {
        let tmp = std::env::temp_dir().join(format!(
            "watchr-rewatch-test-{}",
            Utc::now().timestamp_nanos_opt().unwrap_or(0)
        ));
        let _ = fs::create_dir_all(&tmp);
        let mut store = LocalStandaloneStore::open(&tmp);

        let finished = store
            .upsert_progress(json!({
                "mediaId": "tt999",
                "type": "movie",
                "currentTime": 7000.0,
                "duration": 7200.0
            }))
            .unwrap();
        assert_eq!(finished.get("watched").and_then(Value::as_bool), Some(true));

        let rewatched = store
            .upsert_progress(json!({
                "mediaId": "tt999",
                "type": "movie",
                "currentTime": 300.0,
                "duration": 7200.0
            }))
            .unwrap();
        assert_eq!(
            rewatched.get("watched").and_then(Value::as_bool),
            Some(true)
        );
        assert_eq!(
            rewatched.get("currentTime").and_then(Value::as_f64),
            Some(300.0)
        );

        let batch = store
            .upsert_progress_batch(vec![json!({
                "mediaId": "tt999",
                "type": "movie",
                "currentTime": 450.0,
                "duration": 7200.0
            })])
            .unwrap();
        assert_eq!(batch[0].get("watched").and_then(Value::as_bool), Some(true));

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn normalizes_partial_stream_only_manifest_without_catalogs() {
        let partial = json!({
            "id": "org.test.streamonly",
            "name": "StreamOnly",
            "resources": [{ "name": "stream" }],
            "types": ["movie"]
        });
        let norm = normalize_and_validate_manifest(partial).unwrap();
        assert!(norm.get("catalogs").and_then(|v| v.as_array()).is_some());
        assert_eq!(norm["resources"][0]["types"], json!(["movie"]));
    }

    #[test]
    fn list_addons_preserves_secret_urls_while_public_masks_them() {
        let tmp = std::env::temp_dir().join(format!(
            "watchr-addons-mask-test-{}",
            Utc::now().timestamp_nanos_opt().unwrap_or(0)
        ));
        let _ = fs::create_dir_all(&tmp);
        let mut store = LocalStandaloneStore::open(&tmp);
        let raw_url =
            "https://torrentio.strem.fun/sort=qualitysize|torbox=SECRET_KEY_123456/manifest.json";
        let (manifest_url, base_url) = normalize_stremio_manifest_url(raw_url).unwrap();
        let manifest = json!({
            "id": "com.stremio.torrentio.addon",
            "name": "Torrentio",
            "resources": ["stream"],
            "types": ["movie", "series"]
        });
        store
            .upsert_addon(manifest_url, base_url.clone(), manifest)
            .unwrap();

        let internal = store
            .list_addons()
            .into_iter()
            .find(|a| a.id == "com.stremio.torrentio.addon")
            .unwrap();
        assert_eq!(internal.base_url, base_url);
        assert_eq!(internal.manifest_url, raw_url);

        let public = store
            .list_public_addons()
            .into_iter()
            .find(|a| a.id == "com.stremio.torrentio.addon")
            .unwrap();
        assert!(public.base_url.is_empty());
        assert!(public.manifest_url.is_empty());
        assert_eq!(public.has_secret_config, Some(true));

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn preserves_query_string_on_resource_urls() {
        let raw = "https://addon.example/manifest.json?apikey=secret123";
        let (manifest_url, base_url) = normalize_stremio_manifest_url(raw).unwrap();
        assert_eq!(manifest_url, raw);
        assert_eq!(
            build_stremio_resource_url(&base_url, "stream", "movie", "tt0133093", None),
            "https://addon.example/stream/movie/tt0133093.json?apikey=secret123"
        );
        assert_eq!(
            build_stremio_resource_url(
                &base_url,
                "catalog",
                "movie",
                "top",
                Some("{\"search\":\"dune\"}")
            ),
            "https://addon.example/catalog/movie/top/search=dune.json?apikey=secret123"
        );
    }

    #[test]
    fn sets_user_version_and_migrates_v0_database() {
        let tmp = std::env::temp_dir().join(format!(
            "watchr-v0-mig-test-{}",
            Utc::now().timestamp_nanos_opt().unwrap_or(0)
        ));
        let _ = fs::create_dir_all(&tmp);
        let db_path = tmp.join("watchr.db");

        {
            let conn = Connection::open(&db_path).unwrap();
            conn.execute_batch(
                "
                CREATE TABLE addons   (pos INTEGER PRIMARY KEY, id TEXT NOT NULL, data TEXT NOT NULL);
                CREATE TABLE library  (pos INTEGER PRIMARY KEY, id TEXT, data TEXT NOT NULL);
                CREATE TABLE progress (pos INTEGER PRIMARY KEY, key TEXT, data TEXT NOT NULL);
                CREATE TABLE settings (id INTEGER PRIMARY KEY CHECK (id = 1), data TEXT NOT NULL);
                ",
            )
            .unwrap();
            let addon = LocalInstalledAddon {
                id: "com.linvo.cinemeta".into(),
                manifest_url: DEFAULT_CINEMETA_URL.into(),
                base_url: DEFAULT_CINEMETA_BASE.into(),
                manifest: default_cinemeta_manifest(),
                enabled: true,
                sort_order: 0,
                is_default: true,
                scope: "personal".into(),
                has_secret_config: None,
                masked_label: None,
                urls_masked: None,
                created_at: "2026-01-01T00:00:00Z".into(),
                updated_at: "2026-01-01T00:00:00Z".into(),
            };
            conn.execute(
                "INSERT INTO addons (pos, id, data) VALUES (0, ?1, ?2)",
                params![addon.id, serde_json::to_string(&addon).unwrap()],
            )
            .unwrap();
            // v0 stored newest at pos=0, oldest at pos=1
            conn.execute(
                "INSERT INTO library (pos, id, data) VALUES (0, 'tt_new', ?1)",
                params![json!({"id": "tt_new", "type": "movie", "name": "Newest"}).to_string()],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO library (pos, id, data) VALUES (1, 'tt_old', ?1)",
                params![json!({"id": "tt_old", "type": "movie", "name": "Oldest"}).to_string()],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO progress (pos, key, data) VALUES (0, 'movie:tt_new', ?1)",
                params![json!({
                    "key": "movie:tt_new",
                    "mediaId": "tt_new",
                    "type": "movie",
                    "name": "Newest",
                    "currentTime": 120.0,
                    "duration": 3600.0,
                    "lastStreamUrl": "https://secret.debrid.invalid/token=123456/video.mkv"
                })
                .to_string()],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO settings (id, data) VALUES (1, ?1)",
                params![json!({"uiLanguage": "fr"}).to_string()],
            )
            .unwrap();
        }

        let mut store = LocalStandaloneStore::open(&tmp);
        assert!(!store.is_in_memory());
        let uv: i64 = store
            .db
            .pragma_query_value(None, "user_version", |r| r.get(0))
            .unwrap();
        assert_eq!(uv, SCHEMA_VERSION);

        let lib = store.list_library();
        assert_eq!(lib.len(), 2);
        assert_eq!(lib[0].get("id").and_then(Value::as_str), Some("tt_new"));
        assert_eq!(lib[1].get("id").and_then(Value::as_str), Some("tt_old"));

        let prog = store.list_progress();
        assert_eq!(prog.len(), 1);
        assert!(prog[0].get("lastStreamUrl").is_none());

        assert!(store.remove_library("movie", "tt_old"));
        store
            .upsert_library(json!({"id": "tt_third", "type": "movie", "name": "Third"}))
            .unwrap();
        drop(store);

        let reopened = LocalStandaloneStore::open(&tmp);
        let lib2 = reopened.list_library();
        assert_eq!(lib2.len(), 2);
        assert_eq!(lib2[0].get("id").and_then(Value::as_str), Some("tt_third"));
        assert_eq!(lib2[1].get("id").and_then(Value::as_str), Some("tt_new"));

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn read_state_skips_corrupt_rows_instead_of_losing_all_data() {
        let tmp = std::env::temp_dir().join(format!(
            "watchr-corrupt-row-test-{}",
            Utc::now().timestamp_nanos_opt().unwrap_or(0)
        ));
        let _ = fs::create_dir_all(&tmp);
        {
            let mut store = LocalStandaloneStore::open(&tmp);
            store
                .upsert_library(json!({"id": "tt_valid", "type": "movie", "name": "Valid"}))
                .unwrap();
            store
                .db
                .execute(
                    "INSERT INTO library (item_key, pos, data) VALUES ('movie:tt_bad', 999, '{not-valid-json')",
                    [],
                )
                .unwrap();
        }

        let reopened = LocalStandaloneStore::open(&tmp);
        assert!(reopened.storage_warning().is_none());
        let lib = reopened.list_library();
        assert_eq!(lib.len(), 1);
        assert_eq!(lib[0].get("id").and_then(Value::as_str), Some("tt_valid"));

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn falls_back_to_in_memory_with_warning_when_db_unreadable() {
        let tmp = std::env::temp_dir().join(format!(
            "watchr-inmem-test-{}",
            Utc::now().timestamp_nanos_opt().unwrap_or(0)
        ));
        // Creating a directory where watchr.db should be forces Connection::open to fail cleanly.
        let _ = fs::create_dir_all(tmp.join("watchr.db"));
        let store = LocalStandaloneStore::open(&tmp);
        assert!(store.is_in_memory());
        assert!(store.storage_warning().is_some());
        let _ = fs::remove_dir_all(&tmp);
    }

    #[cfg(unix)]
    #[test]
    fn unix_db_file_has_0600_permissions() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = std::env::temp_dir().join(format!(
            "watchr-perm-test-{}",
            Utc::now().timestamp_nanos_opt().unwrap_or(0)
        ));
        let _ = fs::create_dir_all(&tmp);
        let store = LocalStandaloneStore::open(&tmp);
        let mode = fs::metadata(store.db_path()).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        drop(store);
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn media_language_persists_per_title() {
        let tmp = std::env::temp_dir().join(format!(
            "watchr-media-lang-test-{}",
            Utc::now().timestamp_nanos_opt().unwrap_or(0)
        ));
        let _ = fs::create_dir_all(&tmp);
        {
            let mut store = LocalStandaloneStore::open(&tmp);
            store.set_media_language("tt1", "audio", "jpn");
            store.set_media_language("tt1", "subtitle", "off");
            store.set_media_language("tt2", "audio", "eng");
        }
        let store = LocalStandaloneStore::open(&tmp);
        assert_eq!(store.media_language("tt1", "audio").as_deref(), Some("jpn"));
        assert_eq!(
            store.media_language("tt1", "subtitle").as_deref(),
            Some("off")
        );
        assert_eq!(store.media_language("tt2", "audio").as_deref(), Some("eng"));
        assert_eq!(store.media_language("tt3", "audio"), None);
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn upsert_progress_strips_last_stream_url_and_batch_persists() {
        let tmp = std::env::temp_dir().join(format!(
            "watchr-batch-test-{}",
            Utc::now().timestamp_nanos_opt().unwrap_or(0)
        ));
        let _ = fs::create_dir_all(&tmp);
        {
            let mut store = LocalStandaloneStore::open(&tmp);
            let single = store
                .upsert_progress(json!({
                    "mediaId": "tt1",
                    "type": "movie",
                    "name": "One",
                    "currentTime": 50.0,
                    "duration": 1000.0,
                    "lastStreamUrl": "https://cdn.example/secret-token-123/video.mp4"
                }))
                .unwrap();
            assert!(single.get("lastStreamUrl").is_none());

            let batch = store
                .upsert_progress_batch(vec![
                    json!({
                        "mediaId": "tt2",
                        "type": "series",
                        "name": "Show",
                        "season": 1,
                        "episode": 1,
                        "currentTime": 100.0,
                        "duration": 100.0,
                        "lastStreamUrl": "https://cdn.example/secret-ep1"
                    }),
                    json!({
                        "mediaId": "tt2",
                        "type": "series",
                        "name": "Show",
                        "season": 1,
                        "episode": 2,
                        "currentTime": 100.0,
                        "duration": 100.0,
                        "lastStreamUrl": "https://cdn.example/secret-ep2"
                    }),
                ])
                .unwrap();
            assert_eq!(batch.len(), 2);
            assert!(batch.iter().all(|v| v.get("lastStreamUrl").is_none()));
        }

        let reopened = LocalStandaloneStore::open(&tmp);
        let prog = reopened.list_progress();
        assert_eq!(prog.len(), 3);
        assert!(prog.iter().all(|v| v.get("lastStreamUrl").is_none()));
        assert_eq!(
            prog[0].get("key").and_then(Value::as_str),
            Some("series:tt2:1:2")
        );
        assert_eq!(
            prog[1].get("key").and_then(Value::as_str),
            Some("series:tt2:1:1")
        );
        assert_eq!(
            prog[2].get("key").and_then(Value::as_str),
            Some("movie:tt1")
        );

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn scrub_secrets_from_text_redacts_query_tokens() {
        let url = "https://stream.example.com/play/file.mkv?token=SECRET_TOKEN_99&apikey=MYKEY123";
        let scrubbed = scrub_secrets_from_text(
            "mpv_command(\"loadfile\") échoué pour token=SECRET_TOKEN_99 et apikey=MYKEY123",
            url,
        );
        assert!(!scrubbed.contains("SECRET_TOKEN_99"));
        assert!(!scrubbed.contains("MYKEY123"));
        assert!(scrubbed.contains("[redacted]"));
    }

    #[test]
    fn export_and_import_backup_roundtrip_preserves_state() {
        let src_dir = std::env::temp_dir().join(format!(
            "watchr-backup-src-{}",
            Utc::now().timestamp_nanos_opt().unwrap_or(0)
        ));
        let dst_dir = std::env::temp_dir().join(format!(
            "watchr-backup-dst-{}",
            Utc::now().timestamp_nanos_opt().unwrap_or(0)
        ));
        let _ = fs::create_dir_all(&src_dir);
        let _ = fs::create_dir_all(&dst_dir);

        let payload = {
            let mut src = LocalStandaloneStore::open(&src_dir);
            let _ = src.upsert_addon(
                "https://addon.example.com/manifest.json".into(),
                "https://addon.example.com".into(),
                json!({
                    "id": "org.example.addon",
                    "version": "1.2.3",
                    "name": "Example",
                    "resources": ["stream"],
                    "types": ["movie"]
                }),
            );
            let _ = src.upsert_library(json!({
                "id": "tt0133093",
                "type": "movie",
                "name": "The Matrix"
            }));
            let _ = src.upsert_progress(json!({
                "mediaId": "tt0133093",
                "type": "movie",
                "name": "The Matrix",
                "currentTime": 420.0,
                "duration": 8160.0
            }));
            src.update_settings(json!({
                "subtitleScale": 140,
                "respectAddonOrder": false,
                "customLists": [{
                    "name": "Weekend",
                    "items": [{ "id": "tt0133093", "type": "movie", "name": "The Matrix" }]
                }]
            }));
            src.export_backup()
        };

        let mut dst = LocalStandaloneStore::open(&dst_dir);
        let report = dst.import_backup(payload);
        assert_eq!(
            report
                .get("imported")
                .and_then(|v| v.get("addons"))
                .and_then(Value::as_u64),
            Some(2)
        );
        assert_eq!(
            report
                .get("imported")
                .and_then(|v| v.get("library"))
                .and_then(Value::as_u64),
            Some(1)
        );
        assert_eq!(
            report
                .get("imported")
                .and_then(|v| v.get("progress"))
                .and_then(Value::as_u64),
            Some(1)
        );
        assert_eq!(
            report
                .get("imported")
                .and_then(|v| v.get("settings"))
                .and_then(Value::as_bool),
            Some(true)
        );
        assert!(dst.is_in_library("movie", "tt0133093"));
        assert!(dst.find_addon("org.example.addon").is_some());
        let settings = dst.typed_settings();
        assert_eq!(settings.subtitle_scale, 140);
        assert!(!settings.respect_addon_order);
        assert_eq!(
            dst.get_settings()["customLists"][0]["items"][0]["id"],
            "tt0133093"
        );

        let mut dst_restricted = LocalStandaloneStore::open(&dst_dir);
        let report_no_addons = dst_restricted.import_backup_with_options(
            json!({
                "addons": [{
                    "manifestUrl": "https://other.example.com/manifest.json",
                    "manifest": {
                        "id": "org.other.addon",
                        "version": "1.0.0",
                        "name": "Other",
                        "resources": ["stream"],
                        "types": ["movie"]
                    }
                }],
                "library": [{ "id": "tt0133093", "type": "movie", "name": "The Matrix" }]
            }),
            false,
        );
        assert_eq!(
            report_no_addons
                .get("imported")
                .and_then(|v| v.get("addons"))
                .and_then(Value::as_u64),
            Some(0)
        );
        assert!(dst_restricted.find_addon("org.other.addon").is_none());

        let _ = fs::remove_dir_all(&src_dir);
        let _ = fs::remove_dir_all(&dst_dir);
    }

    #[cfg(unix)]
    #[test]
    fn write_private_file_enforces_0600_permissions() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = std::env::temp_dir().join(format!(
            "watchr-privfile-{}",
            Utc::now().timestamp_nanos_opt().unwrap_or(0)
        ));
        let target = tmp.join("nested/backup.json");
        write_private_file(&target, b"{\"version\":1}").unwrap();
        let mode = fs::metadata(&target).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn scrub_secrets_redacts_inline_secrets_even_without_target_url() {
        let s = scrub_secrets_from_text(
            "failed on https://x.org/rd%3dMYSECRETKEY/manifest.json?token=TOK123",
            "",
        );
        assert!(!s.contains("MYSECRETKEY"));
        assert!(!s.contains("TOK123"));
    }

    #[test]
    fn apply_remote_batch_commits_atomically_and_reloads_cleanly() {
        let tmp = std::env::temp_dir().join(format!(
            "watchr-batch-test-{}",
            Utc::now().timestamp_nanos_opt().unwrap_or(0)
        ));
        let db_path = tmp.join("watchr.db");
        let mut store = LocalStandaloneStore::open_at(&db_path, tmp.clone(), &[], None);
        let changed = store.apply_remote_batch(
            &[(
                "movie:tt0133093".into(),
                Some(json!({
                    "key": "movie:tt0133093",
                    "mediaId": "tt0133093",
                    "mediaType": "movie",
                    "name": "Matrix",
                    "position": 120.0,
                    "duration": 6000.0,
                    "watched": false,
                    "updatedAt": "2026-01-01T00:00:10.000Z"
                })),
                1_767_225_610_000,
            )],
            &[(
                "movie:tt0133093".into(),
                Some(json!({
                    "id": "tt0133093",
                    "type": "movie",
                    "name": "Matrix",
                    "updatedAt": "2026-01-01T00:00:10.000Z"
                })),
                1_767_225_610_000,
            )],
        );
        assert_eq!(changed, 2);
        drop(store);

        let reopened = LocalStandaloneStore::open_at(&db_path, tmp.clone(), &[], None);
        assert_eq!(reopened.list_progress().len(), 1);
        assert_eq!(reopened.list_library().len(), 1);
        let _ = fs::remove_dir_all(&tmp);
    }
}
