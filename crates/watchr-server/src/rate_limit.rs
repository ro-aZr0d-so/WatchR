use std::collections::HashMap;
use std::hash::Hash;
use std::net::{IpAddr, SocketAddr};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use axum::extract::ConnectInfo;
use axum::http::{Extensions, HeaderMap};

use crate::error::{AppError, AppResult};

const WINDOW: Duration = Duration::from_secs(60);

/// Fixed-window attempt counter per key (client IP, or username for logins).
/// shortcut: in-memory and per-process, fine for one self-hosted instance; move to a shared store if the server is ever replicated.
pub struct RateLimiter<K = IpAddr> {
    per_window: u32,
    hits: Mutex<HashMap<K, (Instant, u32)>>,
}

impl<K: Hash + Eq> RateLimiter<K> {
    pub fn new(per_window: u32) -> Self {
        Self {
            per_window,
            hits: Mutex::new(HashMap::new()),
        }
    }

    pub fn check(&self, key: Option<K>) -> AppResult<()> {
        let Some(key) = key else { return Ok(()) };
        let now = Instant::now();
        let mut hits = self.hits.lock().unwrap_or_else(|p| p.into_inner());
        if hits.len() > 10_000 {
            hits.retain(|_, (start, _)| now.duration_since(*start) < WINDOW);
        }
        let entry = hits.entry(key).or_insert((now, 0));
        if now.duration_since(entry.0) >= WINDOW {
            *entry = (now, 0);
        }
        entry.1 += 1;
        if entry.1 > self.per_window {
            Err(AppError::TooManyRequests)
        } else {
            Ok(())
        }
    }
}

/// Peer address, or the last `X-Forwarded-For` hop when the proxy is trusted:
/// the proxy appends the address it saw, while earlier hops come from the client
/// and can be forged.
pub fn client_ip(ext: &Extensions, headers: &HeaderMap, trust_proxy: bool) -> Option<IpAddr> {
    let peer = ext.get::<ConnectInfo<SocketAddr>>().map(|ci| ci.0.ip());
    if trust_proxy && peer.is_none_or(|ip| ip.is_loopback()) {
        let forwarded = headers
            .get_all("x-forwarded-for")
            .iter()
            .filter_map(|v| v.to_str().ok())
            .flat_map(|v| v.split(','))
            .next_back()
            .and_then(|v| v.trim().parse().ok());
        if forwarded.is_some() {
            return forwarded;
        }
    }
    peer
}

/// Rate-limiting key: uses `client_ip` (including trusted `X-Forwarded-For`), falling back
/// to `Tailscale-User-Login` when behind a trusted loopback proxy such as `tailscale serve`.
pub fn client_rate_key(ext: &Extensions, headers: &HeaderMap, trust_proxy: bool) -> Option<String> {
    let peer = ext.get::<ConnectInfo<SocketAddr>>().map(|ci| ci.0.ip());
    if trust_proxy && peer.is_none_or(|ip| ip.is_loopback()) {
        let forwarded = headers
            .get_all("x-forwarded-for")
            .iter()
            .filter_map(|v| v.to_str().ok())
            .flat_map(|v| v.split(','))
            .next_back()
            .and_then(|v| v.trim().parse::<IpAddr>().ok());
        if let Some(ip) = forwarded {
            return Some(format!("ip:{ip}"));
        }
        if let Some(ts_user) = headers
            .get("tailscale-user-login")
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return Some(format!("ts:{}", ts_user.to_ascii_lowercase()));
        }
    }
    peer.map(|ip| format!("ip:{ip}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocks_after_the_quota_per_ip() {
        let limiter: RateLimiter = RateLimiter::new(2);
        let a: IpAddr = "10.0.0.1".parse().unwrap();
        let b: IpAddr = "10.0.0.2".parse().unwrap();
        assert!(limiter.check(Some(a)).is_ok());
        assert!(limiter.check(Some(a)).is_ok());
        assert!(matches!(
            limiter.check(Some(a)),
            Err(AppError::TooManyRequests)
        ));
        assert!(limiter.check(Some(b)).is_ok());
        assert!(limiter.check(None).is_ok());
    }

    #[test]
    fn forwarded_header_is_ignored_unless_trusted() {
        let mut headers = HeaderMap::new();
        headers.insert("x-forwarded-for", "203.0.113.9, 10.0.0.1".parse().unwrap());
        let ext = Extensions::new();
        assert_eq!(client_ip(&ext, &headers, false), None);
        assert_eq!(
            client_ip(&ext, &headers, true),
            Some("10.0.0.1".parse().unwrap()),
            "the hop the trusted proxy appended, not the forgeable first one"
        );
    }

    #[test]
    fn forwarded_header_is_ignored_for_non_loopback_peer() {
        let mut headers = HeaderMap::new();
        headers.insert("x-forwarded-for", "10.0.0.99".parse().unwrap());

        let mut loopback_ext = Extensions::new();
        loopback_ext.insert(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 4000))));
        assert_eq!(
            client_ip(&loopback_ext, &headers, true),
            Some("10.0.0.99".parse().unwrap())
        );

        let mut lan_ext = Extensions::new();
        lan_ext.insert(ConnectInfo(SocketAddr::from(([192, 168, 1, 50], 4000))));
        assert_eq!(
            client_ip(&lan_ext, &headers, true),
            Some("192.168.1.50".parse().unwrap())
        );
    }

    #[test]
    fn usernames_have_their_own_quota() {
        let limiter: RateLimiter<String> = RateLimiter::new(1);
        assert!(limiter.check(Some("alice".into())).is_ok());
        assert!(limiter.check(Some("alice".into())).is_err());
        assert!(limiter.check(Some("bob".into())).is_ok());
    }

    #[test]
    fn tailscale_user_header_used_as_fallback_behind_trusted_loopback() {
        let mut headers = HeaderMap::new();
        headers.insert(
            "tailscale-user-login",
            "Alice@Example.ts.net".parse().unwrap(),
        );
        let mut loopback_ext = Extensions::new();
        loopback_ext.insert(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 4000))));

        assert_eq!(
            client_rate_key(&loopback_ext, &headers, true).as_deref(),
            Some("ts:alice@example.ts.net")
        );
        assert_eq!(
            client_rate_key(&loopback_ext, &headers, false).as_deref(),
            Some("ip:127.0.0.1")
        );

        headers.insert("x-forwarded-for", "100.64.0.42".parse().unwrap());
        assert_eq!(
            client_rate_key(&loopback_ext, &headers, true).as_deref(),
            Some("ip:100.64.0.42")
        );
    }
}
