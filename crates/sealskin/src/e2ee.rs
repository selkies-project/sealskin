// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The E2EE handshake's key agreement, RSA alone or RSA with ML-KEM-768, the crypto sessions it
//! opens, and the AES-256-GCM envelopes of their bodies. The client's `lib/e2ee.ts` is the peer.
//!
//! A key-file client authenticates the server by an RSA-PSS signature over a nonce of the
//! server's, then sends a secret only the server can read, from which the session's key comes.
//!
//! **Version 1**: the client wraps a random AES key with RSA-OAEP (SHA-256) under the server's
//! key, and that key is the session's.
//!
//! **Version 2** adds ML-KEM-768 (FIPS 203) beside RSA, so a recording of the session stays sealed
//! unless both are broken. The client opens with its own 32 random bytes and the mechanisms it can
//! use. The server answers with a nonce that binds them ([`nonce`]): [`MARK`], the client's random,
//! the server's, a handshake id, the mechanisms offered and the one taken, and the SHA-256 of an
//! ML-KEM-768 key made for this handshake alone; it signs the nonce and sends the key beside it.
//! The client wraps 32 random bytes with RSA-OAEP and, with ML-KEM-768 taken, encapsulates a
//! second secret to the key. Both ends derive the session key with HKDF-SHA256 over the two
//! secrets, the ML-KEM one first, salted with the SHA-256 of the transcript ([`transcript`]) of
//! the nonce, the server's RSA key, the ML-KEM key, and both ciphertexts; the server returns an
//! HMAC of that hash under a second derived key, which the client checks ([`derive`]). Every
//! nonce carries the mark, a version 1 client's too. A handshake's ML-KEM key lives in memory for
//! [`PENDING_SECONDS`] at most and is used once, and at most [`MAX_PENDING`] handshakes wait.
//!
//! Sessions are held in memory, at most [`MAX_SESSIONS`], those used least recently dropped past
//! that; their clients hand-shake again.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use aws_lc_rs::aead::{AES_128_GCM, AES_256_GCM, Aad, LessSafeKey, NONCE_LEN, Nonce, UnboundKey};
use aws_lc_rs::digest::{SHA256, digest};
use aws_lc_rs::hkdf::{HKDF_SHA256, Salt};
use aws_lc_rs::hmac;
use aws_lc_rs::kem::{Ciphertext, DecapsulationKey, ML_KEM_768};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};

use crate::keys::ServerKey;

/// The handshake version a key file asks of its client, as its `e2ee`.
pub const VERSION: u8 = 2;
/// Opens every nonce the server signs.
pub const MARK: &[u8] = b"SealSkin E2EE v2";
/// The key encapsulation mechanisms a client may offer, each with its bit in the nonce's
/// `offered` byte and its value of the `selected` byte.
pub const KEMS: [(&str, u8); 1] = [("ML-KEM-768", 1)];
/// Bytes of the client's random, of the server's, and of a handshake id.
pub const RANDOM_BYTES: usize = 32;
/// Bytes of a handshake id.
pub const HANDSHAKE_ID_BYTES: usize = 16;
/// Bytes of an RSA-wrapped secret once unwrapped.
pub const SECRET_BYTES: usize = 32;
/// Bytes of an ML-KEM-768 ciphertext.
pub const ML_KEM_768_CIPHERTEXT_BYTES: usize = 1088;
/// Seconds a version 2 handshake may take between its two calls.
pub const PENDING_SECONDS: u64 = 60;
/// The most version 2 handshakes waiting for their exchange at once.
pub const MAX_PENDING: usize = 4096;
/// The most crypto sessions held at once.
pub const MAX_SESSIONS: usize = 4096;
/// HKDF's `info` for the session key.
pub const SESSION_KEY_INFO: &[u8] = b"SealSkin E2EE v2 session key";
/// HKDF's `info` for the key of the server's confirmation.
pub const CONFIRM_KEY_INFO: &[u8] = b"SealSkin E2EE v2 key confirmation";

