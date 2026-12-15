use crate::core::models::{ParsedStreamMetadata, ResolutionTier, StremioStream};
use regex::Regex;
use std::sync::LazyLock;

static TORBOX_EXPLICIT_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\btorbox\b|torbox\.app|[?&]provider=torbox(?:&|$)|/torbox/").unwrap()
});
static TORBOX_TAG_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)\[TB(?:\+|\s+download|\s+error|\s*⚡|\s*cache)?\]|\bTB\+(?:\b|$)|(?:^|[\s(|•⚡-])TB(?:\+|⚡|\s+(?:instant|cached|cache|download|error|usenet|web|torrent))(?:$|[\s)|•\n])",
    )
    .unwrap()
});
static TORBOX_NAME_PREFIX_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^(?:⚡\s*)?(?:\[)?TB(?:\+|⚡|\s+download|\s+error)?(?:\])?(?:\s|\||/|-|$)")
        .unwrap()
});
static TORBOX_UNCACHED_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\[TB\s+download\]|\[TB\]|\bTB\s+download\b|\bdownload\s+to\s+torbox\b|\buncached\b|\bnot\s+cached\b|⏳|⌛|⬇️|☁️|📥").unwrap()
});
static TORBOX_CACHED_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\[TB\+\]|\bTB\+|\bcache\s*tb\b|\bcached\b|\binstant\b|⚡|🚀").unwrap()
});
static TORBOX_ERROR_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\bTB\s+error\b|\binvalid\s+(?:api|torbox|debrid)\b|\bapikey\s+invalid\b|\btorbox\s+error\b|\baccess\s+denied\b|\bfailed\s+to\s+resolve\b|\btoo\s+many\s+requests\b").unwrap()
});
static DEBRID_TAG_PROVIDER_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(RD|AD|PM|DL|ED|OC|PK)\s*\+").unwrap()
});
static DEBRID_UNCACHED_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\[(?:RD|AD|PM|DL|ED|OC|PK|TB)(?:\s+download|\s*⏳|\s*⌛)?\]|\b(?:RD|AD|PM|DL|ED)\s+download\b|\buncached\b|\bnot\s+cached\b|⏳|⌛|⬇️|☁️|📥").unwrap()
});
static DEBRID_CACHED_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\[(?:RD|AD|PM|DL|ED|OC|PK)\+\]|\b(?:RD|AD|PM|DL|ED)\+|\binstant\b|\bcached\b|⚡|🚀").unwrap()
});

static RE_4K: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\b(2160p|4k|uhd)\b").unwrap());
static RE_1080P: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\b1080p\b").unwrap());
static RE_720P: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\b720p\b").unwrap());
static RE_480P: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\b480p\b").unwrap());
static RE_CAM: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\b(cam|hdcam|ts|telesync|hdts)\b").unwrap());

static RE_REMUX: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\bremux\b").unwrap());
static RE_BLURAY: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\b(bluray|blu-ray|bdrip|brrip)\b").unwrap());
static RE_WEBDL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\bweb-?dl\b").unwrap());
static RE_WEBRIP: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\bwebrip\b").unwrap());
static RE_HDTV: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\bhdtv\b").unwrap());

static RE_DV: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\b(dv|dovi|dolby[\s._-]?vision)\b").unwrap());
static RE_HDR10_PLUS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\bhdr10\+").unwrap());
static RE_HDR10: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\bhdr10\b").unwrap());
static RE_HDR: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\bhdr\b").unwrap());

static RE_X265: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\b(hevc|x265|h\.?265)\b").unwrap());
static RE_X264: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\b(avc|x264|h\.?264)\b").unwrap());
static RE_AV1: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\bav1\b").unwrap());

static RE_ATMOS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\batmos\b").unwrap());
static RE_TRUEHD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\btruehd\b").unwrap());
static RE_DTS_HD: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\bdts-?hd(?:\.?ma)?\b").unwrap());
static RE_DTS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\bdts\b").unwrap());
static RE_DDP: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\bddp(?:\s*[._-]?(?:7\.1|5\.1|2\.0))?\b|\be-?ac-?3\b|\bdd\+|\bdolby[\s._-]?digital[\s._-]?plus\b").unwrap()
});
static RE_AC3: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\bac-?3(?:\s*[._-]?(?:5\.1|2\.0))?\b|\bdd5\.1\b").unwrap());
static RE_AAC: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\baac\b").unwrap());
static RE_71: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)(?:\b|ddp?|ac3|aac)7\.1\b").unwrap());
static RE_51: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)(?:\b|ddp?|ac3|aac)5\.1\b").unwrap());

