//! Serverless P2P Watch Party over direct WebSocket.
//!
//! One peer acts as the embedded room host (binding an ephemeral TCP port and
//! generating a secret token encoded in a `WRP2P-...` invite code). Guests
//! connect directly over LAN, Tailscale or port-forwarding without needing
//! `watchr-server`. Only playback state, chat and reactions travel.

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use futures_util::{SinkExt, StreamExt};
use ring::aead::{Aad, LessSafeKey, Nonce, UnboundKey, CHACHA20_POLY1305, NONCE_LEN};
use ring::hkdf::{Salt, HKDF_SHA256};
use ring::rand::{SecureRandom, SystemRandom};
use std::collections::HashMap;
use std::net::{Ipv4Addr, UdpSocket};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, oneshot, Semaphore};
use tokio_tungstenite::tungstenite::Message;
use watchr_shared::ws::{
    ClientEvent, ControlMode, Participant, ParticipantStatus, RoomMedia, RoomState, ServerEvent,
};

const CODE_PREFIX: &str = "WRP2P-";
const P2P_ENC_PREFIX: &str = "enc:v1:";
const P2P_ENC_CONTEXT: &[u8] = b"watchr-p2p-v1";
const P2P_ENC_SALT: &[u8] = b"watchr-p2p-key-salt";
const MAX_PEERS: usize = 16;
const MAX_PRE_AUTH_CONNS: usize = 32;
const REMOTE_QUEUE_CAPACITY: usize = 64;
const MAX_FRAME_BYTES: usize = 24 * 1024;
const MAX_CHAT_CHARS: usize = 400;
const DRIFT_TOLERANCE_SECS: f64 = 0.25;
const CHATTY_PER_SEC: u32 = 5;
const BUFFERING_WINDOW: Duration = Duration::from_secs(10);
const BUFFERING_PER_WINDOW: u32 = 10;

#[derive(Clone)]
struct P2pCipher([u8; 32]);

impl P2pCipher {
    fn derive(token: &str) -> Result<Self, String> {
        let salt = Salt::new(HKDF_SHA256, P2P_ENC_SALT);
        let prk = salt.extract(token.as_bytes());
        let okm = prk
            .expand(&[P2P_ENC_CONTEXT], HKDF_SHA256)
            .map_err(|_| "Échec dérivation clé P2P".to_string())?;
        let mut key = [0u8; 32];
        okm.fill(&mut key)
            .map_err(|_| "Échec remplissage clé P2P".to_string())?;
        Ok(Self(key))
    }

    fn seal(&self, plaintext: &str) -> Result<String, String> {
        let mut nonce_bytes = [0u8; NONCE_LEN];
        SystemRandom::new()
            .fill(&mut nonce_bytes)
            .map_err(|_| "Échec génération nonce P2P".to_string())?;
        let unbound = UnboundKey::new(&CHACHA20_POLY1305, &self.0)
            .map_err(|_| "Échec init chiffrement P2P".to_string())?;
        let key = LessSafeKey::new(unbound);
        let mut buf = plaintext.as_bytes().to_vec();
        key.seal_in_place_append_tag(
            Nonce::assume_unique_for_key(nonce_bytes),
            Aad::from(P2P_ENC_CONTEXT),
            &mut buf,
        )
        .map_err(|_| "Échec chiffrement trame P2P".to_string())?;
        let mut combined = Vec::with_capacity(NONCE_LEN + buf.len());
        combined.extend_from_slice(&nonce_bytes);
        combined.extend_from_slice(&buf);
        Ok(format!(
            "{P2P_ENC_PREFIX}{}",
            URL_SAFE_NO_PAD.encode(combined)
        ))
    }

