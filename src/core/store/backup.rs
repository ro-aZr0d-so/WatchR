use super::manifest::{analyze_addon_mask, normalize_stremio_manifest_url};
use super::{LocalStandaloneStore, SERVER_SETTINGS_KEY};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use chrono::Utc;
use ring::aead::{Aad, LessSafeKey, Nonce, UnboundKey, CHACHA20_POLY1305, NONCE_LEN};
use ring::pbkdf2;
use ring::rand::{SecureRandom, SystemRandom};
use serde_json::{json, Value};
use std::num::NonZeroU32;

const BACKUP_ENC_VERSION: u64 = 1;
const BACKUP_KDF_ITERATIONS: u32 = 600_000;
const BACKUP_SALT_LEN: usize = 16;
const BACKUP_AAD: &[u8] = b"watchr-backup-v1";

const SECRET_SETTINGS_KEYS: &[&str] = &[
    SERVER_SETTINGS_KEY,
    "trakt",
    "traktAccessToken",
    "traktRefreshToken",
    "traktClientId",
    "traktClientSecret",
    "traktToken",
    "discordClientId",
];

pub(super) fn without_server_session(mut settings: Value) -> Value {
    if let Some(obj) = settings.as_object_mut() {
        obj.remove(SERVER_SETTINGS_KEY);
    }
    settings
}

fn without_secret_settings(mut settings: Value) -> Value {
    if let Some(obj) = settings.as_object_mut() {
        for &key in SECRET_SETTINGS_KEYS {
            obj.remove(key);
        }
    }
    settings
}

fn derive_backup_key(password: &str, salt: &[u8], iterations: u32) -> [u8; 32] {
    let mut key = [0u8; 32];
    let iter = NonZeroU32::new(iterations.max(10_000)).unwrap_or(NonZeroU32::MIN);
    pbkdf2::derive(
        pbkdf2::PBKDF2_HMAC_SHA256,
        iter,
        salt,
        password.as_bytes(),
        &mut key,
    );
    key
}

pub fn is_encrypted_backup(val: &Value) -> bool {
    val.get("watchrEncryptedBackup")
        .and_then(Value::as_u64)
        .is_some()
}

pub fn encrypt_backup_payload(payload: &Value, password: &str) -> Result<Value, String> {
    let pw = password.trim();
    if pw.is_empty() {
        return Err("Mot de passe de chiffrement vide.".into());
    }
    let plaintext = serde_json::to_vec(payload)
        .map_err(|e| format!("Sérialisation sauvegarde impossible : {e}"))?;
    let mut salt = [0u8; BACKUP_SALT_LEN];
    let mut nonce_bytes = [0u8; NONCE_LEN];
    let rng = SystemRandom::new();
    rng.fill(&mut salt)
        .map_err(|_| "Génération sel impossible.".to_string())?;
    rng.fill(&mut nonce_bytes)
        .map_err(|_| "Génération nonce impossible.".to_string())?;

    let derived = derive_backup_key(pw, &salt, BACKUP_KDF_ITERATIONS);
    let unbound = UnboundKey::new(&CHACHA20_POLY1305, &derived)
        .map_err(|_| "Initialisation chiffrement impossible.".to_string())?;
    let key = LessSafeKey::new(unbound);
    let mut buf = plaintext;
    key.seal_in_place_append_tag(
        Nonce::assume_unique_for_key(nonce_bytes),
        Aad::from(BACKUP_AAD),
        &mut buf,
    )
    .map_err(|_| "Chiffrement de la sauvegarde échoué.".to_string())?;

    Ok(json!({
        "watchrEncryptedBackup": BACKUP_ENC_VERSION,
        "kdf": "pbkdf2-sha256",
        "iterations": BACKUP_KDF_ITERATIONS,
        "salt": URL_SAFE_NO_PAD.encode(salt),
        "nonce": URL_SAFE_NO_PAD.encode(nonce_bytes),
        "ciphertext": URL_SAFE_NO_PAD.encode(buf),
    }))
}

pub fn decrypt_backup_payload(encrypted: &Value, password: &str) -> Result<Value, String> {
    let pw = password.trim();
    if pw.is_empty() {
        return Err("Cette sauvegarde est chiffrée : saisissez le mot de passe.".into());
    }
    let version = encrypted
        .get("watchrEncryptedBackup")
        .and_then(Value::as_u64)
        .ok_or_else(|| "Enveloppe de sauvegarde chiffrée invalide.".to_string())?;
    if version != BACKUP_ENC_VERSION {
        return Err(format!(
            "Version de sauvegarde chiffrée non supportée ({version})."
        ));
    }
    let iterations = encrypted
        .get("iterations")
        .and_then(Value::as_u64)
        .and_then(|n| u32::try_from(n).ok())
        .filter(|&n| (10_000..=5_000_000).contains(&n))
        .ok_or_else(|| "Paramètres KDF de sauvegarde invalides.".to_string())?;
    let salt = encrypted
        .get("salt")
        .and_then(Value::as_str)
        .ok_or_else(|| "Sel de sauvegarde manquant.".to_string())
        .and_then(|s| {
            URL_SAFE_NO_PAD
                .decode(s)
                .map_err(|_| "Sel invalide.".into())
        })?;
    let nonce_vec = encrypted
        .get("nonce")
        .and_then(Value::as_str)
        .ok_or_else(|| "Nonce de sauvegarde manquant.".to_string())
        .and_then(|s| {
            URL_SAFE_NO_PAD
                .decode(s)
                .map_err(|_| "Nonce invalide.".into())
        })?;
    let nonce_bytes: [u8; NONCE_LEN] = nonce_vec
        .try_into()
        .map_err(|_| "Taille de nonce invalide.".to_string())?;
    let mut ciphertext = encrypted
        .get("ciphertext")
        .and_then(Value::as_str)
        .ok_or_else(|| "Contenu chiffré manquant.".to_string())
        .and_then(|s| {
            URL_SAFE_NO_PAD
                .decode(s)
                .map_err(|_| "Contenu chiffré invalide.".into())
        })?;

    let derived = derive_backup_key(pw, &salt, iterations);
    let unbound = UnboundKey::new(&CHACHA20_POLY1305, &derived)
        .map_err(|_| "Initialisation déchiffrement impossible.".to_string())?;
    let key = LessSafeKey::new(unbound);
    let plaintext = key
        .open_in_place(
            Nonce::assume_unique_for_key(nonce_bytes),
            Aad::from(BACKUP_AAD),
            &mut ciphertext,
        )
        .map_err(|_| "Mot de passe incorrect ou sauvegarde corrompue.".to_string())?;
    serde_json::from_slice(plaintext).map_err(|e| format!("JSON déchiffré invalide : {e}"))
}

