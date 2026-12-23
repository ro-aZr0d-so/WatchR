use crate::core::image_cache::DecodedImage;
use crate::core::models::{
    CatalogMeta, EpisodeVideo, LibraryEntry, ProgressEntry, ResolvedStream, StreamTransportKind,
    UserSettings,
};
use crate::core::store::LocalInstalledAddon;
use crate::player::engine::{MpvBinaryInfo, MpvChapter, MpvPlaybackState};
use crate::{
    AddonItemData, EpisodeItemData, MediaCardData, PlayerStateData, SettingsData, StreamItemData,
    TrackItemData, TraktStateData,
};
use slint::{Image, ModelRc, Rgba8Pixel, SharedPixelBuffer, SharedString, VecModel};
use std::path::Path;
use std::rc::Rc;

pub fn format_duration(secs: f64) -> String {
    if !secs.is_finite() || secs <= 0.0 {
        return "00:00".into();
    }
    let total = secs.floor() as u64;
    let h = total / 3600;
    let m = (total % 3600) / 60;
    let s = total % 60;
    if h > 0 {
        format!("{h:02}:{m:02}:{s:02}")
    } else {
        format!("{m:02}:{s:02}")
    }
}

/// "42 min restantes", "1 h 05 restantes", "Bientôt fini".
pub fn remaining_label(secs: f64) -> String {
    let mins = (secs.max(0.0) / 60.0).round() as u64;
    match mins {
        0 => "Bientôt fini".into(),
        1..=59 => format!("{mins} min restantes"),
        _ => format!("{} h {:02} restantes", mins / 60, mins % 60),
    }
}

pub fn decoded_to_slint_image(decoded: &DecodedImage) -> Image {
    let buf = SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(
        &decoded.rgba,
        decoded.width,
        decoded.height,
    );
    Image::from_rgba8(buf)
}

pub fn catalog_meta_to_card(meta: &CatalogMeta) -> MediaCardData {
    MediaCardData {
        id: meta.id.as_str().into(),
        media_type: meta.media_type.as_str().into(),
        title: meta.name.as_str().into(),
        year: meta.release_info.as_deref().unwrap_or("").into(),
        rating: meta.imdb_rating.as_deref().unwrap_or("").into(),
        poster_url: meta.poster.as_deref().unwrap_or("").into(),
        poster: Image::default(),
        has_poster: false,
        backdrop_url: meta.background.as_deref().unwrap_or("").into(),
        description: meta.description.as_deref().unwrap_or("").into(),
        progress_ratio: 0.0,
        progress_label: "".into(),
        badge: "".into(),
        episode_id: "".into(),
        season: 0,
        episode: 0,
        resume_seconds: 0.0,
    }
}

pub fn library_entry_to_card(entry: &LibraryEntry) -> MediaCardData {
    MediaCardData {
        id: entry.id.as_str().into(),
        media_type: entry.media_type.as_str().into(),
        title: entry.name.as_str().into(),
        year: entry.release_info.as_deref().unwrap_or("").into(),
        rating: entry.imdb_rating.as_deref().unwrap_or("").into(),
        poster_url: entry.poster.as_deref().unwrap_or("").into(),
        poster: Image::default(),
        has_poster: false,
        backdrop_url: entry.background.as_deref().unwrap_or("").into(),
        description: "".into(),
        progress_ratio: 0.0,
        progress_label: "".into(),
        badge: "".into(),
        episode_id: "".into(),
        season: 0,
        episode: 0,
        resume_seconds: 0.0,
    }
}

