use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Arc;

#[derive(Debug, Clone)]
pub enum PlayerEvent {
    State(MpvPlaybackState),
    Closed(MpvPlaybackState),
}

pub type PlayerEventCallback = Arc<dyn Fn(PlayerEvent) + Send + Sync>;
pub type RedrawCallback = Arc<dyn Fn() + Send + Sync>;

pub const SUB_SCALE_MIN: f64 = 0.5;
pub const SUB_SCALE_MAX: f64 = 2.5;

pub fn clamp_sub_scale(scale: f64) -> f64 {
    if scale.is_finite() {
        scale.clamp(SUB_SCALE_MIN, SUB_SCALE_MAX)
    } else {
        1.0
    }
}

pub fn is_subtitles_disabled(slang: Option<&str>) -> bool {
    matches!(
        slang.map(|s| s.trim().to_ascii_lowercase()).as_deref(),
        Some("" | "no" | "off")
    )
}

pub fn next_aspect_mode(current: &str) -> (&'static str, &'static str, &'static str) {
    match current {
        "auto" => ("16:9", "16:9", "0"),
        "16:9" => ("21:9", "-1", "1.0"),
        "21:9" => ("4:3", "4:3", "0"),
        _ => ("auto", "-1", "0"),
    }
}

pub fn resolve_chapter_seek_target(
    chapters: &[MpvChapter],
    time_pos: f64,
    delta: i32,
) -> Option<f64> {
    if chapters.is_empty() || delta == 0 {
        return None;
    }
    let current_idx = chapters.iter().rposition(|c| c.time <= time_pos + 0.25);
    if delta > 0 {
        let next_idx = match current_idx {
            Some(i) => i + 1,
            None => 0,
        };
        chapters.get(next_idx).map(|c| c.time.max(0.0))
    } else {
        let idx = current_idx?;
        if time_pos - chapters[idx].time > 3.0 {
            Some(chapters[idx].time.max(0.0))
        } else if idx > 0 {
            Some(chapters[idx - 1].time.max(0.0))
        } else {
            Some(0.0)
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MpvBinaryInfo {
    pub available: bool,
    pub binary_path: Option<String>,
    pub platform: String,
    pub install_hint: String,
    pub engine: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MpvChapter {
    pub time: f64,
    pub title: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MpvTrackInfo {
    pub id: i64,
    #[serde(rename = "type")]
    pub track_type: String,
    pub title: Option<String>,
    pub lang: Option<String>,
    pub codec: Option<String>,
    pub channels: Option<String>,
    pub selected: bool,
    pub external: bool,
    pub default_track: bool,
    pub forced: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MpvExternalSubtitle {
    pub url: String,
    pub title: Option<String>,
    pub lang: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MpvOpenRequest {
    pub url: String,
    pub title: String,
    pub start_time: Option<f64>,
    pub headers: Option<HashMap<String, String>>,
    pub subtitles: Option<Vec<MpvExternalSubtitle>>,
    #[serde(default)]
    pub local_subtitles: Vec<String>,
    pub external_window: Option<bool>,
    pub alang: Option<String>,
    pub slang: Option<String>,
    pub sub_scale: Option<f64>,
    pub sub_color: Option<String>,
    pub sub_pos: Option<i64>,
    pub buffer_profile: Option<String>,
    pub hwdec: Option<String>,
    pub tone_mapping: Option<bool>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MpvPlaybackState {
    pub status: String,
    pub title: String,
    pub video_ready: bool,
    pub time_pos: f64,
    pub duration: f64,
    pub paused: bool,
    pub buffering: bool,
    pub cache_percent: Option<i64>,
    pub buffered_time: f64,
    pub volume: i64,
    pub muted: bool,
    pub speed: f64,
    pub sub_delay: f64,
    pub audio_delay: f64,
    pub sub_scale: f64,
    pub sub_pos: i64,
    pub video_codec: Option<String>,
    pub audio_codec: Option<String>,
    pub video_width: Option<i64>,
    pub video_height: Option<i64>,
    pub video_fps: Option<f64>,
    pub hwdec_current: Option<String>,
    pub dropped_frames: i64,
    pub video_bitrate_kbps: Option<i64>,
    pub aspect_mode: String,
    pub night_audio: bool,
    pub audio_tracks: Vec<MpvTrackInfo>,
    pub subtitle_tracks: Vec<MpvTrackInfo>,
    pub active_audio_id: Option<i64>,
    pub active_subtitle_id: Option<i64>,
    pub chapters: Vec<MpvChapter>,
    pub eof_reached: bool,
    pub error: Option<String>,
    pub install_hint: Option<String>,
}

impl Default for MpvPlaybackState {
    fn default() -> Self {
        Self {
            status: "idle".into(),
            title: String::new(),
            video_ready: false,
            time_pos: 0.0,
            duration: 0.0,
            paused: false,
            buffering: false,
            cache_percent: None,
            buffered_time: 0.0,
            volume: 100,
            muted: false,
            speed: 1.0,
            sub_delay: 0.0,
            audio_delay: 0.0,
            sub_scale: 1.0,
            sub_pos: 100,
            video_codec: None,
            audio_codec: None,
            video_width: None,
            video_height: None,
            video_fps: None,
            hwdec_current: None,
            dropped_frames: 0,
            video_bitrate_kbps: None,
            aspect_mode: "auto".into(),
            night_audio: false,
            audio_tracks: Vec::new(),
            subtitle_tracks: Vec::new(),
            active_audio_id: None,
            active_subtitle_id: None,
            chapters: Vec::new(),
            eof_reached: false,
            error: None,
            install_hint: None,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MpvActionResult {
    pub ok: bool,
    pub error: Option<String>,
    pub install_hint: Option<String>,
    pub state: Option<MpvPlaybackState>,
}
