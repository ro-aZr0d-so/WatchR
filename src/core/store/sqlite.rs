use super::manifest::{default_settings, LocalInstalledAddon, LocalStateFile};
use super::{library_item_key, progress_item_key};
use rusqlite::{params, Connection, OptionalExtension};
use serde::Serialize;
use serde_json::Value;
use std::fs;
use std::path::Path;

pub(super) const SCHEMA_VERSION: i64 = 1;

const SCHEMA_V1: &str = "
    CREATE TABLE IF NOT EXISTS addons   (id TEXT PRIMARY KEY, sort_order INTEGER NOT NULL, data TEXT NOT NULL);
    CREATE TABLE IF NOT EXISTS library  (item_key TEXT PRIMARY KEY, pos INTEGER NOT NULL, data TEXT NOT NULL);
    CREATE TABLE IF NOT EXISTS progress (key TEXT PRIMARY KEY, pos INTEGER NOT NULL, data TEXT NOT NULL);
    CREATE TABLE IF NOT EXISTS settings (id INTEGER PRIMARY KEY CHECK (id = 1), data TEXT NOT NULL);
    CREATE TABLE IF NOT EXISTS sync_tombstones (
        kind TEXT NOT NULL, item_key TEXT NOT NULL, deleted_at INTEGER NOT NULL, data TEXT NOT NULL,
        PRIMARY KEY (kind, item_key)
    );
    CREATE INDEX IF NOT EXISTS idx_addons_sort ON addons(sort_order);
    CREATE INDEX IF NOT EXISTS idx_library_pos ON library(pos);
    CREATE INDEX IF NOT EXISTS idx_progress_pos ON progress(pos);
    CREATE INDEX IF NOT EXISTS idx_tombstones_deleted ON sync_tombstones(deleted_at);
";

fn has_legacy_v0_addons_table(conn: &Connection) -> rusqlite::Result<bool> {
    let mut stmt = conn.prepare("PRAGMA table_info(addons)")?;
    let cols = stmt.query_map([], |r| r.get::<_, String>(1))?;
    for col in cols {
        if col? == "pos" {
            return Ok(true);
        }
    }
    Ok(false)
}

fn read_raw_list(conn: &Connection, sql: &str) -> rusqlite::Result<Vec<String>> {
    let mut stmt = conn.prepare(sql)?;
    let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
    rows.collect()
}

fn parse_tolerant_rows<T: serde::de::DeserializeOwned>(rows: Vec<String>, table: &str) -> Vec<T> {
    let mut out = Vec::with_capacity(rows.len());
    for raw in rows {
        match serde_json::from_str::<T>(&raw) {
            Ok(item) => out.push(item),
            Err(err) => {
                tracing::warn!(
                    target: "watchr::store",
                    table,
                    error = %err,
                    "Ligne SQLite corrompue ignorée"
                );
            }
        }
    }
    out
}