pub fn progress_entry_to_card(entry: &ProgressEntry) -> MediaCardData {
    let ratio = if entry.duration > 1.0 {
        (entry.current_time / entry.duration).clamp(0.0, 1.0) as f32
    } else {
        0.0
    };
    let progress_label = if entry.duration > 1.0 {
        remaining_label(entry.duration - entry.current_time)
    } else {
        format_duration(entry.current_time)
    };
    let badge = match (entry.season, entry.episode) {
        (Some(s), Some(e)) => format!("S{s:02}E{e:02}"),
        _ => String::new(),
    };
    let episode_id = match (entry.season, entry.episode) {
        (Some(s), Some(e)) => format!("{}:{s}:{e}", entry.media_id),
        _ => entry.media_id.clone(),
    };
    MediaCardData {
        id: entry.media_id.as_str().into(),
        media_type: entry.media_type.as_str().into(),
        title: entry.name.as_str().into(),
        year: "".into(),
        rating: "".into(),
        poster_url: entry.poster.as_deref().unwrap_or("").into(),
        poster: Image::default(),
        has_poster: false,
        backdrop_url: entry.background.as_deref().unwrap_or("").into(),
        description: "".into(),
        progress_ratio: ratio,
        progress_label: progress_label.into(),
        badge: badge.into(),
        episode_id: episode_id.into(),
        season: entry.season.unwrap_or(0) as i32,
        episode: entry.episode.unwrap_or(0) as i32,
        resume_seconds: entry.current_time as f32,
    }
}

pub fn episode_to_item(
    ep: &EpisodeVideo,
    progress_map: &std::collections::HashMap<(i64, i64), (f32, bool)>,
) -> EpisodeItemData {
    let s = ep.season.unwrap_or(1);
    let e = ep.episode.unwrap_or(1);
    let released = ep
        .released
        .as_deref()
        .map(|r| r.chars().take(10).collect::<String>())
        .unwrap_or_default();
    let (progress_ratio, watched) = progress_map.get(&(s, e)).copied().unwrap_or((0.0, false));
    EpisodeItemData {
        id: ep.id.as_str().into(),
        season: s as i32,
        episode: e as i32,
        title: ep.display_title().into(),
        summary: ep.summary().into(),
        released: released.into(),
        code: format!("S{s:02}E{e:02}").into(),
        watched,
        progress_ratio,
    }
}

pub fn stream_to_item(idx: usize, item: &ResolvedStream) -> StreamItemData {
    let playable = matches!(
        item.kind,
        StreamTransportKind::Http | StreamTransportKind::Hls
    );
    let transport_label = match item.kind {
        StreamTransportKind::Http => "HTTP",
        StreamTransportKind::Hls => "HLS",
        StreamTransportKind::P2p => "P2P",
        StreamTransportKind::Youtube => "YouTube",
        StreamTransportKind::External => "Externe",
        StreamTransportKind::Unsupported => "Inconnu",
    };
    let mut addon_display = item.addon_name.clone();
    if !item.mirrored_from_addons.is_empty() {
        addon_display = format!("{addon_display} (+{})", item.mirrored_from_addons.len());
    }
    let mut audio_parts = item.parsed.video_codecs.clone();
    audio_parts.extend(item.parsed.audio_formats.clone());

    StreamItemData {
        index: idx as i32,
        title: item.parsed.clean_title.as_str().into(),
        addon_name: addon_display.into(),
        resolution: item
            .parsed
            .resolution
            .map(|r| r.label())
            .unwrap_or("")
            .into(),
        hdr: item.parsed.hdr_formats.join(" · ").into(),
        languages: item.parsed.languages.join(" · ").into(),
        audio: audio_parts.join(" · ").into(),
        size_label: item.parsed.size_label.as_deref().unwrap_or("").into(),
        seeders_label: item
            .parsed
            .seeders
            .map(|s| s.to_string())
            .unwrap_or_default()
            .into(),
        is_torbox: item.parsed.is_torbox,
        is_cached: item.parsed.is_debrid_cached == Some(true),
        is_recommended: item.is_recommended,
        playable,
        transport_label: transport_label.into(),
        debrid_label: item
            .parsed
            .debrid_label
            .clone()
            .unwrap_or_else(|| {
                if item.kind == StreamTransportKind::P2p {
                    "🧲 P2P".into()
                } else {
                    String::new()
                }
            })
            .into(),
        not_web_ready: item.parsed.not_web_ready,
    }
}

