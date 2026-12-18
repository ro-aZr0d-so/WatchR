//! Desktop integration: MPRIS media controls (Linux), Discord presence and OS notifications.
//! Each integration runs on its own thread and only receives snapshots, so a missing
//! D-Bus session or a closed Discord never blocks playback.

#[cfg(not(target_os = "android"))]
use std::sync::mpsc::RecvTimeoutError;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Mutex;
#[cfg(not(target_os = "android"))]
use std::time::Duration;

#[derive(Debug, Clone, PartialEq)]
pub struct NowPlaying {
    pub title: String,
    /// "S01E02 · Episode title" for series, empty for films.
    pub subtitle: String,
    pub poster: Option<String>,
    pub duration: f64,
    pub position: f64,
    pub paused: bool,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum MediaCommand {
    PlayPause,
    Play,
    Pause,
    Next,
    SeekRelative(f64),
    SeekAbsolute(f64),
    Raise,
}

pub type CommandSink = std::sync::Arc<dyn Fn(MediaCommand) + Send + Sync>;

pub struct Desktop {
    #[cfg(target_os = "linux")]
    mpris: Option<tokio::sync::mpsc::UnboundedSender<Option<NowPlaying>>>,
    discord: Mutex<Option<(String, Sender<Option<NowPlaying>>)>>,
    last: Mutex<Option<NowPlaying>>,
}

impl Desktop {
    pub fn start(on_command: CommandSink) -> Self {
        #[cfg(not(target_os = "linux"))]
        let _ = on_command;
        Self {
            #[cfg(target_os = "linux")]
            mpris: mpris::spawn(on_command),
            discord: Mutex::new(None),
            last: Mutex::new(None),
        }
    }

    /// Publishes what is playing (`None` once playback stops) to every running integration.
    pub fn publish(&self, now: Option<NowPlaying>) {
        if let Ok(mut last) = self.last.lock() {
            if *last == now {
                return;
            }
            last.clone_from(&now);
        }
        #[cfg(target_os = "linux")]
        if let Some(tx) = &self.mpris {
            let _ = tx.send(now.clone());
        }
        if let Ok(guard) = self.discord.lock() {
            if let Some((_, tx)) = guard.as_ref() {
                let _ = tx.send(now);
            }
        }
    }

    /// Starts, restarts or stops the Discord presence; `None` or an empty id disables it.
    pub fn set_discord(&self, client_id: Option<&str>) {
        #[cfg(target_os = "android")]
        {
            let _ = client_id;
            return;
        }
        #[cfg(not(target_os = "android"))]
        {
            let client_id = client_id
                .map(str::trim)
                .filter(|id| is_discord_client_id(id));
            let Ok(mut guard) = self.discord.lock() else {
                return;
            };
            if guard.as_ref().map(|(id, _)| id.as_str()) == client_id {
                return;
            }
            // Dropping the sender ends the previous thread, which clears its activity.
            *guard = client_id.map(|id| {
                let (tx, rx) = mpsc::channel();
                let current = self.last.lock().ok().and_then(|l| l.clone());
                let _ = tx.send(current);
                let owned = id.to_string();
                std::thread::Builder::new()
                    .name("watchr-discord".into())
                    .spawn(move || discord::run(&owned, rx))
                    .ok();
                (id.to_string(), tx)
            });
        }
    }
}

/// Discord application ids are numeric snowflakes.
fn is_discord_client_id(id: &str) -> bool {
    (15..=21).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_digit())
}

/// Shows an OS notification without blocking the caller; failures are only logged.
pub fn notify(summary: &str, body: &str) {
    #[cfg(target_os = "android")]
    {
        let _ = (summary, body);
        return;
    }
    #[cfg(not(target_os = "android"))]
    {
        let (summary, body) = (summary.to_string(), body.to_string());
        std::thread::spawn(move || {
            if let Err(err) = notify_rust::Notification::new()
                .appname("WatchR")
                .summary(&summary)
                .body(&body)
                .icon("watchr")
                .show()
            {
                tracing::debug!("Notification système impossible : {err}");
            }
        });
    }
}

#[cfg(target_os = "linux")]
mod mpris {
    use super::{CommandSink, MediaCommand, NowPlaying};
    use mpris_server::{Metadata, PlaybackStatus, Player, Time, TrackId};

    pub fn spawn(
        on_command: CommandSink,
    ) -> Option<tokio::sync::mpsc::UnboundedSender<Option<NowPlaying>>> {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        std::thread::Builder::new()
            .name("watchr-mpris".into())
            .spawn(move || {
                let rt = match tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                {
                    Ok(rt) => rt,
                    Err(err) => return tracing::warn!("MPRIS indisponible : {err}"),
                };
                let local = tokio::task::LocalSet::new();
                if let Err(err) = local.block_on(&rt, serve(on_command, rx)) {
                    tracing::warn!("MPRIS indisponible : {err}");
                }
            })
            .ok()?;
        Some(tx)
    }

