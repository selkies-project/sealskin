// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Secrets a shared record keeps sealed under the cluster key, as the Python server's `filecrypt`
//! wraps them: the key is SHA-256 of `sealskin-store-key ` and `store_key`, and a wrapped secret
//! is `{key_id, wrapped, created}`, `wrapped` the base64 of a nonce and the AES-256-GCM
//! ciphertext with [`MAGIC`] as the associated data. `key_id` tells a record wrapped under
//! another key from a damaged one.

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
    let mut nonce = [0u8; NONCE_LEN];
    let _ = aws_lc_rs::rand::fill(&mut nonce);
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
    let mut sealed = raw.split_off(NONCE_LEN);
    let nonce = Nonce::try_assume_unique_for_key(&raw).map_err(|_| damaged())?;
    let opened = sealing_key(store_key)
        .open_in_place(nonce, Aad::from(MAGIC), &mut sealed)
        .map_err(|_| damaged())?;
    Ok(opened.to_vec())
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