pub fn addon_to_item(addon: &LocalInstalledAddon) -> AddonItemData {
    let name = addon
        .manifest
        .get("name")
        .and_then(|v| v.as_str())
        .unwrap_or(&addon.id);
    let version = addon
        .manifest
        .get("version")
        .and_then(|v| v.as_str())
        .unwrap_or("1.0.0");
    let description = addon
        .manifest
        .get("description")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let resources_label = addon
        .manifest
        .get("resources")
        .and_then(|v| v.as_array())
        .map(|arr| {
            let mut labels: Vec<&'static str> = Vec::new();
            for item in arr {
                let raw = item
                    .as_str()
                    .or_else(|| item.get("name").and_then(|n| n.as_str()))
                    .unwrap_or("");
                let mapped = match raw {
                    "catalog" => "Catalogues",
                    "meta" => "Métadonnées",
                    "stream" => "Sources",
                    "subtitles" => "Sous-titres",
                    _ => continue,
                };
                if !labels.contains(&mapped) {
                    labels.push(mapped);
                }
            }
            labels.join(" · ")
        })
        .unwrap_or_default();
    let types_label = addon
        .manifest
        .get("types")
        .and_then(|v| v.as_array())
        .map(|arr| {
            let mut labels: Vec<&'static str> = Vec::new();
            for item in arr {
                let mapped = match item.as_str().unwrap_or("") {
                    "movie" => "Films",
                    "series" => "Séries",
                    "channel" | "tv" => "TV",
                    _ => continue,
                };
                if !labels.contains(&mapped) {
                    labels.push(mapped);
                }
            }
            labels.join(" · ")
        })
        .unwrap_or_default();
    AddonItemData {
        id: addon.id.as_str().into(),
        name: name.into(),
        version: version.into(),
        description: description.into(),
        resources_label: resources_label.into(),
        types_label: types_label.into(),
        enabled: addon.enabled,
        is_default: addon.is_default,
        has_secret: addon.has_secret_config.unwrap_or(false),
        masked_label: addon.masked_label.as_deref().unwrap_or("").into(),
        health_label: "".into(),
    }
}

/// Returns the skip button label and the time to jump to when the current chapter is an intro or recap.
pub fn skip_segment(
    chapters: &[MpvChapter],
    time_pos: f64,
    duration: f64,
) -> Option<(&'static str, f64)> {
    let idx = chapters.iter().rposition(|c| c.time <= time_pos)?;
    let title = chapters[idx].title.to_lowercase();
    let label = if ["intro", "opening", "générique d'ouverture"]
        .iter()
        .any(|k| title.contains(k))
        || title.trim() == "op"
    {
        "Passer l'intro"
    } else if ["recap", "récap", "previously", "précédemment"]
        .iter()
        .any(|k| title.contains(k))
    {
        "Passer le récap"
    } else if ["outro", "credits", "générique de fin", "ending"]
        .iter()
        .any(|k| title.contains(k))
        || title.trim() == "ed"
    {
        "Passer le générique"
    } else {
        return None;
    };
    let end = chapters.get(idx + 1).map_or(duration, |c| c.time);
    // Hide the button in the last seconds of the segment, where a skip would barely move.
    (end - time_pos > 2.0).then_some((label, end))
}

pub fn active_chapter_title(chapters: &[MpvChapter], time_pos: f64) -> String {
    let Some(idx) = chapters.iter().rposition(|c| c.time <= time_pos + 0.25) else {
        return String::new();
    };
    chapters[idx].title.trim().to_string()
}