    fn open(&self, frame: &str) -> Result<String, String> {
        let encoded = frame
            .strip_prefix(P2P_ENC_PREFIX)
            .ok_or_else(|| "Trame P2P non chiffrée refusée.".to_string())?;
        let mut bytes = URL_SAFE_NO_PAD
            .decode(encoded)
            .map_err(|_| "Trame P2P illisible.".to_string())?;
        if bytes.len() < NONCE_LEN {
            return Err("Trame P2P tronquée.".into());
        }
        let (nonce_slice, ciphertext) = bytes.split_at_mut(NONCE_LEN);
        let nonce_bytes: [u8; NONCE_LEN] = nonce_slice
            .try_into()
            .map_err(|_| "Nonce P2P invalide.".to_string())?;
        let unbound = UnboundKey::new(&CHACHA20_POLY1305, &self.0)
            .map_err(|_| "Échec init déchiffrement P2P".to_string())?;
        let key = LessSafeKey::new(unbound);
        let plain = key
            .open_in_place(
                Nonce::assume_unique_for_key(nonce_bytes),
                Aad::from(P2P_ENC_CONTEXT),
                ciphertext,
            )
            .map_err(|_| "Authentification trame P2P échouée.".to_string())?;
        String::from_utf8(plain.to_vec()).map_err(|_| "Trame P2P UTF-8 invalide.".to_string())
    }
}

struct FixedThrottle {
    period: Duration,
    limit: u32,
    window: Option<Instant>,
    count: u32,
}

impl FixedThrottle {
    fn new(period: Duration, limit: u32) -> Self {
        Self {
            period,
            limit,
            window: None,
            count: 0,
        }
    }

    fn allow(&mut self, now: Instant) -> bool {
        match self.window {
            Some(start) if now.duration_since(start) < self.period => {}
            _ => {
                self.window = Some(now);
                self.count = 0;
            }
        }
        self.count += 1;
        self.count <= self.limit
    }
}

enum PeerSink {
    Local(mpsc::UnboundedSender<ServerEvent>),
    Remote(mpsc::Sender<ServerEvent>),
}

