// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Secrets a shared record keeps sealed under the cluster key, as the Python server's `filecrypt`
//! wraps them: the key is SHA-256 of `sealskin-store-key ` and `store_key`, and a wrapped secret
//! is `{key_id, wrapped, created}`, `wrapped` the base64 of a nonce and the AES-256-GCM
//! ciphertext with [`MAGIC`] as the associated data. `key_id` tells a record wrapped under
//! another key from a damaged one.
//!
//! A user's shared files are sealed on their way to the store under a key of the user's own
//! ([`seal`], [`unseal`]): random, made the first time their files are sent, and kept in the
//! store at `cluster/file_keys/<user>.yml` wrapped under the cluster key, so neither the bucket's
//! keys nor the cluster key alone read a file, and deleting the user's key ([`forget`]) makes
//! every copy of their files unreadable. A sealed file is [`MAGIC`], a nonce, and the AES-256-GCM
//! ciphertext of its content with [`MAGIC`] as the associated data; an object without the header
//! was sent before the key was set and is read as it is.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use aws_lc_rs::aead::{AES_256_GCM, Aad, LessSafeKey, NONCE_LEN, Nonce, UnboundKey};
use aws_lc_rs::digest::{SHA256, digest};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde_json::{Map, Value, json};

/// What every sealed object and secret is bound to.
pub const MAGIC: &[u8] = b"SSKF1";

/// Whether the cluster has a store key, under which shared secrets are sealed.
#[must_use]
pub fn enabled(store_key: &str) -> bool {
    !store_key.is_empty()
}

fn cluster_key(store_key: &str) -> Vec<u8> {
    let mut seed = b"sealskin-store-key ".to_vec();
    seed.extend_from_slice(store_key.as_bytes());
    digest(&SHA256, &seed).as_ref().to_vec()
}

/// What identifies the cluster key in a wrapped secret.
#[must_use]
pub fn key_id(store_key: &str) -> String {
    let mut seed = b"sealskin-store-key-id ".to_vec();
    seed.extend(cluster_key(store_key));
    let hash = digest(&SHA256, &seed);
    hash.as_ref()[..8]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn sealing_key(store_key: &str) -> LessSafeKey {
    #[expect(
        clippy::expect_used,
        reason = "SHA-256 is always an AES-256 key's length"
    )]
    LessSafeKey::new(UnboundKey::new(&AES_256_GCM, &cluster_key(store_key)).expect("a 32-byte key"))
}

/// The record that keeps `data` sealed under the cluster key.
#[must_use]
pub fn wrap(store_key: &str, data: &[u8]) -> Map<String, Value> {
    let nonce: [u8; NONCE_LEN] = aws_lc_rs::rand::generate(&aws_lc_rs::rand::SystemRandom::new())
        .expect("the system's random source")
        .expose();
    let mut sealed = data.to_vec();
    let _ = sealing_key(store_key).seal_in_place_append_tag(
        Nonce::assume_unique_for_key(nonce),
        Aad::from(MAGIC),
        &mut sealed,
    );
    let mut raw = nonce.to_vec();
    raw.extend(sealed);
    let Value::Object(record) = json!({
        "key_id": key_id(store_key),
        "wrapped": STANDARD.encode(raw),
        "created": crate::running::now(),
    }) else {
        unreachable!("an object literal")
    };
    record
}

fn open(key: &[u8], sealed: &[u8], nonce: &[u8]) -> Option<Vec<u8>> {
    let key = LessSafeKey::new(UnboundKey::new(&AES_256_GCM, key).ok()?);
    let nonce = Nonce::try_assume_unique_for_key(nonce).ok()?;
    let mut sealed = sealed.to_vec();
    Some(
        key.open_in_place(nonce, Aad::from(MAGIC), &mut sealed)
            .ok()?
            .to_vec(),
    )
}

