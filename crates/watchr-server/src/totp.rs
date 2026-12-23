//! RFC 6238 time-based one-time codes (SHA-1, 6 digits, 30 s), as authenticator apps expect.

use ring::hmac;

const STEP_SECS: u64 = 30;
const DIGITS: u32 = 6;
const BASE32: &[u8; 32] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";

pub fn base32_encode(bytes: &[u8]) -> String {
    let mut out = String::new();
    for chunk in bytes.chunks(5) {
        let mut buf = [0u8; 5];
        buf[..chunk.len()].copy_from_slice(chunk);
        let bits = u64::from_be_bytes([0, 0, 0, buf[0], buf[1], buf[2], buf[3], buf[4]]);
        let chars = (chunk.len() * 8).div_ceil(5);
        for i in 0..chars {
            out.push(BASE32[((bits >> (35 - i * 5)) & 31) as usize] as char);
        }
    }
    out
}

pub fn base32_decode(text: &str) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let (mut acc, mut nbits) = (0u32, 0u32);
    for c in text.bytes().filter(|c| *c != b'=' && *c != b' ') {
        let v = BASE32.iter().position(|b| *b == c.to_ascii_uppercase())? as u32;
        acc = (acc << 5) | v;
        nbits += 5;
        if nbits >= 8 {
            nbits -= 8;
            out.push((acc >> nbits) as u8);
            acc &= (1 << nbits) - 1;
        }
    }
    Some(out)
}

pub fn code_at(secret: &[u8], step: u64) -> u32 {
    let key = hmac::Key::new(hmac::HMAC_SHA1_FOR_LEGACY_USE_ONLY, secret);
    let mac = hmac::sign(&key, &step.to_be_bytes());
    let d = mac.as_ref();
    let offset = (d[d.len() - 1] & 0x0f) as usize;
    let bin = u32::from_be_bytes([
        d[offset] & 0x7f,
        d[offset + 1],
        d[offset + 2],
        d[offset + 3],
    ]);
    bin % 10u32.pow(DIGITS)
}

/// Step of a valid `code` at `now_secs` (one step of clock drift either way), never one
/// at or before `last_step` so a code cannot be replayed.
pub fn verify(secret: &[u8], code: &str, now_secs: u64, last_step: u64) -> Option<u64> {
    let code = code.trim();
    if code.len() != DIGITS as usize || !code.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let now = now_secs / STEP_SECS;
    [now.saturating_sub(1), now, now + 1]
        .into_iter()
        .filter(|step| *step > last_step)
        .find(|step| crate::util::ct_eq(&format!("{:06}", code_at(secret, *step)), code))
}

pub fn otpauth_uri(username: &str, secret_b32: &str) -> String {
    let label: String = username
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        .collect();
    format!("otpauth://totp/WatchR:{label}?secret={secret_b32}&issuer=WatchR&digits=6&period=30")
}

#[cfg(test)]
mod tests {
    use super::*;

    // RFC 6238 appendix B, SHA-1 seed, truncated to 6 digits.
    const SEED: &[u8] = b"12345678901234567890";

    #[test]
    fn matches_rfc_6238_vectors() {
        assert_eq!(code_at(SEED, 59 / 30), 287_082);
        assert_eq!(code_at(SEED, 1_111_111_109 / 30), 81_804);
        assert_eq!(code_at(SEED, 2_000_000_000 / 30), 279_037);
    }

    #[test]
    fn base32_round_trips() {
        assert_eq!(base32_encode(b"foobar"), "MZXW6YTBOI");
        assert_eq!(base32_decode("mzxw6ytboi").unwrap(), b"foobar");
        let bytes: Vec<u8> = (0..20).collect();
        assert_eq!(base32_decode(&base32_encode(&bytes)).unwrap(), bytes);
        assert!(base32_decode("not-base32!").is_none());
    }

    #[test]
    fn accepts_adjacent_steps_and_refuses_replays() {
        let now = 1_111_111_109;
        let step = now / 30;
        assert_eq!(verify(SEED, "081804", now, 0), Some(step));
        assert_eq!(verify(SEED, "081804", now + 30, 0), Some(step));
        assert_eq!(verify(SEED, "081804", now + 90, 0), None);
        assert_eq!(verify(SEED, "081804", now, step), None);
        assert_eq!(verify(SEED, "81804", now, 0), None);
        assert_eq!(verify(SEED, "abcdef", now, 0), None);
    }
}