pub fn build_stats_detail(state: &MpvPlaybackState) -> String {
    let mut lines = Vec::new();
    if let (Some(w), Some(h)) = (state.video_width, state.video_height) {
        let fps = state
            .video_fps
            .filter(|f| f.is_finite() && *f > 0.0)
            .map(|f| format!(" @ {f:.2} fps"))
            .unwrap_or_default();
        lines.push(format!("Vidéo : {w}×{h}{fps}"));
    }
    if let Some(ref vc) = state.video_codec {
        let hw = state
            .hwdec_current
            .as_deref()
            .filter(|h| !h.is_empty() && *h != "no")
            .unwrap_or("software");
        lines.push(format!("Codec : {} ({hw})", vc.to_uppercase()));
    }
    if let Some(kbps) = state.video_bitrate_kbps {
        let label = if kbps >= 1000 {
            format!("{:.1} Mb/s", kbps as f64 / 1000.0)
        } else {
            format!("{kbps} kb/s")
        };
        lines.push(format!("Débit : {label}"));
    }
    if let Some(ref ac) = state.audio_codec {
        let night = if state.night_audio { " · Nuit ON" } else { "" };
        lines.push(format!("Audio : {}{night}", ac.to_uppercase()));
    }
    lines.push(format!(
        "Buffer : {:.0} s · Dropped : {} · Ratio : {}",
        state.buffered_time.max(0.0),
        state.dropped_frames,
        state.aspect_mode
    ));
    lines.push(format!(
        "Vitesse : {:.2}x · Audio Δ {:.1}s · ST Δ {:.1}s",
        state.speed, state.audio_delay, state.sub_delay
    ));
    lines.join("\n")
}

pub fn playback_state_to_ui(
    state: &MpvPlaybackState,
    has_next_episode: bool,
    next_episode_label: &str,
    next_fallback_index: i32,
) -> PlayerStateData {
    let ratio = if state.duration > 0.5 {
        (state.time_pos / state.duration).clamp(0.0, 1.0) as f32
    } else {
        0.0
    };
    let mut tech_parts = Vec::new();
    if let (Some(w), Some(h)) = (state.video_width, state.video_height) {
        tech_parts.push(format!("{w}×{h}"));
    }
    if let Some(ref vc) = state.video_codec {
        tech_parts.push(vc.to_uppercase());
    }
    if let Some(ref ac) = state.audio_codec {
        tech_parts.push(ac.to_uppercase());
    }
    if let Some(ref hw) = state.hwdec_current {
        if hw != "no" {
            tech_parts.push(format!("HW: {hw}"));
        }
    }

    let skip = skip_segment(&state.chapters, state.time_pos, state.duration);
    let chapter_ratios: Vec<f32> = if state.duration > 0.5 {
        state
            .chapters
            .iter()
            .filter(|c| c.time > 0.5)
            .map(|c| (c.time / state.duration).clamp(0.0, 1.0) as f32)
            .collect()
    } else {
        Vec::new()
    };

    let audio_tracks: Vec<TrackItemData> = state
        .audio_tracks
        .iter()
        .map(|t| {
            let mut parts = Vec::new();
            if let Some(ref l) = t.lang {
                parts.push(l.to_uppercase());
            }
            if let Some(ref title) = t.title {
                parts.push(title.clone());
            }
            if let Some(ref c) = t.codec {
                parts.push(c.clone());
            }
            if let Some(ref ch) = t.channels {
                parts.push(ch.clone());
            }
            let label = if parts.is_empty() {
                format!("Piste audio {}", t.id)
            } else {
                parts.join(" · ")
            };
            TrackItemData {
                id: t.id as i32,
                label: label.into(),
                selected: t.selected,
            }
        })
        .collect();

    let subtitle_tracks: Vec<TrackItemData> = state
        .subtitle_tracks
        .iter()
        .map(|t| {
            let mut parts = Vec::new();
            if let Some(ref l) = t.lang {
                parts.push(l.to_uppercase());
            }
            if let Some(ref title) = t.title {
                parts.push(title.clone());
            }
            if t.external {
                parts.push("Externe".into());
            }
            if t.forced {
                parts.push("Forcé".into());
            }
            let label = if parts.is_empty() {
                format!("Sous-titre {}", t.id)
            } else {
                parts.join(" · ")
            };
            TrackItemData {
                id: t.id as i32,
                label: label.into(),
                selected: t.selected,
            }
        })
        .collect();

    PlayerStateData {
        status: state.status.as_str().into(),
        title: state.title.as_str().into(),
        video_ready: state.video_ready,
        time_pos: state.time_pos as f32,
        duration: state.duration as f32,
        time_label: format_duration(state.time_pos).into(),
        duration_label: format_duration(state.duration).into(),
        progress_ratio: ratio,
        buffered_ratio: compute_buffered_ratio(state.buffered_time, state.duration),
        paused: state.paused,
        buffering: state.buffering,
        cache_percent: state.cache_percent.unwrap_or(0) as i32,
        volume: state.volume as i32,
        muted: state.muted,
        speed: state.speed as f32,
        sub_delay: state.sub_delay as f32,
        audio_delay: state.audio_delay as f32,
        sub_scale: state.sub_scale as f32,
        sub_pos: state.sub_pos as i32,
        aspect_mode: state.aspect_mode.as_str().into(),
        night_audio: state.night_audio,
        current_chapter: active_chapter_title(&state.chapters, state.time_pos).into(),
        stats_detail: build_stats_detail(state).into(),
        has_chapters: !state.chapters.is_empty(),
        next_fallback_index,
        tech_summary: tech_parts.join(" · ").into(),
        error: state.error.as_deref().unwrap_or("").into(),
        install_hint: state.install_hint.as_deref().unwrap_or("").into(),
        audio_tracks: ModelRc::from(Rc::new(VecModel::from(audio_tracks))),
        subtitle_tracks: ModelRc::from(Rc::new(VecModel::from(subtitle_tracks))),
        active_audio_id: state.active_audio_id.unwrap_or(-1) as i32,
        active_subtitle_id: state.active_subtitle_id.unwrap_or(-1) as i32,
        has_next_episode,
        next_episode_label: next_episode_label.into(),
        skip_label: skip.map_or("", |(l, _)| l).into(),
        skip_target: skip.map_or(0.0, |(_, t)| t as f32),
        chapter_ratios: ModelRc::from(Rc::new(VecModel::from(chapter_ratios))),
    }
}