impl PeerSink {
    fn send(&self, ev: ServerEvent) {
        match self {
            Self::Local(tx) => {
                let _ = tx.send(ev);
            }
            Self::Remote(tx) => {
                let _ = tx.try_send(ev);
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct P2pTarget {
    pub host: String,
    pub port: u16,
    pub token: String,
}

pub struct P2pSessionHandle {
    pub invite_code: String,
    pub local_user_id: i64,
    pub outbound_tx: mpsc::Sender<ClientEvent>,
    pub stop_tx: oneshot::Sender<()>,
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn random_token_hex() -> Result<String, String> {
    let mut bytes = [0u8; 16];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| "Échec génération du jeton P2P".to_string())?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

/// True when `ip` lies in Tailscale's CGNAT range (`100.64.0.0/10`).
pub fn is_tailscale_ipv4(ip: Ipv4Addr) -> bool {
    let octets = ip.octets();
    octets[0] == 100 && (octets[1] & 0b1100_0000) == 64
}

/// Detects the machine's Tailscale IPv4 address (`100.64.0.0/10`) without sending packets.
pub fn detect_tailscale_ip() -> Option<String> {
    let sock = UdpSocket::bind("0.0.0.0:0").ok()?;
    sock.connect("100.100.100.100:53").ok()?;
    match sock.local_addr().ok()?.ip() {
        std::net::IpAddr::V4(ip) if is_tailscale_ipv4(ip) => Some(ip.to_string()),
        _ => None,
    }
}

/// Detects the machine's outbound LAN/VPN IPv4 address without sending packets.
pub fn detect_local_ip() -> Option<String> {
    let sock = UdpSocket::bind("0.0.0.0:0").ok()?;
    sock.connect("1.1.1.1:80").ok()?;
    Some(sock.local_addr().ok()?.ip().to_string())
}

/// Prefers Tailscale IPv4 when available, otherwise falls back to the default LAN IPv4.
pub fn detect_preferred_ip() -> Option<String> {
    detect_tailscale_ip().or_else(detect_local_ip)
}

pub fn encode_p2p_code(host: &str, port: u16, token: &str) -> String {
    let payload = format!("{host}:{port}#{token}");
    format!(
        "{CODE_PREFIX}{}",
        URL_SAFE_NO_PAD.encode(payload.as_bytes())
    )
}

/// Parses `WRP2P-<base64url>`, `host:port#token`, or `ws://host:port#token`.
pub fn decode_p2p_code(raw: &str) -> Result<P2pTarget, String> {
    let trimmed = raw.trim();
    let decoded = if let Some(rest) = trimmed
        .strip_prefix(CODE_PREFIX)
        .or_else(|| trimmed.strip_prefix("wrp2p-"))
    {
        let bytes = URL_SAFE_NO_PAD
            .decode(rest.trim())
            .map_err(|_| "Code Watch Party P2P invalide.".to_string())?;
        String::from_utf8(bytes).map_err(|_| "Code Watch Party P2P illisible.".to_string())?
    } else if let Some(rest) = trimmed.strip_prefix("ws://") {
        rest.to_string()
    } else if trimmed.contains('#') && trimmed.contains(':') {
        trimmed.to_string()
    } else {
        return Err("Format de code P2P non reconnu.".into());
    };

    let (addr_part, token_part) = decoded
        .split_once('#')
        .ok_or_else(|| "Jeton P2P manquant dans le code.".to_string())?;
    let token = token_part.trim();
    if token.len() < 8 || !token.chars().all(|c| c.is_ascii_alphanumeric()) {
        return Err("Jeton P2P invalide.".into());
    }
    let (host_raw, port_raw) = addr_part
        .rsplit_once(':')
        .ok_or_else(|| "Port P2P manquant dans le code.".to_string())?;
    let host = host_raw.trim().trim_matches(|c| c == '[' || c == ']');
    if host.is_empty()
        || host
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || matches!(c, '/' | '?' | '@'))
    {
        return Err("Hôte P2P invalide.".into());
    }
    let port: u16 = port_raw
        .trim()
        .parse()
        .map_err(|_| "Port P2P invalide.".to_string())?;
    if port == 0 {
        return Err("Port P2P invalide.".into());
    }
    Ok(P2pTarget {
        host: host.to_string(),
        port,
        token: token.to_string(),
    })
}

struct PeerInfo {
    user_id: i64,
    username: String,
    buffering: bool,
    tx: PeerSink,
}

struct HostRoom {
    code: String,
    host_id: i64,
    control: ControlMode,
    auto_pause: bool,
    media: RoomMedia,
    playing: bool,
    position_secs: f64,
    last_updated_ms: i64,
    paused_for_buffering: bool,
    next_user_id: i64,
    peers: HashMap<u64, PeerInfo>,
}

impl HostRoom {
    fn position_at(&self, now: i64) -> f64 {
        if self.playing {
            self.position_secs + (now - self.last_updated_ms).max(0) as f64 / 1000.0
        } else {
            self.position_secs
        }
    }

    fn anchor(&mut self, position_secs: f64, playing: bool, now: i64) {
        self.position_secs = position_secs.max(0.0);
        self.playing = playing;
        self.last_updated_ms = now;
    }

    fn snapshot(&self, now: i64) -> RoomState {
        let mut participants: Vec<Participant> = self
            .peers
            .values()
            .map(|p| Participant {
                user_id: p.user_id,
                username: p.username.clone(),
                status: if p.buffering {
                    ParticipantStatus::Buffering
                } else {
                    ParticipantStatus::Ready
                },
                is_host: p.user_id == self.host_id,
            })
            .collect();
        participants.sort_by_key(|p| p.user_id);
        RoomState {
            code: self.code.clone(),
            host_id: self.host_id,
            control: self.control,
            auto_pause_on_buffering: self.auto_pause,
            media: self.media.clone(),
            playing: self.playing,
            position_secs: self.position_at(now),
            server_ts_ms: now,
            participants,
        }
    }

    fn broadcast(&self, event: &ServerEvent) {
        for peer in self.peers.values() {
            peer.tx.send(event.clone());
        }
    }

    fn broadcast_state(&self, now: i64) {
        self.broadcast(&ServerEvent::RoomState(self.snapshot(now)));
    }

    fn can_control(&self, user_id: i64) -> bool {
        user_id == self.host_id || self.control == ControlMode::Everyone
    }

    fn maybe_resume(&mut self, now: i64) {
        if self.paused_for_buffering && !self.peers.values().any(|p| p.buffering) {
            self.paused_for_buffering = false;
            self.anchor(self.position_secs, true, now);
            self.broadcast(&ServerEvent::Play {
                by: None,
                position_secs: self.position_secs,
                server_ts_ms: now,
            });
        }
    }

    fn handle_event(&mut self, conn_id: u64, event: ClientEvent) {
        let Some((user_id, username)) = self
            .peers
            .get(&conn_id)
            .map(|p| (p.user_id, p.username.clone()))
        else {
            return;
        };
        let now = now_ms();
        match event {
            ClientEvent::Ping { client_ts_ms } => {
                if let Some(peer) = self.peers.get(&conn_id) {
                    peer.tx.send(ServerEvent::Pong {
                        client_ts_ms,
                        server_ts_ms: now,
                    });
                }
            }
            ClientEvent::Play { position_secs } => {
                if self.can_control(user_id) && position_secs.is_finite() {
                    self.anchor(position_secs, true, now);
                    self.paused_for_buffering = false;
                    self.broadcast(&ServerEvent::Play {
                        by: Some(user_id),
                        position_secs: self.position_secs,
                        server_ts_ms: now,
                    });
                }
            }
            ClientEvent::Pause { position_secs } => {
                if self.can_control(user_id) && position_secs.is_finite() {
                    self.anchor(position_secs, false, now);
                    self.paused_for_buffering = false;
                    self.broadcast(&ServerEvent::Pause {
                        by: Some(user_id),
                        position_secs: self.position_secs,
                        server_ts_ms: now,
                    });
                }
            }
            ClientEvent::Seek { position_secs } => {
                if self.can_control(user_id) && position_secs.is_finite() {
                    self.anchor(position_secs, self.playing, now);
                    self.broadcast(&ServerEvent::Seek {
                        by: user_id,
                        position_secs: self.position_secs,
                        server_ts_ms: now,
                    });
                }
            }
            ClientEvent::Buffering { buffering } => {
                if let Some(peer) = self.peers.get_mut(&conn_id) {
                    peer.buffering = buffering;
                }
                self.broadcast(&ServerEvent::Buffering { user_id, buffering });
                if buffering && self.auto_pause && self.playing {
                    let pos = self.position_at(now);
                    self.anchor(pos, false, now);
                    self.paused_for_buffering = true;
                    self.broadcast(&ServerEvent::Pause {
                        by: None,
                        position_secs: self.position_secs,
                        server_ts_ms: now,
                    });
                } else if !buffering {
                    self.maybe_resume(now);
                }
                self.broadcast_state(now);
            }
            ClientEvent::Heartbeat {
                position_secs,
                playing,
            } => {
                if !position_secs.is_finite() {
                    return;
                }
                if user_id == self.host_id {
                    self.anchor(position_secs, playing, now);
                } else {
                    let expected = self.position_at(now);
                    if playing != self.playing
                        || (position_secs - expected).abs() > DRIFT_TOLERANCE_SECS
                    {
                        if let Some(peer) = self.peers.get(&conn_id) {
                            peer.tx.send(ServerEvent::Sync {
                                position_secs: expected,
                                playing: self.playing,
                                server_ts_ms: now,
                            });
                        }
                    }
                }
            }
            ClientEvent::RoomControl {
                control,
                auto_pause_on_buffering,
            } => {
                if user_id == self.host_id {
                    self.control = control;
                    self.auto_pause = auto_pause_on_buffering;
                    if !self.auto_pause {
                        for p in self.peers.values_mut() {
                            p.buffering = false;
                        }
                        self.maybe_resume(now);
                    }
                    self.broadcast_state(now);
                }
            }
            ClientEvent::RoomMedia { media } => {
                if user_id == self.host_id {
                    self.media = media;
                    self.anchor(0.0, false, now);
                    self.paused_for_buffering = false;
                    for p in self.peers.values_mut() {
                        p.buffering = false;
                    }
                    self.broadcast_state(now);
                }
            }
            ClientEvent::Chat { text } => {
                let clean: String = text.trim().chars().take(MAX_CHAT_CHARS).collect();
                if !clean.is_empty() {
                    self.broadcast(&ServerEvent::Chat {
                        user_id,
                        username,
                        text: clean,
                        server_ts_ms: now,
                    });
                }
            }
            ClientEvent::React { emoji } => {
                let clean: String = emoji.trim().chars().take(8).collect();
                if !clean.is_empty() {
                    self.broadcast(&ServerEvent::React {
                        user_id,
                        emoji: clean,
                    });
                }
            }
            _ => {}
        }
    }
}

fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn sanitize_username(raw: &str, fallback: &str) -> String {
    let clean: String = raw
        .trim()
        .chars()
        .filter(|c| !c.is_control() && *c != '|')
        .take(24)
        .collect();
    if clean.is_empty() {
        fallback.to_string()
    } else {
        clean
    }
}

/// Starts an embedded P2P Watch Party host on `bind_addr` (e.g. `0.0.0.0:0`).
#[allow(clippy::too_many_arguments)]
pub async fn start_p2p_host(
    bind_addr: &str,
    advertise_host: Option<String>,
    host_username: String,
    media: RoomMedia,
    position_secs: f64,
    playing: bool,
    event_tx: mpsc::UnboundedSender<ServerEvent>,
) -> Result<P2pSessionHandle, String> {
    let token = random_token_hex()?;
    let listener = TcpListener::bind(bind_addr)
        .await
        .map_err(|e| format!("Impossible d'ouvrir le port P2P : {e}"))?;
    let port = listener
        .local_addr()
        .map_err(|e| format!("Port P2P illisible : {e}"))?
        .port();
    let host = advertise_host
        .or_else(detect_preferred_ip)
        .unwrap_or_else(|| "127.0.0.1".into());
    let invite_code = encode_p2p_code(&host, port, &token);
    let cipher = P2pCipher::derive(&token)?;

    let (outbound_tx, mut outbound_rx) = mpsc::channel::<ClientEvent>(128);
    let (stop_tx, mut stop_rx) = oneshot::channel::<()>();

    let mut peers = HashMap::new();
    peers.insert(
        0,
        PeerInfo {
            user_id: 1,
            username: sanitize_username(&host_username, "Hôte"),
            buffering: false,
            tx: PeerSink::Local(event_tx),
        },
    );
    let now = now_ms();
    let room = Arc::new(Mutex::new(HostRoom {
        code: invite_code.clone(),
        host_id: 1,
        control: ControlMode::HostOnly,
        auto_pause: true,
        media,
        playing,
        position_secs: position_secs.max(0.0),
        last_updated_ms: now,
        paused_for_buffering: false,
        next_user_id: 2,
        peers,
    }));
    let next_conn = Arc::new(AtomicU64::new(1));

    // Deliver initial room state immediately to the host UI.
    if let Ok(r) = room.lock() {
        r.broadcast_state(now);
    }

    let room_loop = Arc::clone(&room);
    let token_arc = Arc::new(token);
    let cipher_arc = Arc::new(cipher);
    let conn_sem = Arc::new(Semaphore::new(MAX_PRE_AUTH_CONNS));
    tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = &mut stop_rx => break,
                local_ev = outbound_rx.recv() => {
                    match local_ev {
                        Some(ClientEvent::RoomLeave) | None => break,
                        Some(ev) => {
                            if let Ok(mut r) = room_loop.lock() {
                                r.handle_event(0, ev);
                            }
                        }
                    }
                }
                accepted = listener.accept() => {
                    let Ok((stream, _)) = accepted else { continue };
                    let Ok(permit) = Arc::clone(&conn_sem).try_acquire_owned() else {
                        continue;
                    };
                    let conn_id = next_conn.fetch_add(1, Ordering::Relaxed);
                    let room_peer = Arc::clone(&room_loop);
                    let expected_token = Arc::clone(&token_arc);
                    let peer_cipher = Arc::clone(&cipher_arc);
                    tokio::spawn(async move {
                        let _permit = permit;
                        handle_guest_stream(stream, conn_id, room_peer, expected_token, peer_cipher).await;
                    });
                }
            }
        }
        if let Ok(mut r) = room_loop.lock() {
            r.broadcast(&ServerEvent::RoomLeft {
                code: r.code.clone(),
            });
            r.peers.clear();
        }
    });

