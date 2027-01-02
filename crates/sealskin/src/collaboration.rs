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

/// Where a socket's messages go: a queue of [`QUEUE`], and of [`QUEUE_BYTES`]. Media takes half of
/// it at most, and a packet that does not fit is dropped, as a lost one; any other message that
/// does not fit closes the socket, whose page connects again and is sent the room's state afresh.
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
        // Media leaves half of the queue to the rest, so that no camera closes a slow socket.
        let (bytes, room) = if media {
            (QUEUE_BYTES / 2, self.sender.capacity() > QUEUE / 2)
        } else {
            (QUEUE_BYTES, true)
        };
        if room && held.saturating_add(size) <= bytes {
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
    /// Whether the server closed it, after which nothing it sends is taken.
    pub closed: bool,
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

/// What came of the last table pushed.
pub struct Pushed {
    /// How many of the pushes asked for it answers.
    pub answered: u64,
    /// Whether every container took it.
    pub taken: bool,
    /// Whether the container the room shows did.
    pub shown: bool,
}

impl Default for Pushed {
    /// Before any push the containers have the table they started with.
    fn default() -> Self {
        Self {
            answered: 0,
            taken: true,
            shown: true,
        }
    }
}

/// One session's pushes of its token table, a turn after the other.
#[derive(Default)]
pub struct Pushes {
    /// Pushes asked for so far.
    pub asked: AtomicU64,
    /// The last of them.
    pub done: tokio::sync::Mutex<Pushed>,
    /// Whether a table that was not taken is to be pushed again.
    pub again: std::sync::atomic::AtomicBool,
}

/// How long a guest who is not in the room is one who may come at any moment: who is asked for a
/// name yet, or whose device sleeps.
const AWAY: std::time::Duration = std::time::Duration::from_secs(600);

struct Away {
    since: std::time::Instant,
    was_in: bool,
}

/// How a viewer who is not in the room is kept, the first to be forgotten first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Kept {
    /// They are away for longer than [`AWAY`].
    Long,
    /// They opened the link just now and were not in the room yet.
    Expected,
    /// They left just now.
    Left,
}

/// How often a room is told the whole list of its people.
struct States {
    allowance: Allowance,
    /// Whether one is on its way, which tells all that changes until then.
    due: bool,
}

impl Default for States {
    /// A list each for those who come at once as after a restart, and then one in 200 ms, which
    /// a hundred people's pages follow over a line of 2 Mbit/s.
    fn default() -> Self {
        Self {
            allowance: Allowance::new(30.0, 5.0),
            due: false,
        }
    }
}