pub fn settings_to_ui(
    settings: &UserSettings,
    mpv_info: &MpvBinaryInfo,
    config_path: &Path,
    data_path: &Path,
) -> SettingsData {
    SettingsData {
        preferred_quality: settings.preferred_quality.as_str().into(),
        default_audio_language: settings.default_audio_language.as_str().into(),
        default_subtitle_language: settings.default_subtitle_language.as_str().into(),
        subtitle_scale: settings.subtitle_scale as i32,
        subtitle_color: settings.subtitle_color.as_str().into(),
        subtitle_pos: settings.subtitle_pos as i32,
        buffer_profile: settings.buffer_profile.as_str().into(),
        auto_play_next_episode: settings.auto_play_next_episode,
        auto_skip_intro: settings.auto_skip_intro,
        delete_watched_downloads: settings.delete_watched_downloads,
        respect_addon_order: settings.respect_addon_order,
        max_stream_size_gb: settings.max_stream_size_gb as i32,
        exclude_hdr: settings.exclude_hdr,
        exclude_cam: settings.exclude_cam,
        oled_theme: settings.oled_theme,
        accent_index: settings.accent_index.clamp(0, 4) as i32,
        hardware_decoding: settings.hardware_decoding.as_str().into(),
        hdr_tone_mapping: settings.hdr_tone_mapping,
        desktop_notifications: settings.desktop_notifications,
        discord_presence: settings.discord_presence,
        discord_client_id: settings.discord_client_id.as_str().into(),
        interface_zoom: settings.interface_zoom as i32,
        show_spotlight: settings.show_spotlight,
        spotlight_catalog: settings.spotlight_catalog.as_str().into(),
        libmpv_available: mpv_info.available,
        libmpv_path: mpv_info.binary_path.as_deref().unwrap_or("").into(),
        libmpv_hint: mpv_info.install_hint.as_str().into(),
        config_path: config_path.to_string_lossy().as_ref().into(),
        data_path: data_path.to_string_lossy().as_ref().into(),
    }
}