impl LocalStandaloneStore {
    #[cfg(test)]
    pub fn export_backup(&self) -> Value {
        self.export_backup_with_options(true)
    }

    pub fn export_backup_with_options(&self, include_secrets: bool) -> Value {
        let addons: Vec<_> = if include_secrets {
            self.state.addons.clone()
        } else {
            self.state
                .addons
                .iter()
                .filter(|a| {
                    let name = a
                        .manifest
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or(&a.id);
                    !analyze_addon_mask(&a.manifest_url, name).0
                })
                .cloned()
                .collect()
        };
        let settings = if include_secrets {
            without_server_session(self.get_settings())
        } else {
            without_secret_settings(self.get_settings())
        };
        json!({
            "version": 1,
            "exportedAt": Utc::now().to_rfc3339(),
            "addons": addons,
            "library": self.state.library,
            "progress": self.state.progress,
            "settings": settings
        })
    }

    #[cfg(test)]
    pub fn import_backup(&mut self, payload: Value) -> Value {
        self.import_backup_with_options(payload, true)
    }

    pub fn import_backup_with_options(&mut self, payload: Value, allow_addons: bool) -> Value {
        let mut imported_addons = 0usize;
        let mut imported_library = 0usize;
        let mut imported_progress = 0usize;
        let mut imported_settings = false;

        if allow_addons {
            if let Some(addons) = payload.get("addons").and_then(|v| v.as_array()) {
                for entry in addons {
                    let raw_manifest_url = entry
                        .get("manifestUrl")
                        .and_then(|v| v.as_str())
                        .unwrap_or("");
                    let Some(manifest) = entry.get("manifest").cloned() else {
                        continue;
                    };
                    if let Ok((manifest_url, base_url)) =
                        normalize_stremio_manifest_url(raw_manifest_url)
                    {
                        if self.upsert_addon(manifest_url, base_url, manifest).is_ok() {
                            imported_addons += 1;
                        }
                    }
                }
            }
        }

        if let Some(lib_items) = payload.get("library").and_then(|v| v.as_array()) {
            for item in lib_items {
                if self.upsert_library(item.clone()).is_ok() {
                    imported_library += 1;
                }
            }
        }

        if let Some(prog_items) = payload.get("progress").and_then(|v| v.as_array()) {
            let valid_items: Vec<Value> = prog_items
                .iter()
                .filter(|item| {
                    item.get("mediaId")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .is_some_and(|s| !s.is_empty())
                })
                .cloned()
                .collect();
            if let Ok(done) = self.upsert_progress_batch(valid_items) {
                imported_progress = done.len();
            }
        }

        if let Some(settings) = payload.get("settings").filter(|v| v.is_object()) {
            self.update_settings(without_server_session(settings.clone()));
            imported_settings = true;
        }

        json!({
            "imported": {
                "addons": imported_addons,
                "library": imported_library,
                "progress": imported_progress,
                "settings": imported_settings
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backup_encryption_roundtrip_and_wrong_password() {
        let payload = json!({"version": 1, "library": [{"id": "tt0133093"}]});
        let encrypted = encrypt_backup_payload(&payload, "s3cr3t-pass").unwrap();
        assert!(is_encrypted_backup(&encrypted));
        assert!(!is_encrypted_backup(&payload));

        let decrypted = decrypt_backup_payload(&encrypted, "s3cr3t-pass").unwrap();
        assert_eq!(decrypted, payload);
        assert!(decrypt_backup_payload(&encrypted, "wrong-pass").is_err());
        assert!(decrypt_backup_payload(&encrypted, "").is_err());
    }

    #[test]
    fn without_secret_settings_strips_trakt_and_server_session() {
        let settings = json!({
            "preferredQuality": "4K",
            "watchrServer": {"token": "abc"},
            "trakt": {"accessToken": "xyz"},
            "discordClientId": "12345"
        });
        let clean = without_secret_settings(settings);
        assert_eq!(
            clean.get("preferredQuality").and_then(Value::as_str),
            Some("4K")
        );
        assert!(clean.get("watchrServer").is_none());
        assert!(clean.get("trakt").is_none());
        assert!(clean.get("discordClientId").is_none());
    }
}
