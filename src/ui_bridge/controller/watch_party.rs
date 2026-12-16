//! Watch party: shared play/pause/seek over the realtime link.

use super::AppController;
use std::sync::Arc;
use watchr_shared::ws::{ClientEvent, ServerEvent};

impl AppController {
    /// Events to send after a reconnect so the room picks us up again.
    pub(super) fn party_resume_events(&self) -> Vec<ClientEvent> {
        Vec::new()
    }

    pub(super) fn on_party_event(self: &Arc<Self>, _event: ServerEvent) {}

    pub(super) fn invite_to_party(self: &Arc<Self>, _user_id: i64) {}
}