pub fn friend_to_ui(friend: &watchr_shared::friends::Friend) -> crate::FriendItemData {
    use watchr_shared::friends::FriendStatus;
    let status = match friend.status {
        FriendStatus::Accepted => "accepted",
        FriendStatus::PendingIncoming => "pending_incoming",
        FriendStatus::PendingOutgoing => "pending_outgoing",
        FriendStatus::Blocked => "blocked",
    };
    let activity = friend
        .activity
        .as_ref()
        .map(|a| match (a.season, a.episode) {
            (Some(s), Some(e)) => format!("Regarde {} · S{s:02}E{e:02}", a.name),
            _ => format!("Regarde {}", a.name),
        })
        .unwrap_or_default();
    crate::FriendItemData {
        user_id: i32::try_from(friend.user_id).unwrap_or(0),
        username: friend.username.as_str().into(),
        friend_code: friend.friend_code.as_str().into(),
        status: status.into(),
        online: friend.online,
        activity: activity.into(),
        initial: initial_of(&friend.username).into(),
        color: avatar_color(friend.avatar_color.as_deref(), &friend.username),
    }
}

pub fn initial_of(name: &str) -> String {
    name.chars()
        .next()
        .map(|c| c.to_uppercase().collect())
        .unwrap_or_default()
}

/// Colours offered for avatars; also the fallback, picked from the username.
pub const AVATAR_COLORS: [&str; 8] = [
    "#FF5A1F", "#A855F7", "#3B82F6", "#10B981", "#F59E0B", "#EC4899", "#14B8A6", "#64748B",
];

fn parse_hex(hex: &str) -> Option<slint::Color> {
    let h = hex.strip_prefix('#').filter(|h| h.len() == 6)?;
    let v = u32::from_str_radix(h, 16).ok()?;
    Some(slint::Color::from_rgb_u8(
        (v >> 16) as u8,
        (v >> 8) as u8,
        v as u8,
    ))
}

/// The chosen colour, or a stable one derived from the username.
pub fn avatar_color(chosen: Option<&str>, username: &str) -> slint::Color {
    chosen.and_then(parse_hex).unwrap_or_else(|| {
        let sum: usize = username.bytes().map(usize::from).sum();
        parse_hex(AVATAR_COLORS[sum % AVATAR_COLORS.len()]).unwrap_or_default()
    })
}

/// "à l'instant", "il y a 5 min", "il y a 3 h", "il y a 2 j".
pub fn time_ago(then_ms: i64, now_ms: i64) -> String {
    let mins = (now_ms - then_ms).max(0) / 60_000;
    match mins {
        0 => "à l'instant".into(),
        1..=59 => format!("il y a {mins} min"),
        60..=1439 => format!("il y a {} h", mins / 60),
        _ => format!("il y a {} j", mins / 1440),
    }
}

#[cfg(test)]
mod social_tests {
    use super::*;

    #[test]
    fn avatar_colors_and_time_ago() {
        assert_eq!(
            avatar_color(Some("#FF0000"), "x"),
            slint::Color::from_rgb_u8(255, 0, 0)
        );
        assert_eq!(avatar_color(Some("bad"), "neo"), avatar_color(None, "neo"));
        assert_eq!(initial_of("élise"), "É");
        assert_eq!(time_ago(0, 30_000), "à l'instant");
        assert_eq!(time_ago(0, 5 * 60_000), "il y a 5 min");
        assert_eq!(time_ago(0, 3 * 3_600_000), "il y a 3 h");
        assert_eq!(time_ago(0, 2 * 86_400_000), "il y a 2 j");
        assert_eq!(remaining_label(42.0 * 60.0), "42 min restantes");
        assert_eq!(remaining_label(65.0 * 60.0), "1 h 05 restantes");
        assert_eq!(remaining_label(10.0), "Bientôt fini");
    }
}