pub(super) fn init_and_migrate_db(conn: &Connection) -> rusqlite::Result<()> {
    conn.pragma_update(None, "journal_mode", "WAL")?;
    conn.pragma_update(None, "busy_timeout", 5000)?;
    let user_version: i64 = conn.pragma_query_value(None, "user_version", |r| r.get(0))?;

    if user_version == SCHEMA_VERSION {
        conn.execute_batch(SCHEMA_V1)?;
        let _ = conn.execute_batch("PRAGMA optimize;");
        return Ok(());
    }
    if user_version > SCHEMA_VERSION {
        return Err(rusqlite::Error::FromSqlConversionFailure(
            0,
            rusqlite::types::Type::Integer,
            format!("Version de schéma SQLite non supportée ({user_version} > {SCHEMA_VERSION})")
                .into(),
        ));
    }

    if has_legacy_v0_addons_table(conn)? {
        let old_addons: Vec<LocalInstalledAddon> = parse_tolerant_rows(
            read_raw_list(conn, "SELECT data FROM addons ORDER BY pos ASC")?,
            "addons(v0)",
        );
        let old_library: Vec<Value> = parse_tolerant_rows(
            read_raw_list(conn, "SELECT data FROM library ORDER BY pos ASC")?,
            "library(v0)",
        );
        let mut old_progress: Vec<Value> = parse_tolerant_rows(
            read_raw_list(conn, "SELECT data FROM progress ORDER BY pos ASC")?,
            "progress(v0)",
        );
        for item in &mut old_progress {
            if let Some(obj) = item.as_object_mut() {
                obj.remove("lastStreamUrl");
            }
        }

        let tx = conn.unchecked_transaction()?;
        tx.execute_batch(
            "DROP TABLE IF EXISTS addons; DROP TABLE IF EXISTS library; DROP TABLE IF EXISTS progress;",
        )?;
        tx.execute_batch(SCHEMA_V1)?;

        for addon in &old_addons {
            tx.execute(
                "INSERT INTO addons (id, sort_order, data) VALUES (?1, ?2, ?3)
                 ON CONFLICT(id) DO UPDATE SET sort_order = excluded.sort_order, data = excluded.data",
                params![addon.id, addon.sort_order, to_json(addon)?],
            )?;
        }
        // v0 stored newest at pos=0; assign ascending pos so ORDER BY pos DESC keeps newest first.
        for (idx, item) in old_library.iter().rev().enumerate() {
            if let Some(item_key) = library_item_key(item) {
                tx.execute(
                    "INSERT INTO library (item_key, pos, data) VALUES (?1, ?2, ?3)
                     ON CONFLICT(item_key) DO UPDATE SET pos = excluded.pos, data = excluded.data",
                    params![item_key, (idx + 1) as i64, to_json(item)?],
                )?;
            }
        }
        for (idx, item) in old_progress.iter().rev().enumerate() {
            if let Some(key) = progress_item_key(item) {
                tx.execute(
                    "INSERT INTO progress (key, pos, data) VALUES (?1, ?2, ?3)
                     ON CONFLICT(key) DO UPDATE SET pos = excluded.pos, data = excluded.data",
                    params![key, (idx + 1) as i64, to_json(item)?],
                )?;
            }
        }
        tx.pragma_update(None, "user_version", SCHEMA_VERSION)?;
        tx.commit()?;
    } else {
        conn.execute_batch(SCHEMA_V1)?;
        conn.pragma_update(None, "user_version", SCHEMA_VERSION)?;
    }
    let _ = conn.execute_batch("PRAGMA optimize;");

    Ok(())
}

pub fn write_private_file(path: &Path, bytes: &[u8]) -> Result<(), String> {
    crate::platform::permissions::write_private_file(path, bytes)
}

pub(super) fn restrict_db_permissions(db_path: &Path) {
    crate::platform::permissions::restrict_db_permissions(db_path);
}

pub(super) fn open_db(db_path: &Path) -> (Connection, Option<String>) {
    if let Some(parent) = db_path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    match Connection::open(db_path).and_then(|conn| {
        init_and_migrate_db(&conn)?;
        Ok(conn)
    }) {
        Ok(conn) => {
            restrict_db_permissions(db_path);
            (conn, None)
        }
        Err(err) => {
            // Never overwrite an unreadable DB: run in memory and leave the file untouched.
            tracing::error!(
                target: "watchr::store",
                path = %db_path.display(),
                error = %err,
                "Base SQLite illisible, bascule en mode mémoire temporaire"
            );
            eprintln!(
                "[watchr] base SQLite illisible ({}): {err} — données non sauvegardées pour cette session",
                db_path.display()
            );
            let mem = Connection::open_in_memory()
                .and_then(|conn| {
                    init_and_migrate_db(&conn)?;
                    Ok(conn)
                })
                .expect("SQLite en mémoire indisponible");
            let warning = format!(
                "Base SQLite indisponible ({}) — mode mémoire temporaire : vos modifications ne seront pas sauvegardées.",
                db_path.display()
            );
            (mem, Some(warning))
        }
    }
}