    Ok(P2pSessionHandle {
        invite_code,
        local_user_id: 1,
        outbound_tx,
        stop_tx,
    })
}

async fn handle_guest_stream(
    stream: TcpStream,
    conn_id: u64,
    room: Arc<Mutex<HostRoom>>,
    expected_token: Arc<String>,
    cipher: Arc<P2pCipher>,
) {
    let Ok(Ok(mut ws)) = tokio::time::timeout(
        Duration::from_secs(5),
        tokio_tungstenite::accept_async(stream),
    )
    .await
    else {
        return;
    };
    let first = tokio::time::timeout(Duration::from_secs(5), ws.next()).await;
    let Ok(Some(Ok(Message::Text(text)))) = first else {
        return;
    };
    if text.len() > MAX_FRAME_BYTES {
        return;
    }
    let Ok(plain_auth) = cipher.open(text.as_str()) else {
        return;
    };
    let Ok(ClientEvent::Auth { access_token }) = serde_json::from_str::<ClientEvent>(&plain_auth)
    else {
        return;
    };
    let (given_token, given_name) = match access_token.split_once('|') {
        Some((t, n)) => (t.trim(), n),
        None => (access_token.trim(), "Invité"),
    };
    if !ct_eq(given_token.as_bytes(), expected_token.as_bytes()) {
        return;
    }

    let (peer_tx, mut peer_rx) = mpsc::channel::<ServerEvent>(REMOTE_QUEUE_CAPACITY);
    let joined = {
        let Ok(mut r) = room.lock() else {
            return;
        };
        if r.peers.len() >= MAX_PEERS {
            false
        } else {
            let user_id = r.next_user_id;
            r.next_user_id += 1;
            let username = sanitize_username(given_name, &format!("Invité {user_id}"));
            r.peers.insert(
                conn_id,
                PeerInfo {
                    user_id,
                    username,
                    buffering: false,
                    tx: PeerSink::Remote(peer_tx),
                },
            );
            if let Some(p) = r.peers.get(&conn_id) {
                p.tx.send(ServerEvent::AuthOk { user_id: p.user_id });
            }
            r.broadcast_state(now_ms());
            true
        }
    };
    if !joined {
        return;
    }

    let mut chatty = FixedThrottle::new(Duration::from_secs(1), CHATTY_PER_SEC);
    let mut buffering_ops = FixedThrottle::new(BUFFERING_WINDOW, BUFFERING_PER_WINDOW);

    loop {
        tokio::select! {
            outgoing = peer_rx.recv() => {
                match outgoing {
                    Some(ev) => {
                        let Ok(json) = serde_json::to_string(&ev) else { continue };
                        let Ok(sealed) = cipher.seal(&json) else { break };
                        if ws.send(Message::Text(sealed.into())).await.is_err() {
                            break;
                        }
                    }
                    None => break,
                }
            }
            incoming = ws.next() => {
                match incoming {
                    Some(Ok(Message::Text(text))) => {
                        if text.len() > MAX_FRAME_BYTES {
                            break;
                        }
                        let Ok(plain) = cipher.open(text.as_str()) else {
                            break;
                        };
                        if let Ok(ev) = serde_json::from_str::<ClientEvent>(&plain) {
                            match ev {
                                ClientEvent::RoomLeave => break,
                                ClientEvent::Chat { .. } | ClientEvent::React { .. }
                                    if !chatty.allow(Instant::now()) =>
                                {
                                    continue;
                                }
                                ClientEvent::Buffering { .. }
                                    if !buffering_ops.allow(Instant::now()) =>
                                {
                                    continue;
                                }
                                _ => {}
                            }
                            if let Ok(mut r) = room.lock() {
                                r.handle_event(conn_id, ev);
                            }
                        }
                    }
                    Some(Ok(Message::Close(_))) | Some(Err(_)) | None => break,
                    _ => {}
                }
            }
        }
    }

    if let Ok(mut r) = room.lock() {
        r.peers.remove(&conn_id);
        let now = now_ms();
        r.maybe_resume(now);
        r.broadcast_state(now);
    }
}