static RE_CONTAINER_MP4: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\.(mp4|m4v)\b").unwrap());
static RE_CONTAINER_WEBM: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\.webm\b").unwrap());
static RE_CONTAINER_MKV: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\.mkv\b").unwrap());
static RE_CONTAINER_AVI: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\.avi\b").unwrap());
static RE_CONTAINER_TS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\.(m2ts|ts)\b").unwrap());

static RE_TRUEFRENCH: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\bTRUEFRENCH\b").unwrap());
static RE_VFF: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\bVFF\b").unwrap());
static RE_VFQ: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\bVFQ\b").unwrap());
static RE_VOSTFR: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\bVOSTFR\b").unwrap());
static RE_MULTI: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\bMULTI\b").unwrap());
static RE_FR: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"🇫🇷|(?i)\bFRENCH\b|(?:^|[\s.\[(|/_-])(?:FR|FRE|VF|VF2)(?:$|[\s.\])|/_-])")
        .unwrap()
});
static RE_EN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"🇬🇧|🇺🇸|(?i)\bENGLISH\b|(?:^|[\s.\[(|/_-])(?:EN|ENG)(?:$|[\s.\])|/_-])")
        .unwrap()
});
static RE_ES: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"🇪🇸|(?i)\b(?:SPANISH|LATINO|CASTELLANO)\b|(?:^|[\s.\[(|/_-])(?:ES|SPA)(?:$|[\s.\])|/_-])",
    )
    .unwrap()
});
static RE_DE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"🇩🇪|(?i)\bGERMAN\b|(?:^|[\s.\[(|/_-])(?:DE|GER)(?:$|[\s.\])|/_-])").unwrap()
});
static RE_IT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"🇮🇹|(?i)\bITALIAN\b|(?:^|[\s.\[(|/_-])(?:IT|ITA)(?:$|[\s.\])|/_-])").unwrap()
});
static RE_JP: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"🇯🇵|(?i)\bJAPANESE\b|(?:^|[\s.\[(|/_-])(?:JA|JP|JPN)(?:$|[\s.\])|/_-])")
        .unwrap()
});

static RE_SIZE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(?:💾\s*)?(\d+(?:[.,]\d+)?)\s*(TiB|TB|To|GiB|GB|Go|MiB|MB|Mo)\b").unwrap()
});
static RE_SEEDERS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)(?:👤|👥|\bseeds?\s*:|\bs\s*:)\s*(\d+)").unwrap());
static RE_RELEASE_GROUP: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?:⚙️|🔍|🏴‍☠️)\s*([^\n|•]+)").unwrap());

pub fn format_bytes(bytes: u64) -> String {
    if bytes == 0 {
        return String::new();
    }
    const UNITS: [&str; 5] = ["o", "Ko", "Mo", "Go", "To"];
    let mut idx = 0usize;
    let mut value = bytes as f64;
    while value >= 1024.0 && idx < UNITS.len() - 1 {
        value /= 1024.0;
        idx += 1;
    }
    if value >= 10.0 || idx == 0 {
        format!("{value:.1} {}", UNITS[idx])
    } else {
        format!("{value:.2} {}", UNITS[idx])
    }
}

fn parse_size_to_bytes(num_text: &str, unit: &str) -> u64 {
    let Ok(num) = num_text.replace(',', ".").parse::<f64>() else {
        return 0;
    };
    if !num.is_finite() || num <= 0.0 {
        return 0;
    }
    let factor: f64 = match unit.to_ascii_lowercase().as_str() {
        "tib" | "tb" | "to" => 1024.0_f64.powi(4),
        "gib" | "gb" | "go" => 1024.0_f64.powi(3),
        "mib" | "mb" | "mo" => 1024.0_f64.powi(2),
        "kib" | "kb" | "ko" => 1024.0,
        _ => 1.0,
    };
    (num * factor).round() as u64
}