pub(super) fn to_json<T: Serialize>(value: &T) -> rusqlite::Result<String> {
    serde_json::to_string(value).map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))
}

pub(super) fn read_state(conn: &Connection) -> rusqlite::Result<Option<LocalStateFile>> {
    let settings_raw = conn
        .query_row("SELECT data FROM settings WHERE id = 1", [], |r| {
            r.get::<_, String>(0)
        })
        .optional()?;
    let raw_addons = read_raw_list(
        conn,
        "SELECT data FROM addons ORDER BY sort_order ASC, id ASC",
    )?;
    let raw_library = read_raw_list(conn, "SELECT data FROM library ORDER BY pos DESC")?;
    let raw_progress = read_raw_list(conn, "SELECT data FROM progress ORDER BY pos DESC")?;

    if settings_raw.is_none()
        && raw_addons.is_empty()
        && raw_library.is_empty()
        && raw_progress.is_empty()
    {
        return Ok(None);
    }

    let settings = match settings_raw {
        Some(raw) => match serde_json::from_str::<Value>(&raw) {
            Ok(v) => v,
            Err(err) => {
                tracing::warn!(
                    target: "watchr::store",
                    table = "settings",
                    error = %err,
                    "Réglages SQLite corrompus, réinitialisation aux valeurs par défaut"
                );
                default_settings()
            }
        },
        None => default_settings(),
    };

    Ok(Some(LocalStateFile {
        addons: parse_tolerant_rows(raw_addons, "addons"),
        library: parse_tolerant_rows(raw_library, "library"),
        progress: parse_tolerant_rows(raw_progress, "progress"),
        settings,
    }))
}

pub(super) fn write_full_state(conn: &Connection, state: &LocalStateFile) -> rusqlite::Result<()> {
    let tx = conn.unchecked_transaction()?;
    tx.execute_batch("DELETE FROM addons; DELETE FROM library; DELETE FROM progress;")?;
    for addon in &state.addons {
        tx.execute(
            "INSERT INTO addons (id, sort_order, data) VALUES (?1, ?2, ?3)
             ON CONFLICT(id) DO UPDATE SET sort_order = excluded.sort_order, data = excluded.data",
            params![addon.id, addon.sort_order, to_json(addon)?],
        )?;
    }
    for (idx, item) in state.library.iter().rev().enumerate() {
        if let Some(item_key) = library_item_key(item) {
            tx.execute(
                "INSERT INTO library (item_key, pos, data) VALUES (?1, ?2, ?3)
                 ON CONFLICT(item_key) DO UPDATE SET pos = excluded.pos, data = excluded.data",
                params![item_key, (idx + 1) as i64, to_json(item)?],
            )?;
        }
    }
    for (idx, item) in state.progress.iter().rev().enumerate() {
        if let Some(key) = progress_item_key(item) {
            tx.execute(
                "INSERT INTO progress (key, pos, data) VALUES (?1, ?2, ?3)
                 ON CONFLICT(key) DO UPDATE SET pos = excluded.pos, data = excluded.data",
                params![key, (idx + 1) as i64, to_json(item)?],
            )?;
        }
    }
    tx.execute(
        "INSERT INTO settings (id, data) VALUES (1, ?1) ON CONFLICT(id) DO UPDATE SET data = excluded.data",
        params![to_json(&state.settings)?],
    )?;
    tx.commit()
}

pub(super) fn next_table_pos(conn: &Connection, table: &str) -> i64 {
    conn.query_row(
        &format!("SELECT COALESCE(MAX(pos), 0) + 1 FROM {table}"),
        [],
        |r| r.get::<_, i64>(0),
    )
    .unwrap_or(1)
}

pub(super) fn read_legacy_json(path: &Path) -> Option<LocalStateFile> {
    let raw = fs::read_to_string(path).ok()?;
    match serde_json::from_str::<LocalStateFile>(&raw) {
        Ok(state) => Some(state),
        Err(err) => {
            eprintln!(
                "[watchr] ancien fichier JSON ignoré ({}): {err}",
                path.display()
            );
            None
        }
    }
}
