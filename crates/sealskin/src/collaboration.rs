// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Collaboration rooms, as the Python server's `collaboration` keeps them: who is connected to
//! each room's socket, what each participant is told, and the token table a room's containers
//! take.
//!
//! A room runs under the rules its session record keeps: a feature a rule turns off is left out of
//! the page and refused, whatever a participant sends. A viewer is told the other participants'
//! tokens as aliases stable for the room, since a room token lets whoever holds it take that
//! participant's part.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};

use axum::body::Bytes;
use indexmap::IndexMap;
use serde_json::{Map, Value, json};

use crate::users::truthy;

/// What a connection's writer sends.
#[derive(Debug)]
pub enum Out {
    /// A text message.
    Text(String),
    /// A binary message.
    Binary(Bytes),
    /// A close frame with its code, after which the writer stops.
    Close(u16),
}

impl Out {
    fn size(&self) -> usize {
        match self {
            Self::Text(text) => text.len(),
            Self::Binary(bytes) => bytes.len(),
            Self::Close(_) => 0,
        }
    }
}

/// Messages a socket's writer may fall behind by before the socket is closed.
pub const QUEUE: usize = 1024;
/// Bytes of messages a socket's writer may fall behind by, some seconds of every camera.
pub const QUEUE_BYTES: usize = 8 * 1024 * 1024;
/// The close a socket that fell [`QUEUE`] messages behind gets: try again later, which the room
/// page answers by connecting again.
const BEHIND: u16 = 1013;

/// Where a socket's messages go: a queue of [`QUEUE`], and of [`QUEUE_BYTES`]. A media packet that does not fit is
/// dropped, as a lost packet; any other message that does not fit closes the socket, whose page
/// connects again and is sent the room's state afresh.
#[derive(Clone, Debug)]
pub struct Outbox {
    sender: tokio::sync::mpsc::Sender<Out>,
    behind: std::sync::Arc<tokio::sync::Notify>,
    bytes: std::sync::Arc<AtomicUsize>,
}

/// The writer's side of an [`Outbox`].
pub struct Inbox {
    receiver: tokio::sync::mpsc::Receiver<Out>,
    behind: std::sync::Arc<tokio::sync::Notify>,
    bytes: std::sync::Arc<AtomicUsize>,
}

/// A socket's queue.
#[must_use]
pub fn outbox() -> (Outbox, Inbox) {
    let (sender, receiver) = tokio::sync::mpsc::channel(QUEUE);
    let behind = std::sync::Arc::new(tokio::sync::Notify::new());
    let bytes = std::sync::Arc::new(AtomicUsize::new(0));
    (
        Outbox {
            sender,
            behind: behind.clone(),
            bytes: bytes.clone(),
        },
        Inbox {
            receiver,
            behind,
            bytes,
        },
    )
}

impl Outbox {
    /// Queue a message for the socket.
    pub fn push(&self, out: Out) {
        let size = out.size();
        let media = matches!(out, Out::Binary(_));
        let held = self.bytes.fetch_add(size, Ordering::Relaxed);
        if held.saturating_add(size) <= QUEUE_BYTES {
            match self.sender.try_send(out) {
                Ok(()) => return,
                Err(tokio::sync::mpsc::error::TrySendError::Full(_)) => {}
                Err(tokio::sync::mpsc::error::TrySendError::Closed(_)) => return,
            }
        }
        self.bytes.fetch_sub(size, Ordering::Relaxed);
        if !media {
            self.behind.notify_one();
        }
    }
}

impl Inbox {
    /// The next message to write, none once every outbox is gone; a close where the socket fell
    /// behind.
    pub async fn next(&mut self) -> Option<Out> {
        tokio::select! {
            biased;
            () = self.behind.notified() => Some(Out::Close(BEHIND)),
            out = self.receiver.recv() => out.inspect(|out| self.taken(out)),
        }
    }

    fn taken(&self, out: &Out) {
        self.bytes.fetch_sub(out.size(), Ordering::Relaxed);
    }

    /// A message already queued, for tests.
    #[cfg(test)]
    pub fn try_next(&mut self) -> Option<Out> {
        self.receiver.try_recv().ok().inspect(|out| self.taken(out))
    }
}