/// A version 2 exchange the server does not complete, with why for the log.
#[derive(Debug, PartialEq, Eq)]
pub struct Refused(pub &'static str);

/// Bytes from the system's random source.
fn random<const N: usize>() -> [u8; N] {
    let mut bytes = [0; N];
    aws_lc_rs::rand::fill(&mut bytes).expect("the system's random source");
    bytes
}

/// The nonce the server signs: [`MARK`], the two randoms, the id, `offered` and `selected` as a
/// byte each, and the SHA-256 of `kem_key` (zeros for none): 130 bytes.
#[must_use]
pub fn nonce(
    client_random: &[u8],
    server_random: &[u8],
    handshake_id: &[u8],
    offered: u8,
    selected: u8,
    kem_key: &[u8],
) -> Vec<u8> {
    let hash = if kem_key.is_empty() {
        [0; 32]
    } else {
        sha256(kem_key)
    };
    [
        MARK,
        client_random,
        server_random,
        handshake_id,
        &[offered, selected],
        &hash,
    ]
    .concat()
}

fn sha256(data: &[u8]) -> [u8; 32] {
    let mut hash = [0; 32];
    hash.copy_from_slice(digest(&SHA256, data).as_ref());
    hash
}

/// The handshake's transcript: each part after its length as 4 big-endian bytes.
#[must_use]
pub fn transcript(
    signed: &[u8],
    server_key: &[u8],
    kem_key: &[u8],
    kem_ciphertext: &[u8],
    wrapped: &[u8],
) -> Vec<u8> {
    let mut record = Vec::new();
    for part in [signed, server_key, kem_key, kem_ciphertext, wrapped] {
        let length = u32::try_from(part.len()).unwrap_or(u32::MAX);
        record.extend_from_slice(&length.to_be_bytes());
        record.extend_from_slice(part);
    }
    record
}

/// The session key and the server's confirmation of it: HKDF-SHA256 of `secret` salted with the
/// transcript's SHA-256 under [`SESSION_KEY_INFO`], and the HMAC-SHA256 of that hash under the key
/// HKDF gives with [`CONFIRM_KEY_INFO`].
#[must_use]
pub fn derive(secret: &[u8], record: &[u8]) -> ([u8; 32], [u8; 32]) {
    let salt = sha256(record);
    let prk = Salt::new(HKDF_SHA256, &salt).extract(secret);
    let expand = |info: &[u8]| {
        let mut out = [0; 32];
        prk.expand(&[info], HKDF_SHA256)
            .and_then(|okm| okm.fill(&mut out))
            .expect("32 bytes are within HKDF-SHA256's reach");
        out
    };
    let key = expand(SESSION_KEY_INFO);
    let confirm_key = hmac::Key::new(hmac::HMAC_SHA256, &expand(CONFIRM_KEY_INFO));
    let mut confirmation = [0; 32];
    confirmation.copy_from_slice(hmac::sign(&confirm_key, &salt).as_ref());
    (key, confirmation)
}

/// The answer to an initiate.
#[derive(Debug, Serialize)]
pub struct Opening {
    /// The nonce, base64.
    pub nonce: String,
    /// Its RSA-PSS signature, base64.
    pub signature: String,
    /// The handshake the exchange names, for a version 2 client.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub handshake_id: Option<String>,
    /// The handshake's raw ML-KEM-768 public key, base64, when the client offered ML-KEM-768.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kem_public_key: Option<String>,
}

struct Pending {
    nonce: Vec<u8>,
    kem: Option<DecapsulationKey>,
    created: Instant,
}

/// The version 2 handshakes waiting for their exchange, oldest first.
pub struct Handshakes {
    pending: Mutex<IndexMap<String, Pending>>,
    most: usize,
}

impl Default for Handshakes {
    fn default() -> Self {
        Self::with_limit(MAX_PENDING)
    }
}

impl Handshakes {
    /// Handshakes of which at most `most` wait.
    #[must_use]
    pub fn with_limit(most: usize) -> Self {
        Self {
            pending: Mutex::new(IndexMap::new()),
            most,
        }
    }

    /// Answer an initiate with a signed nonce; a version 2 client's also opens its handshake.
    ///
    /// # Errors
    ///
    /// The server's key or aws-lc failing to sign or to make the ML-KEM key.
    pub fn begin(
        &self,
        key: &ServerKey,
        client_random: Option<&[u8]>,
        offer: &[String],
    ) -> Result<Opening, crate::keys::KeyError> {
        let offered = offer.iter().fold(0, |bits, name| {
            bits | KEMS
                .iter()
                .find(|(known, _)| known == name)
                .map_or(0, |(_, bit)| *bit)
        });
        let selected = if client_random.is_some() && offered & KEMS[0].1 != 0 {
            KEMS[0].1
        } else {
            0
        };
        let kem = if selected == 0 {
            None
        } else {
            Some(
                DecapsulationKey::generate(&ML_KEM_768)
                    .map_err(|_| crate::keys::KeyError::new("ML-KEM-768"))?,
            )
        };
        let kem_key = match &kem {
            None => Vec::new(),
            Some(kem) => kem
                .encapsulation_key()
                .and_then(|public| public.key_bytes().map(|bytes| bytes.as_ref().to_vec()))
                .map_err(|_| crate::keys::KeyError::new("ML-KEM-768"))?,
        };
        let handshake_id: [u8; HANDSHAKE_ID_BYTES] = random();
        let zeros = [0; RANDOM_BYTES];
        let signed = nonce(
            client_random.unwrap_or(&zeros),
            &random::<RANDOM_BYTES>(),
            &handshake_id,
            offered,
            selected,
            &kem_key,
        );
        let mut opening = Opening {
            nonce: STANDARD.encode(&signed),
            signature: STANDARD.encode(key.sign(&signed)?),
            handshake_id: None,
            kem_public_key: None,
        };
        if client_random.is_some() {
            let id = STANDARD.encode(handshake_id);
            let mut pending = self
                .pending
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            prune(&mut pending, self.most);
            pending.insert(
                id.clone(),
                Pending {
                    nonce: signed,
                    kem,
                    created: Instant::now(),
                },
            );
            opening.handshake_id = Some(id);
            opening.kem_public_key = (!kem_key.is_empty()).then(|| STANDARD.encode(&kem_key));
        }
        Ok(opening)
    }

    /// Finish a version 2 handshake, once: the session key and the confirmation, as [`derive`]
    /// gives them.
    ///
    /// # Errors
    ///
    /// A handshake unknown, used, or past [`PENDING_SECONDS`], an ML-KEM ciphertext the handshake
    /// does not call for or none where it does, or a secret that does not open.
    pub fn complete(
        &self,
        key: &ServerKey,
        handshake_id: &str,
        wrapped: &[u8],
        kem_ciphertext: Option<&[u8]>,
    ) -> Result<([u8; 32], [u8; 32]), Refused> {
        let pending = self
            .pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .shift_remove(handshake_id)
            .filter(|pending| pending.created.elapsed() <= Duration::from_secs(PENDING_SECONDS))
            .ok_or(Refused("unknown, used, or expired handshake"))?;
        if pending.kem.is_some() != kem_ciphertext.is_some() {
            return Err(Refused(
                "an ML-KEM ciphertext the handshake does not call for, or none where it does",
            ));
        }
        let secret = key
            .unwrap(wrapped)
            .map_err(|_| Refused("the wrapped secret does not open"))?;
        if secret.len() != SECRET_BYTES {
            return Err(Refused("the wrapped secret is not 32 bytes"));
        }
        let (mut shared, mut kem_key) = (Vec::new(), Vec::new());
        if let Some(kem) = &pending.kem {
            let ciphertext = kem_ciphertext.unwrap_or_default();
            if ciphertext.len() != ML_KEM_768_CIPHERTEXT_BYTES {
                return Err(Refused("the ML-KEM ciphertext is not 1088 bytes"));
            }
            kem_key = kem
                .encapsulation_key()
                .and_then(|public| public.key_bytes().map(|bytes| bytes.as_ref().to_vec()))
                .map_err(|_| Refused("the ML-KEM key does not encode"))?;
            shared = kem
                .decapsulate(Ciphertext::from(ciphertext))
                .map_err(|_| Refused("the ML-KEM ciphertext does not open"))?
                .as_ref()
                .to_vec();
        }
        let record = transcript(
            &pending.nonce,
            key.public_der(),
            &kem_key,
            kem_ciphertext.unwrap_or_default(),
            wrapped,
        );
        Ok(derive(&[shared, secret].concat(), &record))
    }
}

/// Drop the waiting handshakes past [`PENDING_SECONDS`], and the oldest past `most`.
fn prune(pending: &mut IndexMap<String, Pending>, most: usize) {
    let limit = Duration::from_secs(PENDING_SECONDS);
    while let Some((_, oldest)) = pending.first() {
        if oldest.created.elapsed() <= limit && pending.len() < most {
            break;
        }
        pending.shift_remove_index(0);
    }
}

/// An AES-GCM envelope: what every sealed body is.
#[derive(Debug, Deserialize, Serialize)]
pub struct Envelope {
    /// The 12-byte IV, base64.
    pub iv: String,
    /// The ciphertext and its tag, base64.
    pub ciphertext: String,
}

/// A session's AES-GCM key: 256 bits from a handshake, or 128 from a version 1 client that made
/// one that short.
fn aead_key(key: &[u8]) -> Option<LessSafeKey> {
    let algorithm = match key.len() {
        16 => &AES_128_GCM,
        32 => &AES_256_GCM,
        _ => return None,
    };
    UnboundKey::new(algorithm, key).ok().map(LessSafeKey::new)
}

/// Seal a body for a session.
#[must_use]
pub fn seal(key: &[u8], plaintext: &[u8]) -> Option<Envelope> {
    let sealing = aead_key(key)?;
    let iv: [u8; NONCE_LEN] = random();
    let mut data = plaintext.to_vec();
    sealing
        .seal_in_place_append_tag(Nonce::assume_unique_for_key(iv), Aad::empty(), &mut data)
        .ok()?;
    Some(Envelope {
        iv: STANDARD.encode(iv),
        ciphertext: STANDARD.encode(data),
    })
}

/// Open a session's envelope.
#[must_use]
pub fn open(key: &[u8], envelope: &Envelope) -> Option<Vec<u8>> {
    let opening = aead_key(key)?;
    let iv: [u8; NONCE_LEN] = STANDARD.decode(&envelope.iv).ok()?.try_into().ok()?;
    let mut data = STANDARD.decode(&envelope.ciphertext).ok()?;
    let plaintext = opening
        .open_in_place(Nonce::assume_unique_for_key(iv), Aad::empty(), &mut data)
        .ok()?;
    Some(plaintext.to_vec())
}

struct Session {
    key: Vec<u8>,
    last_used: Instant,
}

/// The crypto sessions the handshakes opened, by id.
pub struct Sessions {
    held: Mutex<HashMap<String, Session>>,
    most: usize,
}

impl Default for Sessions {
    fn default() -> Self {
        Self::with_limit(MAX_SESSIONS)
    }
}

impl Sessions {
    /// Sessions of which at most `most` are held.
    #[must_use]
    pub fn with_limit(most: usize) -> Self {
        Self {
            held: Mutex::new(HashMap::new()),
            most,
        }
    }

    /// Hold a negotiated key, dropping the sessions idle past `ttl` and those used least recently
    /// past the limit, and return its new id: 16 random bytes in hex.
    pub fn register(&self, key: Vec<u8>, ttl: Duration) -> String {
        let mut held = self
            .held
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        held.retain(|_, session| session.last_used.elapsed() <= ttl);
        let excess = (held.len() + 1).saturating_sub(self.most);
        if excess > 0 {
            let mut idle: Vec<(String, Instant)> = held
                .iter()
                .map(|(id, session)| (id.clone(), session.last_used))
                .collect();
            idle.sort_by_key(|(_, used)| *used);
            for (id, _) in idle.into_iter().take(excess) {
                held.remove(&id);
            }
            log::warn!(
                "Dropped {excess} E2EE session(s) used least recently: {} held.",
                self.most
            );
        }
        let id: String = random::<16>()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        held.insert(
            id.clone(),
            Session {
                key,
                last_used: Instant::now(),
            },
        );
        id
    }

    /// The key of a session, marking it used.
    #[must_use]
    pub fn touch(&self, id: &str) -> Option<Vec<u8>> {
        let mut held = self
            .held
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        held.get_mut(id).map(|session| {
            session.last_used = Instant::now();
            session.key.clone()
        })
    }

    /// Drop the sessions idle past `ttl`; how many went.
    pub fn prune(&self, ttl: Duration) -> usize {
        let mut held = self
            .held
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let before = held.len();
        held.retain(|_, session| session.last_used.elapsed() <= ttl);
        let pruned = before - held.len();
        if pruned > 0 {
            crate::log_as!(
                "app.security",
                debug,
                "Pruned {pruned} idle crypto session(s)."
            );
        }
        pruned
    }
}

#[cfg(test)]
mod tests;
