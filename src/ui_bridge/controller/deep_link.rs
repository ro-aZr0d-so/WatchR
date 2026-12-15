use crate::core::store::normalize_stremio_manifest_url;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeepLink {
    AddonManifest(String),
    Detail {
        media_type: String,
        media_id: String,
        episode_id: Option<String>,
    },
}

fn percent_decode_segment(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(h), Some(l)) = (
                (bytes[i + 1] as char).to_digit(16),
                (bytes[i + 2] as char).to_digit(16),
            ) {
                out.push(((h << 4) | l) as u8);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub fn parse_deep_link(raw: &str) -> Option<DeepLink> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.starts_with('-') {
        return None;
    }

    let lower = trimmed.to_ascii_lowercase();
    if let Some(after_scheme) = lower
        .starts_with("stremio://")
        .then(|| &trimmed["stremio://".len()..])
    {
        // Strip query/fragment before checking detail route
        let path_part = after_scheme
            .split(['?', '#'])
            .next()
            .unwrap_or("")
            .trim_start_matches('/');
        if let Some(detail_tail) = path_part
            .strip_prefix("detail/")
            .or_else(|| path_part.strip_prefix("Detail/"))
        {
            let mut parts = detail_tail.split('/').filter(|s| !s.is_empty());
            let raw_type = parts.next()?;
            let raw_id = parts.next()?;
            let raw_ep = parts.next();

            let media_type = match raw_type.to_ascii_lowercase().as_str() {
                "tv" | "show" | "series" => "series".to_string(),
                "movie" => "movie".to_string(),
                other => other.to_string(),
            };
            let media_id = percent_decode_segment(raw_id).trim().to_string();
            if media_id.is_empty() {
                return None;
            }
            let episode_id = raw_ep
                .map(percent_decode_segment)
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
            return Some(DeepLink::Detail {
                media_type,
                media_id,
                episode_id,
            });
        }
    }

    let is_manifest_candidate = lower.starts_with("stremio://")
        || ((lower.starts_with("https://") || lower.starts_with("http://"))
            && lower.contains("manifest.json"));
    if is_manifest_candidate && normalize_stremio_manifest_url(trimmed).is_ok() {
        return Some(DeepLink::AddonManifest(trimmed.to_string()));
    }

    None
}

pub fn parse_cli_deep_links<I, S>(args: I) -> Vec<DeepLink>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    args.into_iter()
        .filter_map(|arg| parse_deep_link(arg.as_ref()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_stremio_and_https_manifest_links() {
        let link = parse_deep_link(
            "stremio://torrentio.strem.fun/sort=qualitysize%7Clanguage=french/manifest.json",
        );
        assert_eq!(
            link,
            Some(DeepLink::AddonManifest(
                "stremio://torrentio.strem.fun/sort=qualitysize%7Clanguage=french/manifest.json"
                    .into()
            ))
        );

        let https = parse_deep_link("https://v3-cinemeta.strem.io/manifest.json");
        assert_eq!(
            https,
            Some(DeepLink::AddonManifest(
                "https://v3-cinemeta.strem.io/manifest.json".into()
            ))
        );
    }

    #[test]
    fn parses_detail_links_and_episode_percent_encoding() {
        assert_eq!(
            parse_deep_link("stremio:///detail/movie/tt0133093"),
            Some(DeepLink::Detail {
                media_type: "movie".into(),
                media_id: "tt0133093".into(),
                episode_id: None,
            })
        );

        assert_eq!(
            parse_deep_link("stremio://detail/tv/tt0944947/tt0944947%3A1%3A2"),
            Some(DeepLink::Detail {
                media_type: "series".into(),
                media_id: "tt0944947".into(),
                episode_id: Some("tt0944947:1:2".into()),
            })
        );
    }

    #[test]
    fn ignores_flags_and_invalid_cli_arguments() {
        let parsed = parse_cli_deep_links([
            "--minimized",
            "",
            "https://example.com/not-an-addon",
            "stremio:///detail/movie/",
            "stremio:///detail/series/tt1234567",
        ]);
        assert_eq!(
            parsed,
            vec![DeepLink::Detail {
                media_type: "series".into(),
                media_id: "tt1234567".into(),
                episode_id: None,
            }]
        );
    }
}