/// One participant's socket.
#[derive(Clone)]
pub struct Connection {
    /// Tells this connection apart from a later one of the same token.
    pub id: u64,
    /// Where its messages go.
    pub sender: Outbox,
    /// The name it shows.
    pub username: String,
    /// The id the first bytes of its media packets carry.
    pub public_id: String,
    /// Whether the room was told it joined.
    pub has_joined: bool,
    /// Whether it reports its camera on.
    pub camera: bool,
    /// Whether it reports its microphone on.
    pub mic: bool,
    /// When it last changed its name.
    pub last_username_change: f64,
}

impl Connection {
    /// Send a JSON message, as Starlette's `send_json` writes one.
    pub fn send(&self, payload: &Value) {
        self.sender.push(Out::Text(
            serde_json::to_string(payload).unwrap_or_default(),
        ));
    }
}

/// The sockets of one room.
#[derive(Default)]
pub struct Room {
    /// The controller's.
    pub controller: Option<Connection>,
    /// The viewers', by token, in the order they joined.
    pub viewers: IndexMap<String, Connection>,
}

/// Every room with a socket open, and what the rooms share.
#[derive(Default)]
pub struct Rooms {
    rooms: Mutex<HashMap<String, Room>>,
    alias_keys: Mutex<HashMap<String, [u8; 16]>>,
    /// The control-plane URL that last took a token push, by container address.
    pub endpoints: Mutex<HashMap<String, String>>,
    next: AtomicU64,
}

impl Rooms {
    /// The rooms, held.
    pub fn held(&self) -> MutexGuard<'_, HashMap<String, Room>> {
        self.rooms.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// An id no other connection has.
    pub fn next_id(&self) -> u64 {
        self.next.fetch_add(1, Ordering::Relaxed)
    }

    /// Drop a room no one is in any more, in one hold of the rooms, so that a participant who
    /// joins meanwhile keeps it; whether it was dropped.
    pub fn drop_room_if_empty(&self, session_id: &str) -> bool {
        let mut rooms = self.held();
        let empty = rooms
            .get(session_id)
            .is_some_and(|room| room.controller.is_none() && room.viewers.is_empty());
        if empty {
            rooms.remove(session_id);
            self.alias_keys
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .remove(session_id);
        }
        empty
    }

    /// Tell everyone in a room and close their sockets, which leave it as they would themselves.
    pub fn close(&self, session_id: &str, payload: &Value) {
        self.broadcast(session_id, payload);
        if let Some(room) = self.held().get(session_id) {
            for connection in room.controller.iter().chain(room.viewers.values()) {
                connection.sender.push(Out::Close(1008));
            }
        }
    }

    /// Forget a room and its aliases.
    pub fn drop_room(&self, session_id: &str) {
        self.held().remove(session_id);
        self.alias_keys
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(session_id);
    }

    /// Another participant's token as a viewer is told it.
    fn alias(&self, session_id: &str, token: &str) -> String {
        let key = *self
            .alias_keys
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entry(session_id.to_owned())
            .or_insert_with(|| {
                let key: [u8; 16] =
                    aws_lc_rs::rand::generate(&aws_lc_rs::rand::SystemRandom::new())
                        .expect("the system's random source")
                        .expose();
                key
            });
        let key = aws_lc_rs::hmac::Key::new(aws_lc_rs::hmac::HMAC_SHA256, &key);
        let tag = crate::cluster::hex(aws_lc_rs::hmac::sign(&key, token.as_bytes()).as_ref());
        format!("p-{}", &tag[..16])
    }

    /// `payload` as viewer `own` receives it: every other participant's token an alias.
    fn as_viewer_sees(&self, session_id: &str, payload: &Value, own: &str) -> Value {
        let seen = |token: &Value| match token.as_str() {
            Some(text) if text != own => Value::String(self.alias(session_id, text)),
            _ => token.clone(),
        };
        let mut seen_payload = payload.clone();
        match payload.get("type").and_then(Value::as_str) {
            Some("state_update") => {
                if let Some(viewers) = seen_payload
                    .get_mut("viewers")
                    .and_then(Value::as_array_mut)
                {
                    for viewer in viewers {
                        if let Some(token) = viewer.get("token").cloned() {
                            viewer["token"] = seen(&token);
                        }
                    }
                }
                let speaker = payload
                    .get("designated_speaker")
                    .cloned()
                    .unwrap_or(Value::Null);
                seen_payload["designated_speaker"] = seen(&speaker);
            }
            Some("resolution_update") => {
                let token = payload.get("token").cloned().unwrap_or(Value::Null);
                seen_payload["token"] = seen(&token);
            }
            Some("control") => {
                let sender = payload
                    .get("payload")
                    .and_then(|inner| inner.get("sender_token"))
                    .cloned()
                    .unwrap_or(Value::Null);
                if let Some(inner) = seen_payload
                    .get_mut("payload")
                    .and_then(Value::as_object_mut)
                {
                    inner.insert("sender_token".into(), seen(&sender));
                }
            }
            _ => {}
        }
        seen_payload
    }