/// Connects to a P2P Watch Party host and relays events until stopped or disconnected.
pub async fn connect_p2p_guest(
    target: P2pTarget,
    username: String,
    event_tx: mpsc::UnboundedSender<ServerEvent>,
) -> Result<P2pSessionHandle, String> {
    let cipher = P2pCipher::derive(&target.token)?;
    let url = if target.host.contains(':') {
        format!("ws://[{}]:{}", target.host, target.port)
    } else {
        format!("ws://{}:{}", target.host, target.port)
    };
    let (mut ws, _) = tokio::time::timeout(
        Duration::from_secs(6),
        tokio_tungstenite::connect_async(&url),
    )
    .await
    .map_err(|_| "Délai dépassé lors de la connexion à l'hôte P2P.".to_string())?
    .map_err(|e| format!("Hôte P2P injoignable : {e}"))?;

    let clean_name = sanitize_username(&username, "Invité");
    let auth = ClientEvent::Auth {
        access_token: format!("{}|{clean_name}", target.token),
    };
    let auth_json = serde_json::to_string(&auth).map_err(|e| e.to_string())?;
    let sealed_auth = cipher.seal(&auth_json)?;
    ws.send(Message::Text(sealed_auth.into()))
        .await
        .map_err(|e| format!("Échec d'authentification P2P : {e}"))?;

    let first = tokio::time::timeout(Duration::from_secs(5), ws.next())
        .await
        .map_err(|_| "L'hôte P2P n'a pas répondu.".to_string())?
        .ok_or_else(|| "Connexion refusée par l'hôte P2P (jeton invalide).".to_string())?
        .map_err(|_| "Connexion fermée par l'hôte P2P.".to_string())?;
    let local_user_id = match first {
        Message::Text(text) => {
            let plain = cipher.open(text.as_str())?;
            match serde_json::from_str::<ServerEvent>(&plain) {
                Ok(ServerEvent::AuthOk { user_id, .. }) => user_id,
                _ => return Err("Réponse inattendue de l'hôte P2P.".into()),
            }
        }
        _ => return Err("Connexion refusée par l'hôte P2P.".into()),
    };

    let invite_code = encode_p2p_code(&target.host, target.port, &target.token);
    let (outbound_tx, mut outbound_rx) = mpsc::channel::<ClientEvent>(128);
    let (stop_tx, mut stop_rx) = oneshot::channel::<()>();

    tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = &mut stop_rx => break,
                outgoing = outbound_rx.recv() => {
                    match outgoing {
                        Some(ev) => {
                            let is_leave = matches!(ev, ClientEvent::RoomLeave);
                            if let Ok(json) = serde_json::to_string(&ev) {
                                if let Ok(sealed) = cipher.seal(&json) {
                                    let _ = ws.send(Message::Text(sealed.into())).await;
                                }
                            }
                            if is_leave {
                                break;
                            }
                        }
                        None => break,
                    }
                }
                incoming = ws.next() => {
                    match incoming {
                        Some(Ok(Message::Text(text))) => {
                            if text.len() > MAX_FRAME_BYTES {
                                break;
                            }
                            let Ok(plain) = cipher.open(text.as_str()) else {
                                break;
                            };
                            if let Ok(ev) = serde_json::from_str::<ServerEvent>(&plain) {
                                let _ = event_tx.send(ev);
                            }
                        }
                        Some(Ok(Message::Close(_))) | Some(Err(_)) | None => break,
                        _ => {}
                    }
                }
            }
        }
        let _ = event_tx.send(ServerEvent::RoomLeft {
            code: invite_code.clone(),
        });
    });

    Ok(P2pSessionHandle {
        invite_code: encode_p2p_code(&target.host, target.port, &target.token),
        local_user_id,
        outbound_tx,
        stop_tx,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cipher_roundtrip_and_rejects_tampering_or_plaintext() {
        let c1 = P2pCipher::derive("0123456789abcdef0123456789abcdef").unwrap();
        let c2 = P2pCipher::derive("fedcba9876543210fedcba9876543210").unwrap();
        let sealed = c1.seal(r#"{"type":"ping"}"#).unwrap();
        assert!(sealed.starts_with(P2P_ENC_PREFIX));
        assert!(!sealed.contains("ping"));
        assert_eq!(c1.open(&sealed).unwrap(), r#"{"type":"ping"}"#);
        assert!(c2.open(&sealed).is_err());
        assert!(c1.open(r#"{"type":"ping"}"#).is_err());
    }

    #[test]
    fn tailscale_ipv4_detection_and_throttle() {
        assert!(is_tailscale_ipv4(Ipv4Addr::new(100, 64, 0, 1)));
        assert!(is_tailscale_ipv4(Ipv4Addr::new(100, 127, 255, 254)));
        assert!(!is_tailscale_ipv4(Ipv4Addr::new(100, 63, 255, 255)));
        assert!(!is_tailscale_ipv4(Ipv4Addr::new(192, 168, 1, 10)));

        let mut throttle = FixedThrottle::new(Duration::from_secs(1), CHATTY_PER_SEC);
        let start = Instant::now();
        assert!((0..CHATTY_PER_SEC).all(|_| throttle.allow(start)));
        assert!(!throttle.allow(start));
        assert!(throttle.allow(start + Duration::from_millis(1001)));
    }

    #[test]
    fn p2p_code_roundtrip_and_validation() {
        let code = encode_p2p_code("192.168.1.42", 49152, "abcdef1234567890abcdef12");
        assert!(code.starts_with(CODE_PREFIX));
        let parsed = decode_p2p_code(&code).unwrap();
        assert_eq!(parsed.host, "192.168.1.42");
        assert_eq!(parsed.port, 49152);
        assert_eq!(parsed.token, "abcdef1234567890abcdef12");

        assert!(decode_p2p_code("ABC123").is_err());
        assert!(decode_p2p_code("WRP2P-not-valid!").is_err());
        assert!(decode_p2p_code("192.168.1.42:0#abcdef12").is_err());
    }

    #[tokio::test]
    async fn p2p_host_and_guest_sync_play_seek_chat_and_reject_bad_token() {
        let (host_tx, mut host_rx) = mpsc::unbounded_channel();
        let media = RoomMedia {
            media_id: "tt0133093".into(),
            media_type: "movie".into(),
            season: None,
            episode: None,
            name: "The Matrix".into(),
            stream_hint: None,
        };
        let host = start_p2p_host(
            "127.0.0.1:0",
            Some("127.0.0.1".into()),
            "Alice".into(),
            media,
            10.0,
            false,
            host_tx,
        )
        .await
        .unwrap();
        let mut target = decode_p2p_code(&host.invite_code).unwrap();

        // Wrong token must be rejected.
        let (bad_tx, _bad_rx) = mpsc::unbounded_channel();
        let mut bad_target = target.clone();
        bad_target.token = "deadbeef0000".into();
        assert!(connect_p2p_guest(bad_target, "Eve".into(), bad_tx)
            .await
            .is_err());

        // Valid guest joins and both see 2 participants.
        let (guest_tx, mut guest_rx) = mpsc::unbounded_channel();
        let guest = connect_p2p_guest(target.clone(), "Bob".into(), guest_tx)
            .await
            .unwrap();
        assert_eq!(guest.local_user_id, 2);

        let mut saw_two = false;
        for _ in 0..5 {
            if let Some(ServerEvent::RoomState(state)) =
                tokio::time::timeout(std::time::Duration::from_secs(2), guest_rx.recv())
                    .await
                    .unwrap()
            {
                if state.participants.len() == 2 {
                    saw_two = true;
                    break;
                }
            }
        }
        assert!(saw_two);

        // Host plays and guest chats.
        host.outbound_tx
            .send(ClientEvent::Play {
                position_secs: 42.0,
            })
            .await
            .unwrap();
        let mut saw_play = false;
        for _ in 0..5 {
            if let Some(ServerEvent::Play { position_secs, .. }) =
                tokio::time::timeout(std::time::Duration::from_secs(2), guest_rx.recv())
                    .await
                    .unwrap()
            {
                assert_eq!(position_secs, 42.0);
                saw_play = true;
                break;
            }
        }
        assert!(saw_play);

        guest
            .outbound_tx
            .send(ClientEvent::Chat {
                text: "salut p2p".into(),
            })
            .await
            .unwrap();
        let mut saw_chat = false;
        for _ in 0..6 {
            if let Some(ServerEvent::Chat { text, username, .. }) =
                tokio::time::timeout(std::time::Duration::from_secs(2), host_rx.recv())
                    .await
                    .unwrap()
            {
                assert_eq!(text, "salut p2p");
                assert_eq!(username, "Bob");
                saw_chat = true;
                break;
            }
        }
        assert!(saw_chat);

        target.host = "127.0.0.1".into();
        let _ = host.stop_tx.send(());
        let _ = guest.stop_tx.send(());
    }
}