pub fn server_to_ui(
    session: &crate::core::models::WatchrServerSettings,
    status_message: &str,
    busy: bool,
) -> crate::ServerStateData {
    use chrono::TimeZone;
    let last_sync = (session.last_sync_ms > 0)
        .then(|| {
            chrono::Local
                .timestamp_millis_opt(session.last_sync_ms)
                .single()
        })
        .flatten()
        .map(|t| format!("Dernière synchronisation : {}", t.format("%d/%m à %H:%M")))
        .unwrap_or_default();
    crate::ServerStateData {
        connected: session.is_connected(),
        busy,
        url: session.url.as_str().into(),
        username: session.username.as_str().into(),
        password: SharedString::default(),
        friend_code: session.friend_code.as_str().into(),
        last_sync: last_sync.into(),
        status_message: status_message.into(),
        is_admin: session.is_connected() && session.is_admin(),
        can_manage_addons: session.can_manage_addons(),
        totp_enabled: session.totp_enabled,
        needs_totp: false,
        totp_code: SharedString::default(),
        totp_secret: SharedString::default(),
        totp_uri: SharedString::default(),
        initial: session
            .username
            .chars()
            .next()
            .map(|c| c.to_uppercase().to_string())
            .unwrap_or_default()
            .into(),
    }
}

pub fn trakt_to_ui(settings: &UserSettings, status_message: &str) -> TraktStateData {
    let t = &settings.trakt;
    let connected = t.enabled && !t.access_token.trim().is_empty();
    TraktStateData {
        enabled: t.enabled,
        connected,
        username: t.username.as_str().into(),
        client_id: t.client_id.as_str().into(),
        client_secret: t.client_secret.as_str().into(),
        user_code: SharedString::default(),
        verification_url: SharedString::default(),
        status_message: status_message.into(),
    }
}

pub fn string_model(items: &[String]) -> slint::ModelRc<slint::SharedString> {
    slint::ModelRc::from(std::rc::Rc::new(slint::VecModel::from(
        items
            .iter()
            .map(slint::SharedString::from)
            .collect::<Vec<_>>(),
    )))
}

fn compute_buffered_ratio(buffered_time: f64, duration: f64) -> f32 {
    if duration > 0.0 && duration.is_finite() && buffered_time.is_finite() {
        (buffered_time / duration).clamp(0.0, 1.0) as f32
    } else {
        0.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ch(time: f64, title: &str) -> MpvChapter {
        MpvChapter {
            time,
            title: title.into(),
        }
    }

    #[test]
    fn skip_segment_targets_end_of_intro_or_recap_only() {
        let chapters = [
            ch(0.0, "Recap"),
            ch(60.0, "Opening"),
            ch(150.0, "Episode"),
            ch(1300.0, "Ending"),
        ];
        assert_eq!(
            skip_segment(&chapters, 10.0, 1400.0),
            Some(("Passer le récap", 60.0))
        );
        assert_eq!(
            skip_segment(&chapters, 70.0, 1400.0),
            Some(("Passer l'intro", 150.0))
        );
        assert_eq!(skip_segment(&chapters, 149.0, 1400.0), None);
        assert_eq!(skip_segment(&chapters, 500.0, 1400.0), None);
        assert_eq!(
            skip_segment(&[ch(0.0, "Intro")], 5.0, 90.0),
            Some(("Passer l'intro", 90.0))
        );
        assert_eq!(skip_segment(&[], 5.0, 90.0), None);
    }

    #[test]
    fn formats_mm_ss_and_hh_mm_ss() {
        assert_eq!(format_duration(0.0), "00:00");
        assert_eq!(format_duration(125.9), "02:05");
        assert_eq!(format_duration(3661.0), "01:01:01");
    }

    #[test]
    fn compute_buffered_ratio_clamps_and_guards_invalid_values() {
        assert_eq!(compute_buffered_ratio(300.0, 600.0), 0.5);
        assert_eq!(compute_buffered_ratio(900.0, 600.0), 1.0);
        assert_eq!(compute_buffered_ratio(-10.0, 600.0), 0.0);
        assert_eq!(compute_buffered_ratio(120.0, 0.0), 0.0);
        assert_eq!(compute_buffered_ratio(f64::NAN, 600.0), 0.0);
        assert_eq!(compute_buffered_ratio(120.0, f64::INFINITY), 0.0);
    }
}
