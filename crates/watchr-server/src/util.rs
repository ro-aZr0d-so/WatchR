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

/// `XXXX-XXXX-XXXX-XXXX` (80 bits).
pub fn invite_code() -> Result<String, getrandom::Error> {
    let bytes = random_bytes::<16>()?;
    let chars: Vec<char> = bytes
        .iter()
        .map(|b| CODE_ALPHABET[usize::from(b & 31)] as char)
        .collect();
    Ok(chars
        .chunks(4)
        .map(|c| c.iter().collect::<String>())
        .collect::<Vec<_>>()
        .join("-"))
}

/// Six-character watch party code (30 bits).
pub fn room_code() -> Result<String, getrandom::Error> {
    Ok(random_bytes::<6>()?
        .iter()
        .map(|b| CODE_ALPHABET[usize::from(b & 31)] as char)
        .collect())
}

/// Four-digit discriminator of a friend code, 1000–9999.
pub fn friend_tag() -> Result<u32, getrandom::Error> {
    Ok(1000 + u32::from_le_bytes(random_bytes::<4>()?) % 9000)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes_have_the_expected_shape() {
        let code = invite_code().unwrap();
        assert_eq!(code.len(), 19);
        assert!(
            code.split('-')
                .all(|part| part.len() == 4 && part.bytes().all(|b| CODE_ALPHABET.contains(&b)))
        );
        assert_ne!(code, invite_code().unwrap());
        assert_eq!(room_code().unwrap().len(), 6);
        assert!((1000..=9999).contains(&friend_tag().unwrap()));
        assert_eq!(hex(&[0, 15, 255]), "000fff");
    }
}
