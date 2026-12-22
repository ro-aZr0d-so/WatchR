//! Shared validation, header sanitization and external `mpv` helpers.

use crate::player::types::{
    clamp_sub_scale, is_subtitles_disabled, MpvActionResult, MpvOpenRequest,
};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use url::Url;

/// Validates a remote HTTP/HTTPS URL strictly (never accepts local file paths).
pub fn validate_remote_http_url(raw: &str, api_base: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("URL de flux vidéo vide.".into());
    }
    let resolved = if trimmed.starts_with('/') && !api_base.is_empty() {
        format!("{}{}", api_base.trim_end_matches('/'), trimmed)
    } else {
        trimmed.to_string()
    };
    let parsed = Url::parse(&resolved).map_err(|_| "URL de flux vidéo invalide.".to_string())?;
    if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none() {
        return Err(format!("Protocole refusé : {}", parsed.scheme()));
    }
    Ok(parsed.to_string())
}

/// Validates either a confined local offline download or a remote HTTP/HTTPS URL.
pub fn validate_stream_url(raw: &str, api_base: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("URL de flux vidéo vide.".into());
    }
    if let Some(local) = crate::core::offline::is_allowed_offline_path(
        &crate::core::offline::default_offline_data_dir(),
        trimmed,
    ) {
        return Ok(local.to_string_lossy().into_owned());
    }
    validate_remote_http_url(trimmed, api_base)
}

fn is_rfc7230_token_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric()
        || matches!(
            b,
            b'!' | b'#'
                | b'$'
                | b'%'
                | b'&'
                | b'\''
                | b'*'
                | b'+'
                | b'-'
                | b'.'
                | b'^'
                | b'_'
                | b'`'
                | b'|'
                | b'~'
        )
}

/// Validates and cleans an addon-provided HTTP header name/value pair.
pub fn sanitize_http_header(k: &str, v: &str) -> Option<(String, String)> {
    let key = k.trim();
    if key.is_empty() || !key.bytes().all(is_rfc7230_token_byte) {
        return None;
    }
    let lower = key.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "host" | "content-length" | "transfer-encoding" | "connection"
    ) {
        return None;
    }
    if v.contains('\0') {
        return None;
    }
    let val = v.replace(['\r', '\n'], " ").trim().to_string();
    if val.is_empty() {
        return None;
    }
    Some((key.to_string(), val))
}

pub fn buffer_profile_limits(profile: Option<&str>) -> (&'static str, &'static str) {
    match profile
        .unwrap_or("travel")
        .trim()
        .to_ascii_lowercase()
        .as_str()
    {
        "eco" => ("256M", "180"),
        "normal" => ("512M", "360"),
        _ => ("1024M", "600"),
    }
}

pub fn sanitize_sub_color(raw: Option<&str>) -> &str {
    let candidate = raw.unwrap_or("#FFFFFF").trim();
    if candidate.len() == 7
        && candidate.starts_with('#')
        && candidate.as_bytes()[1..]
            .iter()
            .all(|b| b.is_ascii_hexdigit())
    {
        candidate
    } else {
        "#FFFFFF"
    }
}

pub fn validate_local_subtitle_path(raw: &str) -> Result<PathBuf, String> {
    let trimmed = raw.trim().trim_matches(|c| c == '"' || c == '\'');
    if trimmed.is_empty() {
        return Err("Chemin de sous-titres vide.".into());
    }
    let path = PathBuf::from(trimmed);
    if !path.is_file() {
        return Err("Fichier de sous-titres introuvable.".into());
    }
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .unwrap_or_default();
    if !matches!(ext.as_str(), "srt" | "ass" | "ssa" | "vtt" | "sub") {
        return Err("Format non supporté (.srt, .ass, .ssa, .vtt, .sub).".into());
    }
    Ok(path)
}

#[allow(dead_code)]
pub fn validated_offline_subtitle_paths(data_dir: &Path, candidates: &[String]) -> Vec<PathBuf> {
    candidates
        .iter()
        .filter_map(|p| crate::core::offline::is_allowed_offline_path(data_dir, p))
        .filter(|p| validate_local_subtitle_path(&p.to_string_lossy()).is_ok())
        .collect()
}

