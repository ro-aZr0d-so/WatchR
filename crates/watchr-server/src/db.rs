use std::path::Path;
use std::str::FromStr;
use std::time::Duration;

use sqlx::SqlitePool;
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous};

/// Opens (or creates) the database in WAL mode and applies pending migrations.
pub async fn connect(path: &Path) -> Result<SqlitePool, sqlx::Error> {
    let opts = SqliteConnectOptions::new()
        .filename(path)
        .create_if_missing(true)
        .journal_mode(SqliteJournalMode::Wal)
        .synchronous(SqliteSynchronous::Normal)
        .foreign_keys(true)
        .busy_timeout(Duration::from_secs(5));
    let pool = SqlitePoolOptions::new()
        .max_connections(4)
        .connect_with(opts)
        .await?;
    restrict_permissions(path);
    migrate(&pool).await?;
    restrict_permissions(path);
    Ok(pool)
}

/// Single-connection in-memory database, for tests.
pub async fn connect_in_memory() -> Result<SqlitePool, sqlx::Error> {
    let opts = SqliteConnectOptions::from_str("sqlite::memory:")?.foreign_keys(true);
    // Every connection to :memory: is a distinct database: keep exactly one alive.
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .min_connections(1)
        .idle_timeout(None)
        .max_lifetime(None)
        .connect_with(opts)
        .await?;
    migrate(&pool).await?;
    Ok(pool)
}

async fn migrate(pool: &SqlitePool) -> Result<(), sqlx::Error> {
    sqlx::migrate!("./migrations").run(pool).await?;
    Ok(())
}

const BACKUP_PREFIX: &str = "watchr-server-";

/// Writes a consistent snapshot of the live database into `dir`, then keeps the newest `keep`.
pub async fn backup(
    pool: &SqlitePool,
    dir: &Path,
    keep: usize,
) -> Result<std::path::PathBuf, String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("backup dir {}: {e}", dir.display()))?;
    // Fixed-width millisecond stamps sort like dates.
    let target = dir.join(format!("{BACKUP_PREFIX}{:013}.db", crate::util::now_ms()));
    let target_str = target.to_str().ok_or("backup path is not valid UTF-8")?;
    sqlx::query("VACUUM INTO ?1")
        .bind(target_str)
        .execute(pool)
        .await
        .map_err(|e| format!("snapshot failed: {e}"))?;
    restrict_permissions(&target);
    prune_backups(dir, keep);
    Ok(target)
}

fn prune_backups(dir: &Path, keep: usize) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut snapshots: Vec<_> = entries
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with(BACKUP_PREFIX) && n.ends_with(".db"))
        })
        .collect();
    snapshots.sort();
    let excess = snapshots.len().saturating_sub(keep);
    for old in &snapshots[..excess] {
        if let Err(err) = std::fs::remove_file(old) {
            tracing::warn!(path = %old.display(), error = %err, "could not delete old backup");
        }
    }
}

fn restrict_permissions(path: &Path) {
    #[cfg(unix)]
    {
        use std::ffi::OsString;
        use std::os::unix::fs::PermissionsExt;

        let mut targets = vec![path.to_path_buf()];
        for suffix in ["-wal", "-shm"] {
            let mut os: OsString = path.as_os_str().to_os_string();
            os.push(suffix);
            targets.push(os.into());
        }
        for target in targets {
            match std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o600)) {
                Ok(()) => {}
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                Err(err) => {
                    tracing::warn!(path = %target.display(), error = %err, "could not restrict database permissions to 0600");
                }
            }
        }
    }
    #[cfg(not(unix))]
    let _ = path;
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[tokio::test]
    async fn backup_snapshots_the_database_and_keeps_the_newest() {
        let dir = std::env::temp_dir().join(format!("watchr-backup-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let pool = connect(&dir.join("live.db")).await.unwrap();
        let backups = dir.join("backups");
        for _ in 0..3 {
            backup(&pool, &backups, 2).await.unwrap();
            tokio::time::sleep(std::time::Duration::from_millis(2)).await;
        }
        let names: Vec<_> = std::fs::read_dir(&backups)
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect();
        assert_eq!(names.len(), 2);
        let copy = connect(&names[0]).await.unwrap();
        let users: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM users")
            .fetch_one(&copy)
            .await
            .unwrap();
        assert_eq!(users, 0);
        std::fs::remove_dir_all(dir).unwrap();
    }
    use std::os::unix::fs::PermissionsExt;

    #[tokio::test]
    async fn database_and_wal_files_are_restricted_to_0600() {
        let dir = std::env::temp_dir().join(format!(
            "watchr-db-perm-test-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let db_path = dir.join("test.db");

        let pool = connect(&db_path).await.unwrap();
        for suffix in ["", "-wal", "-shm"] {
            let mut p = db_path.as_os_str().to_os_string();
            p.push(suffix);
            let path = std::path::PathBuf::from(p);
            if path.exists() {
                let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
                assert_eq!(mode, 0o600, "unexpected mode for {}", path.display());
            }
        }
        assert!(db_path.exists());
        drop(pool);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
