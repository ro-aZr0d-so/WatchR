//! Validation and secret-config detection for Stremio addon URLs.

/// ASCII percent-decoding (`%XX` for `< 0x80`) + ASCII lowercasing.
fn percent_decode_ascii_lower(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3])
            && let Ok(val) = u8::from_str_radix(hex, 16)
            && val < 0x80
        {
            out.push((val as char).to_ascii_lowercase());
            i += 3;
            continue;
        }
        let ch = input[i..].chars().next().unwrap_or('\u{FFFD}');
        if ch.is_ascii() {
            out.push(ch.to_ascii_lowercase());
        } else {
            out.push(ch);
        }
        i += ch.len_utf8();
    }
    out
}

fn strip_scheme(url: &str) -> Option<(&'static str, &str)> {
    let bytes = url.as_bytes();
    for (scheme, prefix) in [
        ("https", b"https://".as_slice()),
        ("http", b"http://".as_slice()),
        ("stremio", b"stremio://".as_slice()),
    ] {
        if bytes
            .get(..prefix.len())
            .is_some_and(|s| s.eq_ignore_ascii_case(prefix))
        {
            return Some((scheme, &url[prefix.len()..]));
        }
    }
    None
}

fn split_url_parts(rest: &str) -> (&str, &str, Option<&str>) {
    let no_frag = rest.split('#').next().unwrap_or(rest);
    let (before_q, query) = match no_frag.split_once('?') {
        Some((b, q)) => (b, Some(q)),
        None => (no_frag, None),
    };
    let (authority, path) = match before_q.split_once('/') {
        Some((a, p)) => (a, p),
        None => (before_q, ""),
    };
    (authority, path, query)
}

/// Fail-closed check: returns `true` when an addon URL appears to embed
/// private configuration (debrid keys, tokens, JWTs, query params, userinfo).
pub fn addon_url_has_private_config(url: &str) -> bool {
    let trimmed = url.trim();
    let Some((_, rest)) = strip_scheme(trimmed) else {
        return false;
    };
    let (authority, path, query) = split_url_parts(rest);
    if authority.contains('@') {
        return true;
    }
    if query.is_some_and(|q| !q.is_empty()) {
        return true;
    }
    if trimmed.to_ascii_lowercase().contains("torbox") {
        return true;
    }
    for raw_seg in path.split('/') {
        let seg = raw_seg.trim();
        if seg.is_empty() || seg.eq_ignore_ascii_case("manifest.json") {
            continue;
        }
        let decoded = percent_decode_ascii_lower(seg);
        if decoded.contains('=') || decoded.contains('|') {
            return true;
        }
        if seg.len() >= 24 || decoded.len() >= 24 {
            return true;
        }
    }
    false
}

/// Returns `true` when `host` is a loopback, link-local, unspecified, or RFC1918/ULA address.
/// Tailscale CGNAT (`100.64.0.0/10`) and `*.ts.net` remain allowed.
pub fn is_restricted_local_host(host: &str) -> bool {
    let trimmed = host.trim().trim_end_matches('.');
    if trimmed.is_empty()
        || trimmed.eq_ignore_ascii_case("localhost")
        || trimmed.to_ascii_lowercase().ends_with(".localhost")
    {
        return true;
    }
    if let Ok(ip) = trimmed.parse::<std::net::IpAddr>() {
        return match ip {
            std::net::IpAddr::V4(v4) => {
                v4.is_loopback()
                    || v4.is_private()
                    || v4.is_link_local()
                    || v4.is_unspecified()
                    || v4.is_broadcast()
                    || v4.is_multicast()
            }
            std::net::IpAddr::V6(v6) => {
                if let Some(mapped) = v6.to_ipv4_mapped() {
                    return mapped.is_loopback()
                        || mapped.is_private()
                        || mapped.is_link_local()
                        || mapped.is_unspecified();
                }
                v6.is_loopback()
                    || v6.is_unspecified()
                    || v6.is_multicast()
                    || v6.is_unique_local()
                    || v6.is_unicast_link_local()
            }
        };
    }
    false
}