#[cfg(not(target_os = "android"))]
pub fn spawn_external_player(url: &str, req: &MpvOpenRequest, api_base: &str) -> MpvActionResult {
    let clean_title = req.title.replace(['\r', '\n'], " ");
    let mut cmd = Command::new(if cfg!(target_os = "windows") {
        "mpv.exe"
    } else {
        "mpv"
    });
    cmd.arg("--force-window=immediate")
        .arg(format!("--force-media-title={clean_title}"))
        .arg(format!("--title=WatchR — {clean_title}"));

    if let Some(secs) = req.start_time {
        if secs.is_finite() && secs > 2.0 {
            cmd.arg(format!("--start={}", secs.floor() as i64));
        }
    }

    if let Some(headers) = &req.headers {
        for (k, v) in headers {
            let Some((key, val)) = sanitize_http_header(k, v) else {
                continue;
            };
            let lower = key.to_ascii_lowercase();
            if lower == "user-agent" {
                cmd.arg(format!("--user-agent={val}"));
            } else if lower == "referer" || lower == "referrer" {
                cmd.arg(format!("--referrer={val}"));
            } else {
                cmd.arg(format!("--http-header-fields-add={key}: {val}"));
            }
        }
    }

    if let Some(subs) = &req.subtitles {
        for sub in subs.iter().take(4) {
            if let Ok(valid_sub) = validate_remote_http_url(&sub.url, api_base) {
                cmd.arg(format!("--sub-file={valid_sub}"));
            }
        }
    }

    for local_sub in validated_offline_subtitle_paths(
        &crate::core::offline::default_offline_data_dir(),
        &req.local_subtitles,
    )
    .iter()
    .take(4)
    {
        cmd.arg(format!("--sub-file={}", local_sub.to_string_lossy()));
    }

    if is_subtitles_disabled(req.slang.as_deref()) {
        cmd.arg("--sid=no");
    }
    if let Some(scale) = req.sub_scale {
        cmd.arg(format!("--sub-scale={:.2}", clamp_sub_scale(scale)));
    }

    // `--` prevents a crafted URL/path starting with `-` from being parsed as an mpv flag.
    cmd.arg("--")
        .arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());

    match cmd.spawn() {
        Ok(mut child) => {
            std::thread::spawn(move || {
                let _ = child.wait();
            });
            MpvActionResult {
                ok: true,
                error: None,
                install_hint: None,
                state: None,
            }
        }
        Err(err) => MpvActionResult {
            ok: false,
            error: Some(format!("Impossible de lancer mpv externe : {err}")),
            install_hint: Some(crate::player::libmpv_ffi::libmpv_install_hint()),
            state: None,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_remote_urls_and_rejects_local_or_bad_schemes() {
        assert!(validate_remote_http_url("https://cdn.example/sub.srt", "").is_ok());
        assert!(validate_remote_http_url("file:///etc/passwd", "").is_err());
        assert!(validate_remote_http_url("/etc/passwd", "").is_err());
        assert!(validate_remote_http_url("ftp://example.com/a.mkv", "").is_err());
    }

    #[test]
    fn sanitizes_http_headers_strictly() {
        assert_eq!(
            sanitize_http_header("X-Custom-Header", "  ok\r\nvalue  "),
            Some(("X-Custom-Header".into(), "ok  value".into()))
        );
        assert!(sanitize_http_header("Bad:Name", "value").is_none());
        assert!(sanitize_http_header("Host", "evil.example").is_none());
        assert!(sanitize_http_header("Connection", "close").is_none());
        assert!(sanitize_http_header("X-Null", "a\0b").is_none());
        assert!(sanitize_http_header("X-Empty", "   ").is_none());
    }

    #[test]
    fn buffer_profile_and_subtitle_color_helpers() {
        assert_eq!(buffer_profile_limits(Some("eco")), ("256M", "180"));
        assert_eq!(buffer_profile_limits(Some("normal")), ("512M", "360"));
        assert_eq!(buffer_profile_limits(Some("travel")), ("1024M", "600"));
        assert_eq!(buffer_profile_limits(None), ("1024M", "600"));

        assert_eq!(sanitize_sub_color(Some("#FFEE00")), "#FFEE00");
        assert_eq!(sanitize_sub_color(Some("red")), "#FFFFFF");
        assert_eq!(sanitize_sub_color(None), "#FFFFFF");
    }

    #[test]
    fn validates_local_subtitle_extensions() {
        let tmp = std::env::temp_dir().join(format!("watchr-sub-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&tmp);
        let good = tmp.join("movie.srt");
        let bad = tmp.join("movie.exe");
        std::fs::write(&good, b"1").unwrap();
        std::fs::write(&bad, b"1").unwrap();

        assert!(validate_local_subtitle_path(&good.to_string_lossy()).is_ok());
        assert!(validate_local_subtitle_path(&bad.to_string_lossy()).is_err());
        assert!(validate_local_subtitle_path("/nonexistent/file.srt").is_err());
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
