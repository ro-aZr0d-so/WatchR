//! Live WebSocket connections, presence and the watch party rooms.
//! Locks are std locks never held across an `.await`; rooms are always
//! locked before connections.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{PoisonError, RwLock};

use tokio::sync::mpsc;
use watchr_shared::friends::Activity;
use watchr_shared::ws::ServerEvent;

use crate::party::{ConnId, Outbox, Rooms};

pub const MAX_CONNS_PER_USER: usize = 8;
/// Events queued per connection; a client that falls this far behind loses
/// events (heartbeats resynchronise playback).
const QUEUE: usize = 64;

pub type EventTx = mpsc::Sender<ServerEvent>;
pub type EventRx = mpsc::Receiver<ServerEvent>;

struct Conn {
    user_id: i64,
    tx: EventTx,
}

#[derive(Default)]
pub struct Hub {
    next_id: AtomicU64,
    conns: RwLock<HashMap<ConnId, Conn>>,
    activity: RwLock<HashMap<i64, Activity>>,
    rooms: RwLock<Rooms>,
}

pub fn channel() -> (EventTx, EventRx) {
    mpsc::channel(QUEUE)
}

impl Hub {
    /// `None` when the user already has `MAX_CONNS_PER_USER` connections.
    /// Returns `(conn_id, is_first_connection)` atomically under the write lock.
    pub fn register(&self, user_id: i64, tx: EventTx) -> Option<(ConnId, bool)> {
        let mut conns = self.conns.write().unwrap_or_else(PoisonError::into_inner);
        let existing = conns.values().filter(|c| c.user_id == user_id).count();
        if existing >= MAX_CONNS_PER_USER {
            return None;
        }
        let id = self.next_id.fetch_add(1, Ordering::Relaxed) + 1;
        conns.insert(id, Conn { user_id, tx });
        Some((id, existing == 0))
    }

    /// Drops all active WebSocket senders for `user_id` (causing their tasks to close).
    pub fn disconnect_user(&self, user_id: i64) {
        let mut conns = self.conns.write().unwrap_or_else(PoisonError::into_inner);
        conns.retain(|_, c| c.user_id != user_id);
        drop(conns);
        self.set_activity(user_id, None);
    }

    /// Returns whether the user still has another connection.
    pub fn unregister(&self, conn: ConnId) -> bool {
        let mut conns = self.conns.write().unwrap_or_else(PoisonError::into_inner);
        let Some(gone) = conns.remove(&conn) else {
            return false;
        };
        let still_online = conns.values().any(|c| c.user_id == gone.user_id);
        drop(conns);
        if !still_online {
            self.set_activity(gone.user_id, None);
        }
        still_online
    }

    pub fn is_online(&self, user_id: i64) -> bool {
        self.conns
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .values()
            .any(|c| c.user_id == user_id)
    }

    pub fn connection_count(&self, user_id: i64) -> usize {
        self.conns
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .values()
            .filter(|c| c.user_id == user_id)
            .count()
    }

    pub fn total_connections(&self) -> usize {
        self.conns
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .len()
    }

    pub fn room_count(&self) -> usize {
        self.rooms
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .len()
    }

    pub fn send_to_conn(&self, conn: ConnId, event: ServerEvent) {
        let conns = self.conns.read().unwrap_or_else(PoisonError::into_inner);
        if let Some(c) = conns.get(&conn) {
            push(c, event);
        }
    }

    pub fn send_to_user(&self, user_id: i64, event: &ServerEvent) {
        let conns = self.conns.read().unwrap_or_else(PoisonError::into_inner);
        for c in conns.values().filter(|c| c.user_id == user_id) {
            push(c, event.clone());
        }
    }

    /// Every live connection of every user.
    pub fn broadcast(&self, event: &ServerEvent) {
        let conns = self.conns.read().unwrap_or_else(PoisonError::into_inner);
        for c in conns.values() {
            push(c, event.clone());
        }
    }

    pub fn deliver(&self, outbox: Outbox) {
        if outbox.is_empty() {
            return;
        }
        let conns = self.conns.read().unwrap_or_else(PoisonError::into_inner);
        for (conn, event) in outbox {
            if let Some(c) = conns.get(&conn) {
                push(c, event);
            }
        }
    }

    pub fn set_activity(&self, user_id: i64, activity: Option<Activity>) {
        let mut map = self
            .activity
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        match activity {
            Some(a) => map.insert(user_id, a),
            None => map.remove(&user_id),
        };
    }

    /// What friends see of `user_id`: nothing at all while invisible.
    pub fn presence_of(&self, user_id: i64, invisible: bool) -> (bool, Option<Activity>) {
        if invisible || !self.is_online(user_id) {
            return (false, None);
        }
        let activity = self
            .activity
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&user_id)
            .cloned();
        (true, activity)
    }

    pub fn with_rooms<T>(&self, f: impl FnOnce(&mut Rooms) -> T) -> T {
        f(&mut self.rooms.write().unwrap_or_else(PoisonError::into_inner))
    }
}

fn push(conn: &Conn, event: ServerEvent) {
    if conn.tx.try_send(event).is_err() {
        tracing::debug!(
            user_id = conn.user_id,
            "client queue full or closed: event dropped"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tracks_connections_and_hides_invisible_users() {
        let hub = Hub::default();
        let (tx, mut rx) = channel();
        let (a, a_first) = hub.register(7, tx.clone()).unwrap();
        let (b, b_first) = hub.register(7, tx).unwrap();
        assert!(a_first);
        assert!(!b_first);
        assert_ne!(a, b);
        hub.set_activity(
            7,
            Some(Activity {
                media_id: "tt1".into(),
                media_type: "movie".into(),
                season: None,
                episode: None,
                name: "One".into(),
            }),
        );
        assert!(hub.presence_of(7, false).1.is_some());
        assert_eq!(hub.presence_of(7, true), (false, None));

        hub.send_to_user(7, &ServerEvent::AuthOk { user_id: 7 });
        assert!(rx.try_recv().is_ok() && rx.try_recv().is_ok());

        assert!(hub.unregister(a), "second connection still open");
        assert!(!hub.unregister(b));
        assert_eq!(hub.presence_of(7, false), (false, None));
    }

    #[test]
    fn caps_connections_per_user() {
        let hub = Hub::default();
        let (tx, _rx) = channel();
        for _ in 0..MAX_CONNS_PER_USER {
            assert!(hub.register(1, tx.clone()).is_some());
        }
        assert!(hub.register(1, tx.clone()).is_none());
        assert!(hub.register(2, tx).is_some());
    }
}
