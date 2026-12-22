use std::time::{SystemTime, UNIX_EPOCH};

/// Unambiguous alphabet (no 0/O, 1/I). 32 symbols, so `byte & 31` is unbiased.
const CODE_ALPHABET: &[u8; 32] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";

pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

pub fn random_bytes<const N: usize>() -> Result<[u8; N], getrandom::Error> {
    let mut buf = [0u8; N];
    getrandom::fill(&mut buf)?;
    Ok(buf)
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Constant-time string comparison via SHA-256 digests so neither content nor length leaks.
pub fn ct_eq(a: &str, b: &str) -> bool {
    use sha2::{Digest, Sha256};
    let da = Sha256::digest(a.as_bytes());
    let db = Sha256::digest(b.as_bytes());
    let mut diff = 0u8;
    for (x, y) in da.iter().zip(db.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// Six-character watch party code (30 bits).
pub fn room_code() -> Result<String, getrandom::Error> {
    Ok(random_bytes::<6>()?
        .iter()
        .map(|b| CODE_ALPHABET[usize::from(b & 31)] as char)
        .collect())
}

/// Friend code `WR-XXXXX` (25 bits).
pub fn friend_code() -> Result<String, getrandom::Error> {
    let chars: String = random_bytes::<5>()?
        .iter()
        .map(|b| CODE_ALPHABET[usize::from(b & 31)] as char)
        .collect();
    Ok(format!("WR-{chars}"))
}

/// Accepts `WR-XXXXX`, `XXXXX` or a former `Pseudo#1234`, any case.
pub fn normalize_friend_code(raw: &str) -> String {
    let code = raw.trim();
    let bare = code.len() == 5 && code.bytes().all(|b| b.is_ascii_alphanumeric());
    if bare {
        format!("WR-{code}")
    } else {
        code.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes_have_the_expected_shape() {
        let code = room_code().unwrap();
        assert_eq!(code.len(), 6);
        assert!(code.bytes().all(|b| CODE_ALPHABET.contains(&b)));
        assert_ne!(code, room_code().unwrap());
        let code = friend_code().unwrap();
        assert!(code.starts_with("WR-") && code.len() == 8);
        assert_eq!(normalize_friend_code(" 4k9p2 "), "WR-4k9p2");
        assert_eq!(normalize_friend_code("Neo#1234"), "Neo#1234");
        assert_eq!(hex(&[0, 15, 255]), "000fff");
    }
}