pub fn is_addon_error_stream(stream: &StremioStream) -> bool {
    let txt = format!(
        "{} {} {}",
        stream.name.as_deref().unwrap_or(""),
        stream.title.as_deref().unwrap_or(""),
        stream.description.as_deref().unwrap_or("")
    );
    TORBOX_ERROR_RE.is_match(&txt)
}

pub fn parse_stream_metadata(
    stream: &StremioStream,
    addon_name: Option<&str>,
) -> ParsedStreamMetadata {
    let raw_name = stream.name.as_deref().unwrap_or("");
    let raw_title = stream.title.as_deref().unwrap_or("").trim();
    let raw_desc = stream.description.as_deref().unwrap_or("").trim();
    let combined_body = match (raw_title.is_empty(), raw_desc.is_empty()) {
        (false, false) if raw_title != raw_desc => format!("{raw_title}\n{raw_desc}"),
        (false, _) => raw_title.to_string(),
        (true, false) => raw_desc.to_string(),
        (true, true) => String::new(),
    };
    let raw_body = combined_body.as_str();
    let raw_filename = stream
        .behavior_hints
        .as_ref()
        .and_then(|h| h.filename.as_deref())
        .map(str::trim)
        .unwrap_or("");
    let raw_binge = stream
        .behavior_hints
        .as_ref()
        .and_then(|h| h.binge_group.as_deref())
        .unwrap_or("");
    let raw_url = stream.url.as_deref().unwrap_or("");
    let not_web_ready = stream
        .behavior_hints
        .as_ref()
        .and_then(|h| h.not_web_ready)
        .unwrap_or(false);

    let combined = [raw_name, raw_body, raw_filename]
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" ");

    let torbox_inspect = [
        raw_name,
        raw_body,
        raw_filename,
        raw_binge,
        addon_name.unwrap_or(""),
        raw_url,
    ]
    .into_iter()
    .filter(|s| !s.is_empty())
    .collect::<Vec<_>>()
    .join(" ");

    let is_torbox = TORBOX_EXPLICIT_RE.is_match(&torbox_inspect)
        || TORBOX_TAG_RE.is_match(raw_name)
        || TORBOX_TAG_RE.is_match(raw_body)
        || TORBOX_TAG_RE.is_match(raw_binge)
        || TORBOX_NAME_PREFIX_RE.is_match(raw_name.trim());

    let (is_debrid_cached, debrid_label) = if is_torbox {
        let cached = !(TORBOX_ERROR_RE.is_match(raw_name)
            || TORBOX_ERROR_RE.is_match(raw_body)
            || TORBOX_UNCACHED_RE.is_match(raw_name)
            || TORBOX_UNCACHED_RE.is_match(raw_body))
            && (TORBOX_CACHED_RE.is_match(raw_name)
                || TORBOX_CACHED_RE.is_match(raw_body)
                || stream.url.is_some());
        (
            Some(cached),
            Some(if cached {
                "⚡ TorBox".to_string()
            } else {
                "⏳ TorBox".to_string()
            }),
        )
    } else {
        let provider_tag = DEBRID_TAG_PROVIDER_RE
            .captures(raw_name)
            .or_else(|| DEBRID_TAG_PROVIDER_RE.captures(raw_body))
            .and_then(|c| c.get(1))
            .map(|m| m.as_str().to_ascii_uppercase());
        if DEBRID_UNCACHED_RE.is_match(raw_name) || DEBRID_UNCACHED_RE.is_match(raw_body) {
            (Some(false), Some("⏳ Cache".to_string()))
        } else if DEBRID_CACHED_RE.is_match(raw_name) || DEBRID_CACHED_RE.is_match(raw_body) {
            let lbl = provider_tag
                .map(|p| format!("⚡ {p}+"))
                .unwrap_or_else(|| "⚡ Instant".to_string());
            (Some(true), Some(lbl))
        } else {
            (None, None)
        }
    };

    let (resolution, resolution_score) = if RE_4K.is_match(&combined) {
        (Some(ResolutionTier::Uhd4k), 2160)
    } else if RE_1080P.is_match(&combined) {
        (Some(ResolutionTier::Fhd1080p), 1080)
    } else if RE_720P.is_match(&combined) {
        (Some(ResolutionTier::Hd720p), 720)
    } else if RE_480P.is_match(&combined) {
        (Some(ResolutionTier::Sd480p), 480)
    } else if RE_CAM.is_match(&combined) {
        (Some(ResolutionTier::Cam), 100)
    } else {
        (None, 0)
    };

    let source_type = if RE_REMUX.is_match(&combined) {
        Some("REMUX".into())
    } else if RE_BLURAY.is_match(&combined) {
        Some("BLURAY".into())
    } else if RE_WEBDL.is_match(&combined) {
        Some("WEB-DL".into())
    } else if RE_WEBRIP.is_match(&combined) {
        Some("WEBRIP".into())
    } else if RE_HDTV.is_match(&combined) {
        Some("HDTV".into())
    } else {
        None
    };

    let mut hdr_formats = Vec::new();
    if RE_DV.is_match(&combined) {
        hdr_formats.push("DV".into());
    }
    if RE_HDR10_PLUS.is_match(&combined) {
        hdr_formats.push("HDR10+".into());
    } else if RE_HDR10.is_match(&combined) {
        hdr_formats.push("HDR10".into());
    } else if RE_HDR.is_match(&combined) {
        hdr_formats.push("HDR".into());
    }

    let mut video_codecs = Vec::new();
    if RE_X265.is_match(&combined) {
        video_codecs.push("x265".into());
    }
    if RE_X264.is_match(&combined) {
        video_codecs.push("x264".into());
    }
    if RE_AV1.is_match(&combined) {
        video_codecs.push("AV1".into());
    }

    let mut audio_formats = Vec::new();
    if RE_ATMOS.is_match(&combined) {
        audio_formats.push("ATMOS".into());
    }
    if RE_TRUEHD.is_match(&combined) {
        audio_formats.push("TrueHD".into());
    }
    if RE_DTS_HD.is_match(&combined) {
        audio_formats.push("DTS-HD".into());
    } else if RE_DTS.is_match(&combined) {
        audio_formats.push("DTS".into());
    }
    if RE_DDP.is_match(&combined) {
        audio_formats.push("DDP".into());
    } else if RE_AC3.is_match(&combined) {
        audio_formats.push("AC3".into());
    }
    if RE_AAC.is_match(&combined) {
        audio_formats.push("AAC".into());
    }
    if RE_71.is_match(&combined) {
        audio_formats.push("7.1".into());
    } else if RE_51.is_match(&combined) {
        audio_formats.push("5.1".into());
    }

    let container_inspect = format!(
        "{raw_filename} {raw_body} {}",
        raw_url.split('?').next().unwrap_or("")
    );
    let container = if RE_CONTAINER_MP4.is_match(&container_inspect) {
        Some("mp4".into())
    } else if RE_CONTAINER_WEBM.is_match(&container_inspect) {
        Some("webm".into())
    } else if RE_CONTAINER_MKV.is_match(&container_inspect) {
        Some("mkv".into())
    } else if RE_CONTAINER_AVI.is_match(&container_inspect) {
        Some("avi".into())
    } else if RE_CONTAINER_TS.is_match(&container_inspect) {
        Some("ts".into())
    } else {
        None
    };

    let mut languages = Vec::new();
    let mut add_lang = |l: &str| {
        if !languages.iter().any(|existing| existing == l) {
            languages.push(l.to_string());
        }
    };
    if RE_TRUEFRENCH.is_match(&combined) {
        add_lang("TRUEFRENCH");
    }
    if RE_VFF.is_match(&combined) {
        add_lang("VFF");
    }
    if RE_VFQ.is_match(&combined) {
        add_lang("VFQ");
    }
    if RE_VOSTFR.is_match(&combined) {
        add_lang("VOSTFR");
    }
    if RE_MULTI.is_match(&combined) {
        add_lang("MULTI");
    }
    if RE_FR.is_match(&combined) {
        add_lang("FR");
    }
    if RE_EN.is_match(&combined) {
        add_lang("EN");
    }
    if RE_ES.is_match(&combined) {
        add_lang("ES");
    }
    if RE_DE.is_match(&combined) {
        add_lang("DE");
    }
    if RE_IT.is_match(&combined) {
        add_lang("IT");
    }
    if RE_JP.is_match(&combined) {
        add_lang("JP");
    }

    let mut size_bytes = 0u64;
    let mut size_label = None;
    if let Some(vs) = stream
        .behavior_hints
        .as_ref()
        .and_then(|h| h.video_size)
        .filter(|&v| v > 0)
    {
        size_bytes = vs;
        size_label = Some(format_bytes(vs));
    } else if let Some(caps) = RE_SIZE.captures(&combined) {
        if let (Some(n), Some(u)) = (caps.get(1), caps.get(2)) {
            let normalized_num = n.as_str().replace(',', ".");
            let normalized_unit = u
                .as_str()
                .to_ascii_uppercase()
                .replace("GIB", "GB")
                .replace("MIB", "MB")
                .replace("TIB", "TB");
            size_label = Some(format!("{normalized_num} {normalized_unit}"));
            size_bytes = parse_size_to_bytes(&normalized_num, u.as_str());
        }
    }

    let seeders = RE_SEEDERS
        .captures(&combined)
        .and_then(|c| c.get(1))
        .and_then(|m| m.as_str().parse::<u32>().ok());

    let release_group = RE_RELEASE_GROUP
        .captures(raw_body)
        .and_then(|c| c.get(1))
        .map(|m| {
            let trimmed = m
                .as_str()
                .split(['🇫', '🇬', '🇺', '🇪', '🇩', '🇮', '🇯'])
                .next()
                .unwrap_or("")
                .trim();
            trimmed.to_string()
        })
        .filter(|s| !s.is_empty());

    let first_line = raw_body
        .lines()
        .map(str::trim)
        .find(|line| {
            !line.is_empty()
                && !line.starts_with([
                    '👤', '💾', '⚙', '🔍', '🇬', '🇫', '🇪', '🇩', '🇮',
                ])
        });

    let fallback_title = first_line
        .or(if raw_filename.is_empty() {
            None
        } else {
            Some(raw_filename)
        })
        .or(if raw_name.is_empty() {
            None
        } else {
            Some(raw_name)
        })
        .unwrap_or("Flux vidéo");

    let clean_title = fallback_title
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");

    ParsedStreamMetadata {
        resolution,
        resolution_score,
        hdr_formats,
        video_codecs,
        source_type,
        audio_formats,
        languages,
        size_label,
        size_bytes,
        seeders,
        release_group,
        clean_title,
        container,
        is_torbox,
        is_debrid_cached,
        debrid_label,
        filename: (!raw_filename.is_empty()).then(|| raw_filename.to_string()),
        not_web_ready,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_torbox_4k_french_stream_without_size_tb_false_positive() {
        let stream = StremioStream {
            name: Some("[TB+] Torrentio\n4k DV".into()),
            title: Some(
                "Dune.Part.Two.2024.2160p.WEB-DL.DV.HDR10.DDP5.1.Atmos.TRUEFRENCH.x265-Group\n👤 142 💾 18.4 GB ⚙️ YTS"
                    .into(),
            ),
            url: Some("https://cdn.torbox.app/stream/dune.mkv".into()),
            ..Default::default()
        };
        let parsed = parse_stream_metadata(&stream, Some("Torrentio"));
        assert!(parsed.is_torbox);
        assert_eq!(parsed.is_debrid_cached, Some(true));
        assert_eq!(parsed.resolution, Some(ResolutionTier::Uhd4k));
        assert!(parsed.hdr_formats.contains(&"DV".to_string()));
        assert!(parsed.video_codecs.contains(&"x265".to_string()));
        assert!(parsed.audio_formats.contains(&"ATMOS".to_string()));
        assert!(parsed.languages.contains(&"TRUEFRENCH".to_string()));
        assert_eq!(parsed.seeders, Some(142));
        assert_eq!(parsed.size_label.as_deref(), Some("18.4 GB"));

        // "1.5 TB" size alone must NOT mark stream as TorBox
        let non_tb = StremioStream {
            name: Some("1080p".into()),
            title: Some("Complete.Pack.1.5 TB\n👤 12".into()),
            url: Some("https://example.com/file.mp4".into()),
            ..Default::default()
        };
        let parsed_non_tb = parse_stream_metadata(&non_tb, None);
        assert!(!parsed_non_tb.is_torbox);
    }

    #[test]
    fn detects_torbox_error_streams() {
        let err_stream = StremioStream {
            name: Some("[TB error]".into()),
            title: Some("Invalid API key provided".into()),
            ..Default::default()
        };
        assert!(is_addon_error_stream(&err_stream));
    }
}