/// The bytes a record of [`wrap`] keeps.
///
/// # Errors
///
/// `<what> was wrapped under another SEALSKIN_STORE_KEY.` or `<what> is damaged.`
pub fn unwrap(store_key: &str, record: &Map<String, Value>, what: &str) -> Result<Vec<u8>, String> {
    if record.get("key_id").and_then(Value::as_str) != Some(key_id(store_key).as_str()) {
        return Err(format!(
            "{what} was wrapped under another SEALSKIN_STORE_KEY."
        ));
    }
    let damaged = || format!("{what} is damaged.");
    let wrapped = record.get("wrapped").map_or_else(String::new, |value| {
        value
            .as_str()
            .map_or_else(|| value.to_string(), str::to_owned)
    });
    let mut raw = STANDARD.decode(wrapped).map_err(|_| damaged())?;
    if raw.len() < NONCE_LEN {
        return Err(damaged());
    }
    let sealed = raw.split_off(NONCE_LEN);
    open(&cluster_key(store_key), &sealed, &raw).ok_or_else(damaged)
}

/// Why a user's file could not be sealed or opened.
#[derive(Debug)]
pub enum Trouble {
    /// Another cluster key wrote it, or it was tampered with.
    Unreadable(String),
    /// The user's key could not be read or kept in the store.
    Failed(std::io::Error),
}

impl std::fmt::Display for Trouble {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unreadable(why) => formatter.write_str(why),
            Self::Failed(error) => error.fmt(formatter),
        }
    }
}

/// The users' file keys this node has read, by name.
static KEYS: Mutex<BTreeMap<String, Vec<u8>>> = Mutex::new(BTreeMap::new());

fn key_path(cluster_path: &str, username: &str) -> Option<PathBuf> {
    crate::fsutil::safe_join(
        Path::new(cluster_path),
        &["file_keys", &format!("{username}.yml")],
    )
}

/// A user's file key, made and kept in the store the first time.
///
/// # Errors
///
/// [`Trouble::Unreadable`] for a key wrapped under another cluster key; [`Trouble::Failed`] where
/// the store failed, or another node kept changing the record.
pub fn user_key(store_key: &str, cluster_path: &str, username: &str) -> Result<Vec<u8>, Trouble> {
    let mut keys = KEYS.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(known) = keys.get(username) {
        return Ok(known.clone());
    }
    let path = key_path(cluster_path, username).ok_or_else(|| {
        Trouble::Failed(std::io::Error::other(format!(
            "No key path for '{username}'."
        )))
    })?;
    for _attempt in 0..3 {
        let record = crate::persistence::read_yaml(&path).map_err(Trouble::Failed)?;
        if let Value::Object(record) = &record
            && record
                .get("wrapped")
                .is_some_and(|wrapped| crate::users::truthy(Some(wrapped)))
        {
            let key =
                unwrap(store_key, record, "The user's file key").map_err(Trouble::Unreadable)?;
            keys.insert(username.to_owned(), key.clone());
            return Ok(key);
        }
        let mut key = vec![0u8; 32];
        aws_lc_rs::rand::fill(&mut key).expect("the system's random source");
        match crate::persistence::write_yaml(&path, &Value::Object(wrap(store_key, &key))) {
            Ok(()) => {
                keys.insert(username.to_owned(), key.clone());
                return Ok(key);
            }
            Err(error) if error.to_string() == crate::store::CONFLICT => {}
            Err(error) => return Err(Trouble::Failed(error)),
        }
    }
    Err(Trouble::Failed(std::io::Error::other(
        crate::store::CONFLICT,
    )))
}