    /// Send a JSON payload to every participant of a room.
    pub fn broadcast(&self, session_id: &str, payload: &Value) {
        let room = self.held();
        let Some(room) = room.get(session_id) else {
            return;
        };
        if let Some(controller) = &room.controller {
            controller.send(payload);
        }
        for (token, viewer) in &room.viewers {
            viewer.send(&self.as_viewer_sees(session_id, payload, token));
        }
    }

    /// Relay a media packet to every participant but the sender's connection.
    pub fn broadcast_binary(&self, session_id: &str, payload: &Bytes, sender: u64) {
        let room = self.held();
        let Some(room) = room.get(session_id) else {
            return;
        };
        for connection in room.controller.iter().chain(room.viewers.values()) {
            if connection.id != sender {
                connection.sender.push(Out::Binary(payload.clone()));
            }
        }
    }

    /// The participant list and designated speaker, sent to the room.
    pub fn broadcast_state(&self, session_id: &str, session: &Map<String, Value>) {
        let payload = {
            let room = self.held();
            let Some(room) = room.get(session_id) else {
                return;
            };
            let controller_token = session
                .get("controller_token")
                .cloned()
                .unwrap_or(Value::Null);
            let owner = session
                .get("mk_owner_token")
                .cloned()
                .unwrap_or(Value::Null);
            let controller = room.controller.as_ref();
            let mut viewers = vec![json!({
                "token": controller_token,
                "username": "Controller",
                "slot": session.get("controller_slot").cloned().unwrap_or(Value::Null),
                "online": controller.is_some(),
                "has_mk": owner == controller_token || owner.is_null(),
                "permission": "controller",
                "publicId": controller.map_or(Value::Null, |connection| json!(connection.public_id)),
                "camera": controller.is_some_and(|connection| connection.camera),
                "mic": controller.is_some_and(|connection| connection.mic),
            })];
            for viewer in session
                .get("viewers")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                let mut info = viewer.as_object().cloned().unwrap_or_default();
                let token = viewer.get("token").cloned().unwrap_or(Value::Null);
                let online = token.as_str().and_then(|token| room.viewers.get(token));
                info.insert("has_mk".into(), json!(owner == token));
                info.insert("online".into(), json!(online.is_some()));
                info.insert("camera".into(), json!(false));
                info.insert("mic".into(), json!(false));
                if let Some(connection) = online {
                    info.insert("publicId".into(), json!(connection.public_id));
                    info.insert("camera".into(), json!(connection.camera));
                    info.insert("mic".into(), json!(connection.mic));
                }
                viewers.push(Value::Object(info));
            }
            json!({
                "type": "state_update",
                "viewers": viewers,
                "designated_speaker": session.get("designated_speaker").cloned().unwrap_or(Value::Null),
            })
        };
        self.broadcast(session_id, &payload);
    }

    /// Whether a room has as many viewers connected as its rules allow, not counting `token`.
    #[must_use]
    pub fn is_full(
        &self,
        session_id: &str,
        rules: &Map<String, Value>,
        token: Option<&str>,
    ) -> bool {
        full(self.held().get(session_id), rules, token)
    }
}

/// [`Rooms::is_full`] for a caller that holds the rooms and takes the place in the same hold.
#[must_use]
pub fn full(room: Option<&Room>, rules: &Map<String, Value>, token: Option<&str>) -> bool {
    let limit = rules
        .get("max_viewers")
        .and_then(Value::as_i64)
        .unwrap_or(-1);
    if limit < 0 {
        return false;
    }
    let connected = room.map_or(0, |room| {
        room.viewers
            .keys()
            .filter(|other| Some(other.as_str()) != token)
            .count()
    });
    i64::try_from(connected).unwrap_or(i64::MAX) >= limit
}