    async fn serve(
        on_command: CommandSink,
        mut rx: tokio::sync::mpsc::UnboundedReceiver<Option<NowPlaying>>,
    ) -> mpris_server::zbus::Result<()> {
        let player = Player::builder("WatchR")
            .identity("WatchR")
            .desktop_entry("watchr-rust")
            .can_raise(true)
            .can_play(true)
            .can_pause(true)
            .can_seek(true)
            .can_go_next(true)
            .can_control(true)
            .build()
            .await?;
        let bind = |cmd: MediaCommand| {
            let sink = on_command.clone();
            move |_: &Player| sink(cmd)
        };
        player.connect_play_pause(bind(MediaCommand::PlayPause));
        player.connect_play(bind(MediaCommand::Play));
        player.connect_pause(bind(MediaCommand::Pause));
        player.connect_next(bind(MediaCommand::Next));
        player.connect_raise(bind(MediaCommand::Raise));
        let sink = on_command.clone();
        player.connect_seek(move |_, offset| {
            sink(MediaCommand::SeekRelative(offset.as_micros() as f64 / 1e6))
        });
        let sink = on_command.clone();
        player.connect_set_position(move |_, _, pos| {
            sink(MediaCommand::SeekAbsolute(pos.as_micros() as f64 / 1e6));
        });
        tokio::task::spawn_local(player.run());

        let mut shown: Option<(String, String)> = None;
        while let Some(now) = rx.recv().await {
            let Some(now) = now else {
                shown = None;
                player.set_metadata(Metadata::new()).await?;
                player.set_playback_status(PlaybackStatus::Stopped).await?;
                continue;
            };
            player.set_position(Time::from_millis((now.position * 1000.0) as i64));
            let key = (now.title.clone(), now.subtitle.clone());
            if shown.as_ref() != Some(&key) {
                let mut meta = Metadata::builder()
                    .trackid(
                        TrackId::try_from("/org/watchr/track/current").unwrap_or(TrackId::NO_TRACK),
                    )
                    .title(if now.subtitle.is_empty() {
                        now.title.clone()
                    } else {
                        now.subtitle.clone()
                    })
                    .album(now.title.clone())
                    .artist([now.title.clone()])
                    .length(Time::from_millis((now.duration * 1000.0) as i64));
                if let Some(poster) = now.poster.clone().filter(|p| p.starts_with("http")) {
                    meta = meta.art_url(poster);
                }
                player.set_metadata(meta.build()).await?;
                shown = Some(key);
            }
            let status = if now.paused {
                PlaybackStatus::Paused
            } else {
                PlaybackStatus::Playing
            };
            if player.playback_status() != status {
                player.set_playback_status(status).await?;
            }
        }
        Ok(())
    }
}

#[cfg(not(target_os = "android"))]
mod discord {
    use super::{Duration, NowPlaying, Receiver, RecvTimeoutError};
    use discord_rich_presence::activity::{Activity, ActivityType, Assets, Timestamps};
    use discord_rich_presence::{DiscordIpc, DiscordIpcClient};

    /// Discord accepts about 5 updates per 20 s; only title, pause and seeks trigger one.
    const MIN_INTERVAL: Duration = Duration::from_secs(4);

    pub fn run(client_id: &str, rx: Receiver<Option<NowPlaying>>) {
        let mut client = DiscordIpcClient::new(client_id);
        let mut connected = false;
        let mut pending: Option<Option<NowPlaying>> = None;
        let mut sent: Option<(String, String, bool, i64)> = None;
        let mut last_sent = std::time::Instant::now() - MIN_INTERVAL;
        loop {
            match rx.recv_timeout(Duration::from_secs(2)) {
                Ok(now) => pending = Some(now),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break,
            }
            if last_sent.elapsed() < MIN_INTERVAL {
                continue;
            }
            let Some(now) = pending.take() else { continue };
            if !connected {
                connected = client.connect().is_ok();
                if !connected {
                    pending = Some(now); // Discord not running yet: retry on the next tick.
                    continue;
                }
                sent = None;
            }
            let started_at = now
                .as_ref()
                .map(|n| chrono::Utc::now().timestamp_millis() - (n.position * 1000.0) as i64);
            let key = now.as_ref().map(|n| {
                (
                    n.title.clone(),
                    n.subtitle.clone(),
                    n.paused,
                    started_at.unwrap_or(0) / 10_000,
                )
            });
            if key == sent {
                continue;
            }
            let result = match &now {
                Some(n) => {
                    let mut activity = Activity::new()
                        .activity_type(ActivityType::Watching)
                        .details(n.title.as_str());
                    if !n.subtitle.is_empty() {
                        activity = activity.state(n.subtitle.as_str());
                    } else if n.paused {
                        activity = activity.state("En pause");
                    }
                    if !n.paused {
                        activity =
                            activity.timestamps(Timestamps::new().start(started_at.unwrap_or(0)));
                    }
                    if let Some(poster) = n.poster.as_deref().filter(|p| p.starts_with("https://"))
                    {
                        activity = activity.assets(
                            Assets::new()
                                .large_image(poster)
                                .large_text(n.title.as_str()),
                        );
                    }
                    client.set_activity(activity)
                }
                None => client.clear_activity(),
            };
            last_sent = std::time::Instant::now();
            if result.is_ok() {
                sent = key;
            } else {
                connected = false;
                pending = Some(now);
            }
        }
        if connected {
            let _ = client.clear_activity();
            let _ = client.close();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discord_client_id_must_be_a_snowflake() {
        assert!(is_discord_client_id("1234567890123456789"));
        assert!(!is_discord_client_id(""));
        assert!(!is_discord_client_id("12345"));
        assert!(!is_discord_client_id("12345678901234567a9"));
    }
}