/// `data` as it is sent to the store: sealed under the user's key where the cluster has a store
/// key.
///
/// # Errors
///
/// As [`user_key`].
pub fn seal(
    store_key: &str,
    cluster_path: &str,
    username: &str,
    data: &[u8],
) -> Result<Vec<u8>, Trouble> {
    if !enabled(store_key) {
        return Ok(data.to_vec());
    }
    let key = user_key(store_key, cluster_path, username)?;
    let nonce: [u8; NONCE_LEN] = aws_lc_rs::rand::generate(&aws_lc_rs::rand::SystemRandom::new())
        .expect("the system's random source")
        .expose();
    let mut sealed = data.to_vec();
    #[expect(clippy::expect_used, reason = "a user's key is always 32 bytes")]
    LessSafeKey::new(UnboundKey::new(&AES_256_GCM, &key).expect("a 32-byte key"))
        .seal_in_place_append_tag(
            Nonce::assume_unique_for_key(nonce),
            Aad::from(MAGIC),
            &mut sealed,
        )
        .map_err(|_| Trouble::Failed(std::io::Error::other("The file could not be sealed.")))?;
    let mut out = MAGIC.to_vec();
    out.extend_from_slice(&nonce);
    out.extend(sealed);
    Ok(out)
}

/// The content of an object from the store, opened where [`seal`] sealed it.
///
/// # Errors
///
/// [`Trouble::Unreadable`] where the object is sealed and this node cannot open it; as
/// [`user_key`] otherwise.
pub fn unseal(
    store_key: &str,
    cluster_path: &str,
    username: &str,
    data: &[u8],
) -> Result<Vec<u8>, Trouble> {
    let Some(body) = data.strip_prefix(MAGIC) else {
        return Ok(data.to_vec());
    };
    if !enabled(store_key) {
        return Err(Trouble::Unreadable(
            "The file is encrypted and this node has no SEALSKIN_STORE_KEY.".into(),
        ));
    }
    let key = user_key(store_key, cluster_path, username)?;
    let unreadable = || Trouble::Unreadable("The file was encrypted under another key.".into());
    if body.len() < NONCE_LEN {
        return Err(unreadable());
    }
    let (nonce, sealed) = body.split_at(NONCE_LEN);
    open(&key, sealed, nonce).ok_or_else(unreadable)
}

/// Remove a user's file key, after which no copy of their files in the store can be read.
///
/// # Errors
///
/// The store failed.
pub fn forget(cluster_path: &str, username: &str) -> std::io::Result<()> {
    KEYS.lock()
        .unwrap_or_else(PoisonError::into_inner)
        .remove(username);
    match key_path(cluster_path, username) {
        Some(path) => crate::persistence::remove(&path),
        None => Ok(()),
    }
}

/// Drop the keys held in memory, as when the cluster's records changed elsewhere.
pub fn reset() {
    KEYS.lock().unwrap_or_else(PoisonError::into_inner).clear();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_wrapped_secret_opens_under_its_key_alone() {
        let record = wrap("one", b"secret");
        assert_eq!(unwrap("one", &record, "It"), Ok(b"secret".to_vec()));
        assert_eq!(
            unwrap("two", &record, "It"),
            Err("It was wrapped under another SEALSKIN_STORE_KEY.".into())
        );
        let mut damaged = record;
        damaged.insert("wrapped".into(), json!("AAAA"));
        assert_eq!(unwrap("one", &damaged, "It"), Err("It is damaged.".into()));
    }

    #[test]
    fn a_secret_the_python_server_wrapped_opens() {
        // filecrypt.wrap(b'{"join_key": "k"}') with SEALSKIN_STORE_KEY=parity.
        let Value::Object(record) = json!({
            "key_id": "1d9796feb4dc36fa",
            "wrapped": "OKsp7LykMWKmuhlVXv/ArraXGm+61jC2kuI0wrCpbnnvxUmlV0a7l3kwQEWC",
            "created": 1_797_340_927.254_329_7,
        }) else {
            unreachable!("an object literal")
        };
        assert_eq!(key_id("parity"), "1d9796feb4dc36fa");
        assert_eq!(
            unwrap("parity", &record, "It"),
            Ok(br#"{"join_key": "k"}"#.to_vec())
        );
    }
}
