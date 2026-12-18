//! Authenticated encryption at rest for user secrets (e.g. AIOStreams credentials).

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use ring::aead::{Aad, CHACHA20_POLY1305, LessSafeKey, NONCE_LEN, Nonce, UnboundKey};
use ring::hkdf::{HKDF_SHA256, Salt};

use crate::error::{AppError, AppResult};
use crate::util::random_bytes;

const PREFIX: &str = "enc:v1:";
const CONTEXT: &[u8] = b"watchr-aiostreams-v1";

#[derive(Clone)]
pub struct DataKey([u8; 32]);

impl DataKey {
    /// Derives a 256-bit AEAD key from `WATCHR_DATA_KEY` (or `jwt_secret` as fallback).
    pub fn derive(secret: &str) -> Result<Self, String> {
        let salt = Salt::new(HKDF_SHA256, b"watchr-server-data-key-salt");
        let prk = salt.extract(secret.as_bytes());
        let okm = prk
            .expand(&[CONTEXT], HKDF_SHA256)
            .map_err(|_| "HKDF expand failed".to_string())?;
        let mut key = [0u8; 32];
        okm.fill(&mut key)
            .map_err(|_| "HKDF fill failed".to_string())?;
        Ok(Self(key))
    }

    pub fn seal(&self, plaintext: &str) -> AppResult<String> {
        let nonce_bytes: [u8; NONCE_LEN] = random_bytes().map_err(|_| AppError::Internal)?;
        let unbound =
            UnboundKey::new(&CHACHA20_POLY1305, &self.0).map_err(|_| AppError::Internal)?;
        let key = LessSafeKey::new(unbound);
        let mut buf = plaintext.as_bytes().to_vec();
        key.seal_in_place_append_tag(
            Nonce::assume_unique_for_key(nonce_bytes),
            Aad::from(CONTEXT),
            &mut buf,
        )
        .map_err(|_| AppError::Internal)?;
        let mut combined = Vec::with_capacity(NONCE_LEN + buf.len());
        combined.extend_from_slice(&nonce_bytes);
        combined.extend_from_slice(&buf);
        Ok(format!("{PREFIX}{}", URL_SAFE_NO_PAD.encode(combined)))
    }

    /// Decrypts a sealed value. Legacy plaintext rows (without `enc:v1:`) are returned as-is
    /// so existing databases remain readable during rollout.
    pub fn open(&self, stored: &str) -> AppResult<(String, bool)> {
        let Some(encoded) = stored.strip_prefix(PREFIX) else {
            return Ok((stored.to_string(), true));
        };
        let mut bytes = URL_SAFE_NO_PAD
            .decode(encoded)
            .map_err(|_| AppError::Internal)?;
        if bytes.len() < NONCE_LEN {
            return Err(AppError::Internal);
        }
        let (nonce_slice, ciphertext) = bytes.split_at_mut(NONCE_LEN);
        let nonce_bytes: [u8; NONCE_LEN] =
            nonce_slice.try_into().map_err(|_| AppError::Internal)?;
        let unbound =
            UnboundKey::new(&CHACHA20_POLY1305, &self.0).map_err(|_| AppError::Internal)?;
        let key = LessSafeKey::new(unbound);
        let plaintext = key
            .open_in_place(
                Nonce::assume_unique_for_key(nonce_bytes),
                Aad::from(CONTEXT),
                ciphertext,
            )
            .map_err(|_| AppError::Internal)?;
        let s = String::from_utf8(plaintext.to_vec()).map_err(|_| AppError::Internal)?;
        Ok((s, false))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seal_and_open_roundtrip_and_rejects_tampering() {
        let key = DataKey::derive("super-secret-master-key-at-least-32-bytes").unwrap();
        let sealed = key.seal("my-aiostreams-password").unwrap();
        assert!(sealed.starts_with(PREFIX));
        assert!(!sealed.contains("my-aiostreams-password"));

        let (plain, legacy) = key.open(&sealed).unwrap();
        assert_eq!(plain, "my-aiostreams-password");
        assert!(!legacy);

        let mut corrupted = sealed.clone();
        corrupted.pop();
        corrupted.push(if sealed.ends_with('A') { 'B' } else { 'A' });
        assert!(key.open(&corrupted).is_err());

        let (legacy_plain, is_legacy) = key.open("plaintext-legacy").unwrap();
        assert_eq!(legacy_plain, "plaintext-legacy");
        assert!(is_legacy);
    }
}