/// Validates a URL inside a shared-addon payload published by an admin.
pub fn validate_shared_addon_url(url: &str) -> Result<(), &'static str> {
    if url.is_empty() || url.len() > 4096 {
        return Err("invalid addon URL length");
    }
    if url.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err("addon URL contains whitespace or control characters");
    }
    let Some((scheme, rest)) = strip_scheme(url) else {
        return Err("addon URL must use http:// or https://");
    };
    if scheme != "http" && scheme != "https" {
        return Err("addon URL must use http:// or https://");
    }
    let (authority, _, _) = split_url_parts(rest);
    if authority.is_empty() || authority.contains('@') {
        return Err("addon URL must specify a host without credentials");
    }
    let host = if let Some(after_bracket) = authority.strip_prefix('[') {
        after_bracket.split_once(']').map(|(h, _)| h).unwrap_or("")
    } else {
        authority.split(':').next().unwrap_or("")
    };
    if host.is_empty() {
        return Err("addon URL must specify a host");
    }
    if is_restricted_local_host(host) {
        return Err("addon URL must not target a local or private network address");
    }
    if addon_url_has_private_config(url) {
        return Err("addon URL contains private configuration");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn public_addons_are_allowed() {
        for url in [
            "https://v3-cinemeta.strem.io/manifest.json",
            "https://opensubtitles-v3.strem.io/manifest.json",
            "https://watchhub-v2.strem.io/manifest.json",
            "https://x/manifest.json",
            "http://100.64.1.2:7000/v1.2/manifest.json",
        ] {
            assert!(!addon_url_has_private_config(url), "{url}");
            assert!(validate_shared_addon_url(url).is_ok(), "{url}");
        }
    }

    #[test]
    fn local_and_private_hosts_are_rejected_for_shared_addons() {
        for url in [
            "http://127.0.0.1:7000/v1.2/manifest.json",
            "http://localhost:7000/manifest.json",
            "http://[::1]:7000/manifest.json",
            "http://169.254.169.254/latest/meta-data/",
            "http://192.168.1.10:8080/manifest.json",
            "http://10.0.0.5:8080/manifest.json",
        ] {
            assert!(
                validate_shared_addon_url(url).is_err(),
                "expected local/private rejection: {url}"
            );
        }
    }

    #[test]
    fn private_configs_and_bypasses_are_detected() {
        let cases = [
            // JWT with dots (>= 24 chars, would bypass !s.contains('.'))
            "https://addon.example/eyJhbGciOiJIUzI1NiJ9.eyJ1c2VyIjoia2V5In0.signature123/manifest.json",
            // Segment with dot + short debrid key ed=
            "https://torrentio.strem.fun/sizefilter=5.5GB|ed=SECRETKEY/manifest.json",
            // Short debrid/key parameters and percent-encoded '=' (%3d / %3D)
            "https://addon.example/rd=abc123/manifest.json",
            "https://addon.example/rd%3Dabc123/manifest.json",
            "https://addon.example/key%3dabc123/manifest.json",
            "https://addon.example/ad=mykey/manifest.json",
            // Percent-encoded JSON / base64 with =
            "https://comet.elfhosted.com/eyJkZWJyaWRTZXJ2aWNlIjoidG9yYm94In0=/manifest.json",
            // Arbitrary query strings
            "https://addon.example/manifest.json?token=secret",
            "https://addon.example/manifest.json?k=v",
            // Userinfo credentials
            "https://user:pass@addon.example/manifest.json",
            // TorBox domain / keyword
            "https://stremio.torbox.app/manifest.json",
        ];
        for url in cases {
            assert!(addon_url_has_private_config(url), "expected private: {url}");
            assert!(
                validate_shared_addon_url(url).is_err(),
                "expected shared rejection: {url}"
            );
        }
    }

    #[test]
    fn non_http_schemes_and_malformed_urls_are_rejected() {
        for url in [
            "",
            "file:///etc/passwd",
            "javascript:alert(1)",
            "stremio://v3-cinemeta.strem.io/manifest.json",
            "https:///manifest.json",
            "https://:8080/manifest.json",
            "https://addon.example/manifest.json\n",
        ] {
            assert!(
                validate_shared_addon_url(url).is_err(),
                "expected invalid: {url:?}"
            );
        }
    }
}