/// Every room with a socket open, and what the rooms share.
#[derive(Default)]
pub struct Rooms {
    rooms: Mutex<HashMap<String, Room>>,
    alias_keys: Mutex<HashMap<String, [u8; 16]>>,
    /// The control-plane URL that last took a token push, by container address.
    pub endpoints: Mutex<HashMap<String, String>>,
    pushes: Mutex<HashMap<String, std::sync::Arc<Pushes>>>,
    left: Mutex<HashMap<String, u64>>,
    away: Mutex<HashMap<String, Away>>,
    allowances: Mutex<HashMap<String, HashMap<String, SharedAllowances>>>,
    states: Mutex<HashMap<String, States>>,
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
        if let Some(room) = self.held().get_mut(session_id) {
            for connection in room.controller.iter_mut().chain(room.viewers.values_mut()) {
                connection.closed = true;
                connection.sender.push(Out::Close(1008));
            }
        }
    }

    /// Whether a connection still has its place in the room: the server did not close it, and no
    /// later one of its token took it. None names the controller.
    #[must_use]
    pub fn holds(&self, session_id: &str, token: Option<&str>, id: u64) -> bool {
        self.held().get(session_id).is_some_and(|room| {
            match token {
                Some(token) => room.viewers.get(token),
                None => room.controller.as_ref(),
            }
            .is_some_and(|connection| connection.id == id && !connection.closed)
        })
    }

    /// A session's pushes of its token table.
    pub fn pushes(&self, session_id: &str) -> std::sync::Arc<Pushes> {
        self.pushes
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entry(session_id.to_owned())
            .or_default()
            .clone()
    }

    /// What one participant may send, the same over every connection of theirs. Those of others
    /// who are gone and could start afresh are forgotten.
    pub fn allowances(&self, session_id: &str, token: &str) -> SharedAllowances {
        let mut all = self
            .allowances
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let room = all.entry(session_id.to_owned()).or_default();
        room.retain(|_, held| {
            std::sync::Arc::strong_count(held) > 1
                || !held
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .is_full()
        });
        room.entry(token.to_owned()).or_default().clone()
    }

    /// After how long a room is to be told the list of its `people` again; none where that is on
    /// its way already. Each past two hundred makes the next wait longer, as a list costs by how
    /// long it is for everyone it goes to.
    pub fn state_due(&self, session_id: &str, people: u32) -> Option<std::time::Duration> {
        let mut states = self.states.lock().unwrap_or_else(PoisonError::into_inner);
        let states = states.entry(session_id.to_owned()).or_default();
        if states.due {
            return None;
        }
        let wait = states.allowance.owe(f64::from(people.max(200)) / 200.0);
        states.due = !wait.is_zero();
        Some(wait)
    }

    /// Keep that the list on its way is sent now: what changes from here on needs another.
    pub fn state_sent(&self, session_id: &str) {
        if let Some(states) = self
            .states
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get_mut(session_id)
        {
            states.due = false;
        }
    }

    /// Forget a session's pushes and allowances, once it has ended.
    pub fn drop_session(&self, session_id: &str) {
        self.states
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(session_id);
        self.allowances
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(session_id);
        self.pushes
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(session_id);
    }

    /// Keep since when a viewer is not in the room, and whether they were in it before.
    pub fn is_away(&self, token: &str, was_in: bool) {
        let mut away = self.away.lock().unwrap_or_else(PoisonError::into_inner);
        away.retain(|_, away| away.since.elapsed() < AWAY);
        let since = std::time::Instant::now();
        away.insert(token.to_owned(), Away { since, was_in });
    }

    /// How a viewer who is away is kept.
    pub fn kept(&self, token: &str) -> Kept {
        let away = self.away.lock().unwrap_or_else(PoisonError::into_inner);
        match away.get(token).filter(|away| away.since.elapsed() < AWAY) {
            None => Kept::Long,
            Some(away) if away.was_in => Kept::Left,
            Some(_) => Kept::Expected,
        }
    }

    /// Have everyone who is away be so for long, for tests.
    #[cfg(test)]
    pub fn all_away_for_long(&self) {
        self.away
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
    }

    /// Keep that a viewer left just now; what tells this time from a later one.
    pub fn leaves(&self, token: &str) -> u64 {
        self.is_away(token, true);
        let id = self.next_id();
        self.left
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(token.to_owned(), id);
        id
    }

    /// Whether a viewer has not left again since the time of `id`, which is forgotten then.
    pub fn left_last(&self, token: &str, id: u64) -> bool {
        let mut left = self.left.lock().unwrap_or_else(PoisonError::into_inner);
        let last = left.get(token) == Some(&id);
        if last {
            left.remove(token);
        }
        last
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

    /// `payload` with every participant's token an alias, as viewers receive it but for their own.
    fn aliased(&self, session_id: &str, payload: &Value) -> Value {
        let seen = |token: &Value| match token.as_str() {
            Some(text) => Value::String(self.alias(session_id, text)),
            None => token.clone(),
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
        if room.viewers.is_empty() {
            return;
        }
        // Aliased and written once, not for each: the list of people is as long as the room is full.
        let text = self.aliased(session_id, payload).to_string();
        let names_tokens = matches!(
            payload.get("type").and_then(Value::as_str),
            Some("state_update" | "resolution_update" | "control")
        );
        for (token, viewer) in &room.viewers {
            let mut text = text.clone();
            if names_tokens {
                // The quotes around a key are never those of a text in it, which are escaped.
                let alias = json!(self.alias(session_id, token)).to_string();
                let own = json!(token).to_string();
                for key in [r#"token":"#, r#""designated_speaker":"#] {
                    text = text.replace(&format!("{key}{alias}"), &format!("{key}{own}"));
                }
            }
            viewer.sender.push(Out::Text(text));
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

/// The viewers a room takes whose rules set no limit, the most a rule may set: everyone is told of
/// everyone, so each more costs all the others.
const MOST_VIEWERS: i64 = 1000;

/// [`Rooms::is_full`] for a caller that holds the rooms and takes the place in the same hold.
#[must_use]
pub fn full(room: Option<&Room>, rules: &Map<String, Value>, token: Option<&str>) -> bool {
    let limit = rules
        .get("max_viewers")
        .and_then(Value::as_i64)
        .filter(|limit| *limit >= 0)
        .unwrap_or(MOST_VIEWERS);
    let connected = room.map_or(0, |room| {
        room.viewers
            .keys()
            .filter(|other| Some(other.as_str()) != token)
            .count()
    });
    i64::try_from(connected).unwrap_or(i64::MAX) >= limit
}

/// What a socket may send: so much at once, and so much a second after that.
pub struct Allowance {
    left: f64,
    burst: f64,
    a_second: f64,
    at: std::time::Instant,
}

impl Allowance {
    /// An allowance of `burst` at once and `a_second` from then on.
    #[must_use]
    pub fn new(burst: f64, a_second: f64) -> Self {
        Self {
            left: burst,
            burst,
            a_second,
            at: std::time::Instant::now(),
        }
    }

    /// Whether all of it is there, as in a new one.
    fn is_full(&mut self) -> bool {
        self.refill();
        self.left >= self.burst
    }

    fn refill(&mut self) {
        let now = std::time::Instant::now();
        let gained = now.duration_since(self.at).as_secs_f64() * self.a_second;
        self.left = (self.left + gained).min(self.burst);
        self.at = now;
    }

    /// Take `cost` if there is as much; whether there was.
    pub fn take(&mut self, cost: f64) -> bool {
        self.refill();
        let enough = self.left >= cost;
        if enough {
            self.left -= cost;
        }
        enough
    }

    /// Take `cost`, and how long to wait before what it is for.
    pub fn owe(&mut self, cost: f64) -> std::time::Duration {
        self.refill();
        self.left -= cost;
        std::time::Duration::from_secs_f64((-self.left / self.a_second).max(0.0))
    }
}

/// What one participant of a room may send.
pub struct Allowances {
    /// Connections to the room, each of which tells everyone of a coming and a going.
    pub joins: Allowance,
    /// Messages, each of which is told to everyone.
    pub messages: Allowance,
    /// The chat messages of them.
    pub chats: Allowance,
    /// Media packets.
    pub packets: Allowance,
    /// The bytes of them.
    pub media_bytes: Allowance,
}

/// [`Allowances`] as the connections of one participant share them.
pub type SharedAllowances = std::sync::Arc<Mutex<Allowances>>;

impl Default for Allowances {
    /// Far above what the room page sends. It connects again after a second at the soonest; a
    /// camera and a microphone make some 80 packets a second, and come in a heap after a stall.
    fn default() -> Self {
        Self {
            joins: Allowance::new(20.0, 1.0),
            messages: Allowance::new(60.0, 10.0),
            chats: Allowance::new(10.0, 2.0),
            packets: Allowance::new(1000.0, 300.0),
            media_bytes: Allowance::new(4.0 * 1024.0 * 1024.0, 1024.0 * 1024.0),
        }
    }
}

impl Allowances {
    fn is_full(&mut self) -> bool {
        [
            &mut self.joins,
            &mut self.messages,
            &mut self.chats,
            &mut self.packets,
            &mut self.media_bytes,
        ]
        .into_iter()
        .all(Allowance::is_full)
    }
}

/// Whether a media packet is one the room relays: a camera's or a microphone's, as the room page
/// sends them, and a key frame of a size a camera's picture has there.
#[must_use]
pub fn is_media(packet: &[u8]) -> bool {
    /// Pixels of a picture a side may have.
    const SIDE: u16 = 1280;
    match packet.get(8) {
        // A VP8 key frame names its size behind a tag of three bytes and a start code (RFC 6386, 9.1).
        Some(0x01) if packet.get(10).is_some_and(|tag| tag & 1 == 0) => {
            let side = |at: usize| match packet.get(at..at + 2) {
                Some(&[low, high]) => u16::from_le_bytes([low, high]) & 0x3fff,
                _ => u16::MAX,
            };
            packet.get(13..16) == Some(&[0x9d, 0x01, 0x2a])
                && (1..=SIDE).contains(&side(16))
                && (1..=SIDE).contains(&side(18))
        }
        Some(0x01..=0x04) => true,
        _ => false,
    }
}

/// Whether a character is none of a name: it steers how the text around it is drawn, or is not
/// drawn itself.
fn undrawn(ch: char) -> bool {
    ch.is_control()
        || matches!(ch, '\u{ad}' | '\u{34f}' | '\u{61c}' | '\u{115f}' | '\u{1160}' | '\u{17b4}' | '\u{17b5}'
            | '\u{180b}'..='\u{180f}' | '\u{200b}' | '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}'
            | '\u{2060}'..='\u{206f}' | '\u{2800}' | '\u{3164}' | '\u{feff}' | '\u{ffa0}' | '\u{fff0}'..='\u{fffb}'
            | '\u{1bca0}'..='\u{1bca3}' | '\u{1d173}'..='\u{1d17a}' | '\u{e0000}'..='\u{e0fff}')
}

/// Whether a character only changes how those beside it are drawn: a joiner, which several scripts
/// and emoji are written with, or a variation selector.
fn joins(ch: char) -> bool {
    matches!(ch, '\u{200c}' | '\u{200d}' | '\u{fe00}'..='\u{fe0f}')
}

/// A name as the room shows it, without the characters that are none of it; none where nothing is
/// left, or where it reads as what the room calls its controller.
#[must_use]
pub fn shown_name(name: &str) -> Option<String> {
    let name: String = name.chars().filter(|ch| !undrawn(*ch)).collect();
    let name = name.split_whitespace().collect::<Vec<_>>().join(" ");
    let letters: String = looks(name.trim_matches(|ch: char| !ch.is_alphabetic()))
        .chars()
        .filter(|ch| ch.is_alphabetic())
        .collect();
    (!name.chars().all(joins) && letters != looks("Controller")).then_some(name)
}

/// A name as it looks at a glance, by which one is told from another: without regard to case, and
/// with the letters and digits that are drawn much the same as one.
#[must_use]
pub fn looks(name: &str) -> String {
    name.chars()
        .filter(|ch| !joins(*ch))
        .map(|ch| match ch {
            // The full-width forms of ASCII, and below, letters of Greek, Cyrillic, and Armenian.
            '\u{ff01}'..='\u{ff5e}' => char::from_u32(u32::from(ch) - 0xfee0).unwrap_or(ch),
            _ => ch,
        })
        .flat_map(char::to_lowercase)
        .map(|ch| match ch {
            'i' | '1' | '|' | '\u{131}' | '\u{456}' | '\u{3b9}' | '\u{4cf}' => 'l',
            '0' | '\u{43e}' | '\u{3bf}' | '\u{585}' => 'o',
            '\u{430}' | '\u{3b1}' => 'a',
            '\u{432}' | '\u{3b2}' => 'b',
            '\u{441}' | '\u{3f2}' => 'c',
            '\u{501}' => 'd',
            '\u{435}' | '\u{3b5}' => 'e',
            '\u{4bb}' | '\u{43d}' => 'h',
            '\u{458}' => 'j',
            '\u{43a}' | '\u{3ba}' => 'k',
            '\u{43c}' | '\u{3bc}' => 'm',
            '\u{43f}' | '\u{3b7}' | '\u{578}' => 'n',
            '\u{440}' | '\u{3c1}' => 'p',
            '\u{433}' => 'r',
            '\u{455}' => 's',
            '\u{442}' | '\u{3c4}' => 't',
            '\u{3c5}' => 'u',
            '\u{475}' | '\u{3bd}' => 'v',
            '\u{445}' | '\u{3c7}' => 'x',
            '\u{443}' => 'y',
            _ => ch,
        })
        .collect()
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
/// the mouse and keyboard; a viewer who is not in the room holds none.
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