/// The rules a room runs under, as its session record keeps them.
#[must_use]
pub fn rules_of(session: &Map<String, Value>) -> Map<String, Value> {
    let defaults = crate::collaboration_profiles::default_rules();
    match session.get("collaboration_rules") {
        Some(Value::Object(kept)) => defaults
            .into_iter()
            .map(|(key, default)| {
                let value = kept.get(&key).cloned().unwrap_or(default);
                (key, value)
            })
            .collect(),
        _ => defaults,
    }
}

/// The actions each feature of a room's rules gates.
fn gate(action: &str) -> Option<&'static str> {
    Some(match action {
        "send_chat_message" => "chat",
        "video_state" => "webcams",
        "audio_state" | "set_designated_speaker" => "microphones",
        "get_apps" | "stop_app" | "restart_app" | "swap_app" => "app_switcher",
        "assign_slot" | "release_slot" => "gamepads",
        "assign_mk" => "input_handoff",
        _ => return None,
    })
}

/// Whether a room's rules let a participant's message `action` through.
#[must_use]
pub fn action_allowed(rules: &Map<String, Value>, action: Option<&str>) -> bool {
    if let Some(feature) = action.and_then(gate)
        && !rules.get(feature).is_none_or(|on| truthy(Some(on)))
    {
        return false;
    }
    if matches!(action, Some("client_resolution" | "request_resolutions")) {
        return rules.get("resolution").and_then(Value::as_str) != Some("controller");
    }
    true
}

/// Gamepad slots a session's container presents.
pub const GAMEPAD_SLOTS: i64 = 4;

/// Whether `slot` names one of the container's gamepad slots.
#[must_use]
pub fn valid_slot(slot: &Value) -> bool {
    slot.as_i64()
        .is_some_and(|slot| (1..=GAMEPAD_SLOTS).contains(&slot))
        && !slot.is_f64()
}

/// The gamepad slots a participant's `slot` holds: none, one, or a list.
#[must_use]
pub fn held_slots(value: Option<&Value>) -> Vec<i64> {
    let items: Vec<&Value> = match value {
        Some(Value::Array(items)) => items.iter().collect(),
        Some(one) => vec![one],
        None => Vec::new(),
    };
    items
        .into_iter()
        .filter(|item| item.is_i64() || item.is_u64())
        .filter_map(Value::as_i64)
        .collect()
}

/// `slots` as a participant record and the token table keep them: none, the number, or the list.
#[must_use]
pub fn slot_value(slots: &[i64]) -> Value {
    match slots {
        [] => Value::Null,
        [one] => json!(one),
        many => json!(many),
    }
}

/// Name slots for a room notice: "Gamepad 3", "Gamepads 3 and 4".
#[must_use]
pub fn gamepads_text(slots: &[i64]) -> String {
    match slots {
        [one] => format!("Gamepad {one}"),
        [rest @ .., last] => format!(
            "Gamepads {} and {last}",
            rest.iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(", ")
        ),
        [] => String::new(),
    }
}

/// The token table pushed to a room's containers: each token's role, slots, and whether it holds
/// the mouse and keyboard; a viewer a room with a limit has not let in holds none.
#[must_use]
pub fn initial_tokens(session: &Map<String, Value>) -> Value {
    let owner = session
        .get("mk_owner_token")
        .filter(|owner| truthy(Some(owner)));
    let controller = session
        .get("controller_token")
        .cloned()
        .unwrap_or(Value::Null);
    let key = |token: &Value| crate::yaml::python_str(token);
    let mut tokens = Map::new();
    tokens.insert(
        key(&controller),
        json!({
            "role": "controller",
            "slot": slot_value(&held_slots(session.get("controller_slot"))),
            "mk_control": owner.is_none_or(|owner| *owner == controller),
        }),
    );
    for viewer in session
        .get("viewers")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        if viewer.get("admitted") == Some(&Value::Bool(false)) {
            continue;
        }
        let token = viewer.get("token").cloned().unwrap_or(Value::Null);
        tokens.insert(
            key(&token),
            json!({
                "role": "viewer",
                "slot": slot_value(&held_slots(viewer.get("slot"))),
                "mk_control": session.get("mk_owner_token") == Some(&token),
            }),
        );
    }
    Value::Object(tokens)
}

#[cfg(test)]
mod tests;
