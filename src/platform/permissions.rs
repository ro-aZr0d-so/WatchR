use std::fs;
use std::path::{Path, PathBuf};

pub fn write_private_file(path: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("Impossible de créer le dossier parent : {e}"))?;
        }
    }
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(path)
            .map_err(|e| format!("Impossible d'ouvrir le fichier : {e}"))?;
        file.write_all(bytes)
            .map_err(|e| format!("Impossible d'écrire le fichier : {e}"))?;
        file.sync_all()
            .map_err(|e| format!("Impossible de synchroniser le fichier : {e}"))?;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))
            .map_err(|e| format!("Impossible de restreindre les permissions : {e}"))?;
        Ok(())
    }
    #[cfg(target_os = "windows")]
    {
        fs::write(path, bytes).map_err(|e| format!("Impossible d'écrire le fichier : {e}"))?;
        super::windows::restrict_file_acl(path);
        Ok(())
    }
    #[cfg(not(any(unix, target_os = "windows")))]
    {
        fs::write(path, bytes).map_err(|e| format!("Impossible d'écrire le fichier : {e}"))
    }
}

pub fn restrict_private_file(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Err(err) = fs::set_permissions(path, fs::Permissions::from_mode(0o600)) {
            tracing::warn!(
                target: "watchr::store",
                path = %path.display(),
                error = %err,
                "Impossible de restreindre les permissions à 0600"
            );
        }
    }
    #[cfg(target_os = "windows")]
    {
        super::windows::restrict_file_acl(path);
    }
    #[cfg(not(any(unix, target_os = "windows")))]
    {
        let _ = path;
    }
}

pub fn restrict_db_permissions(db_path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let wal = PathBuf::from(format!("{}-wal", db_path.display()));
        let shm = PathBuf::from(format!("{}-shm", db_path.display()));
        for path in [db_path, wal.as_path(), shm.as_path()] {
            if path.exists() {
                if let Err(err) = fs::set_permissions(path, fs::Permissions::from_mode(0o600)) {
                    tracing::warn!(
                        target: "watchr::store",
                        path = %path.display(),
                        error = %err,
                        "Impossible de restreindre les permissions SQLite à 0600"
                    );
                }
            }
        }
    }
    #[cfg(target_os = "windows")]
    {
        let wal = PathBuf::from(format!("{}-wal", db_path.display()));
        let shm = PathBuf::from(format!("{}-shm", db_path.display()));
        for path in [db_path, wal.as_path(), shm.as_path()] {
            if path.exists() {
                super::windows::restrict_file_acl(path);
            }
        }
    }
    #[cfg(not(any(unix, target_os = "windows")))]
    {
        let _ = db_path;
    }
}
