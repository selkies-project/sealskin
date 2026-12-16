// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The handshake against its peers: the vector `server/tests/e2ee_v2_vector.json` the Python
//! server and the client share, what the Python server made of an exchange
//! (`tests/fixtures/e2ee/python.json`), and what this server makes of one
//! (`tests/fixtures/e2ee/rust.json`), which `server/tests/test_e2ee_rust_peer.py` opens in Python.

use super::*;
use aws_lc_rs::kem::EncapsulationKey;
use aws_lc_rs::rsa::{OaepPublicEncryptingKey, PublicEncryptingKey};
use aws_lc_rs::signature::{RSA_PSS_2048_8192_SHA256, UnparsedPublicKey};
use serde_json::{Value, json};

const FIXTURES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/e2ee");

fn read_json(path: &str) -> Value {
    serde_json::from_str(&std::fs::read_to_string(path).expect("a fixture")).expect("JSON")
}

fn bytes(value: &Value) -> Vec<u8> {
    STANDARD
        .decode(value.as_str().expect("base64"))
        .expect("base64")
}

fn server_key() -> ServerKey {
    ServerKey::load(std::path::Path::new(&format!("{FIXTURES}/server_key.pem"))).expect("the key")
}

fn envelope(value: &Value) -> Envelope {
    serde_json::from_value(value.clone()).expect("an envelope")
}

#[test]
fn the_shared_vector_derives_the_same_nonce_and_keys() {
    let vector = read_json(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../server/tests/e2ee_v2_vector.json"
    ));
    for (case, kem_key, kem_ciphertext, secret) in [
        (
            "hybrid",
            bytes(&vector["kem_public_key"]),
            bytes(&vector["kem_ciphertext"]),
            [
                bytes(&vector["ml_kem_secret"]),
                bytes(&vector["rsa_secret"]),
            ]
            .concat(),
        ),
        (
            "rsa_only",
            Vec::new(),
            Vec::new(),
            bytes(&vector["rsa_secret"]),
        ),
    ] {
        let expected = &vector[case];
        let offered = u8::try_from(expected["offered"].as_u64().expect("a byte")).expect("a byte");
        let selected =
            u8::try_from(expected["selected"].as_u64().expect("a byte")).expect("a byte");
        let signed = nonce(
            &bytes(&vector["client_random"]),
            &bytes(&vector["server_random"]),
            &bytes(&vector["handshake_id"]),
            offered,
            selected,
            &kem_key,
        );
        assert_eq!(STANDARD.encode(&signed), expected["nonce"], "{case}");
        let record = transcript(
            &signed,
            &bytes(&vector["server_key"]),
            &kem_key,
            &kem_ciphertext,
            &bytes(&vector["wrapped"]),
        );
        let (key, confirmation) = derive(&secret, &record);
        let hash: String = digest(&SHA256, &record)
            .as_ref()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        assert_eq!(hash, expected["transcript_sha256"], "{case}");
        assert_eq!(STANDARD.encode(key), expected["key"], "{case}");
        assert_eq!(STANDARD.encode(confirmation), expected["confirm"], "{case}");
    }
}

#[test]
fn what_the_python_server_sealed_opens_here() {
    let python = read_json(&format!("{FIXTURES}/python.json"));
    let key = server_key();
    let pkcs1 = ServerKey::load(std::path::Path::new(&format!(
        "{FIXTURES}/server_key_pkcs1.pem"
    )))
    .expect("PKCS#1");
    assert_eq!(
        key.public_der(),
        pkcs1.public_der(),
        "the same key in either form"
    );
    assert_eq!(key.public_pem(), python["server_public_key"]);
    let body = python["body"].as_str().expect("the body").as_bytes();

    let first = &python["first"];
    let unwrapped = pkcs1
        .unwrap(&bytes(&first["encrypted_session_key"]))
        .expect("the first version's key");
    assert_eq!(unwrapped, bytes(&first["key"]));
    assert_eq!(
        open(&unwrapped, &envelope(&first["envelope"])).expect("opened"),
        body
    );

    let second = &python["second"];
    let wrapped = bytes(&second["encrypted_session_key"]);
    let secret = key.unwrap(&wrapped).expect("the second version's secret");
    assert_eq!(secret, bytes(&second["secret"]));
    let (session_key, confirmation) = derive(
        &secret,
        &transcript(
            &bytes(&second["nonce"]),
            key.public_der(),
            &[],
            &[],
            &wrapped,
        ),
    );
    assert_eq!(STANDARD.encode(session_key), second["key"]);
    assert_eq!(STANDARD.encode(confirmation), second["confirm"]);
    assert_eq!(
        open(&session_key, &envelope(&second["envelope"])).expect("opened"),
        body
    );
    assert!(
        open(&session_key, &envelope(&first["envelope"])).is_none(),
        "another key's envelope"
    );
}

/// A client's half of a version 2 handshake, as `lib/e2ee.ts` does it: the signature checked, a
/// secret wrapped, and with ML-KEM-768 taken a second one encapsulated.
fn client(key: &ServerKey, opening: &Opening) -> (Vec<u8>, Option<Vec<u8>>, [u8; 32], [u8; 32]) {
    let signed = STANDARD.decode(&opening.nonce).expect("base64");
    UnparsedPublicKey::new(&RSA_PSS_2048_8192_SHA256, key.public_der())
        .verify(
            &signed,
            &STANDARD.decode(&opening.signature).expect("base64"),
        )
        .expect("the server signed its nonce");
    assert!(signed.starts_with(MARK));
    let secret: [u8; 32] = random();
    let public = OaepPublicEncryptingKey::new(
        PublicEncryptingKey::from_der(key.public_der()).expect("SPKI"),
    )
    .expect("OAEP");
    let mut wrapped = vec![0; public.ciphertext_size()];
    let wrapped = public
        .encrypt(
            &aws_lc_rs::rsa::OAEP_SHA256_MGF1SHA256,
            &secret,
            &mut wrapped,
            None,
        )
        .expect("wrapped")
        .to_vec();
    let (kem_key, kem_ciphertext, shared) = match &opening.kem_public_key {
        None => (Vec::new(), None, Vec::new()),
        Some(public) => {
            let raw = STANDARD.decode(public).expect("base64");
            assert_eq!(&signed[98..130], sha256(&raw), "the nonce binds the key");
            let (ciphertext, shared) = EncapsulationKey::new(&ML_KEM_768, &raw)
                .expect("a key")
                .encapsulate()
                .expect("encapsulated");
            (
                raw,
                Some(ciphertext.as_ref().to_vec()),
                shared.as_ref().to_vec(),
            )
        }
    };
    let record = transcript(
        &signed,
        key.public_der(),
        &kem_key,
        kem_ciphertext.as_deref().unwrap_or_default(),
        &wrapped,
    );
    let (session_key, confirmation) = derive(&[shared, secret.to_vec()].concat(), &record);
    (wrapped, kem_ciphertext, session_key, confirmation)
}

#[test]
fn a_version_2_handshake_agrees_on_a_key_with_and_without_ml_kem() {
    let key = server_key();
    let handshakes = Handshakes::default();
    for kem in [true, false] {
        let offer = if kem {
            vec!["ML-KEM-768".to_owned(), "X-NONE".to_owned()]
        } else {
            Vec::new()
        };
        let opening = handshakes
            .begin(&key, Some(&[7; 32]), &offer)
            .expect("an opening");
        assert_eq!(opening.kem_public_key.is_some(), kem);
        let (wrapped, kem_ciphertext, session_key, confirmation) = client(&key, &opening);
        let id = opening.handshake_id.expect("an id");
        let agreed = handshakes
            .complete(&key, &id, &wrapped, kem_ciphertext.as_deref())
            .expect("completed");
        assert_eq!(agreed, (session_key, confirmation), "kem: {kem}");
        assert_eq!(
            handshakes.complete(&key, &id, &wrapped, kem_ciphertext.as_deref()),
            Err(Refused("unknown, used, or expired handshake")),
            "a handshake completes once"
        );
    }
}

#[test]
fn an_exchange_that_does_not_fit_its_handshake_is_refused() {
    let key = server_key();
    let handshakes = Handshakes::default();
    let opening = handshakes
        .begin(&key, Some(&[1; 32]), &["ML-KEM-768".to_owned()])
        .expect("an opening");
    let (wrapped, _, _, _) = client(&key, &opening);
    let id = opening.handshake_id.expect("an id");
    assert!(
        handshakes.complete(&key, &id, &wrapped, None).is_err(),
        "no ML-KEM ciphertext where it is called for"
    );
    let opening = handshakes
        .begin(&key, Some(&[1; 32]), &[])
        .expect("an opening");
    let id = opening.handshake_id.expect("an id");
    assert_eq!(
        handshakes.complete(&key, &id, b"AAAA", None),
        Err(Refused("the wrapped secret does not open"))
    );
    let first = handshakes
        .begin(&key, None, &["ML-KEM-768".to_owned()])
        .expect("a first-version opening");
    assert!(first.handshake_id.is_none() && first.kem_public_key.is_none());
    assert_eq!(
        &STANDARD.decode(&first.nonce).expect("base64")[16..48],
        &[0; 32],
        "zeros for a first-version client's random"
    );
}

#[test]
fn sessions_are_dropped_idle_and_past_their_number() {
    let sessions = Sessions::default();
    let id = sessions.register(vec![1; 32], Duration::from_secs(60));
    assert_eq!(id.len(), 32);
    assert_eq!(sessions.touch(&id), Some(vec![1; 32]));
    assert_eq!(sessions.touch("0".repeat(32).as_str()), None);
    assert_eq!(sessions.prune(Duration::ZERO), 1);
    assert_eq!(sessions.touch(&id), None);
    let sealed = seal(&[9; 16], b"{}").expect("sealed");
    assert_eq!(open(&[9; 16], &sealed).expect("opened"), b"{}");
}

/// Write what this server makes of an exchange, for `server/tests/test_e2ee_rust_peer.py`:
/// `cargo test -p sealskin -- --ignored writes_the_rust_vector`.
#[test]
#[ignore = "writes the fixture the Python tests read"]
fn writes_the_rust_vector() {
    let key = server_key();
    let handshakes = Handshakes::default();
    let opening = handshakes
        .begin(&key, Some(&[5; 32]), &[])
        .expect("an opening");
    let (wrapped, _, _, _) = client(&key, &opening);
    let secret = key.unwrap(&wrapped).expect("the secret");
    let (session_key, confirmation) = handshakes
        .complete(
            &key,
            opening.handshake_id.as_deref().expect("an id"),
            &wrapped,
            None,
        )
        .expect("completed");
    let body = br#"{"sealed":"by Rust","sessions":[]}"#;
    let vector = json!({
        "nonce": opening.nonce,
        "signature": opening.signature,
        "secret": STANDARD.encode(secret),
        "encrypted_session_key": STANDARD.encode(&wrapped),
        "key": STANDARD.encode(session_key),
        "confirm": STANDARD.encode(confirmation),
        "body": String::from_utf8_lossy(body),
        "envelope": seal(&session_key, body).expect("sealed"),
    });
    std::fs::write(
        format!("{FIXTURES}/rust.json"),
        format!("{}\n", serde_json::to_string_pretty(&vector).expect("JSON")),
    )
    .expect("written");
}

#[test]
fn what_this_server_sealed_for_python_still_opens_here() {
    let rust = read_json(&format!("{FIXTURES}/rust.json"));
    let key = server_key();
    let wrapped = bytes(&rust["encrypted_session_key"]);
    let secret = key.unwrap(&wrapped).expect("the secret");
    let (session_key, confirmation) = derive(
        &secret,
        &transcript(&bytes(&rust["nonce"]), key.public_der(), &[], &[], &wrapped),
    );
    assert_eq!(STANDARD.encode(session_key), rust["key"]);
    assert_eq!(STANDARD.encode(confirmation), rust["confirm"]);
    assert_eq!(
        open(&session_key, &envelope(&rust["envelope"])).expect("opened"),
        rust["body"].as_str().expect("text").as_bytes()
    );
}

#[test]
fn every_nonce_the_server_signs_is_marked_a_version_1_clients_too() {
    let key = server_key();
    let handshakes = Handshakes::default();
    let opening = handshakes.begin(&key, None, &[]).expect("an opening");
    assert!(opening.handshake_id.is_none() && opening.kem_public_key.is_none());
    let signed = STANDARD.decode(&opening.nonce).expect("base64");
    UnparsedPublicKey::new(&RSA_PSS_2048_8192_SHA256, key.public_der())
        .verify(
            &signed,
            &STANDARD.decode(&opening.signature).expect("base64"),
        )
        .expect("signed");
    assert_eq!(signed.len(), 130);
    assert!(signed.starts_with(MARK));
    assert_eq!(&signed[16..48], &[0; 32]);
    assert_eq!(&signed[96..98], &[0, 0]);
    assert_eq!(&signed[98..], &[0; 32]);
    assert!(
        handshakes
            .pending
            .lock()
            .expect("the handshakes")
            .is_empty()
    );
}

#[test]
fn mechanisms_the_server_does_not_know_are_passed_over() {
    let opening = Handshakes::default()
        .begin(&server_key(), Some(&[8; 32]), &["X-KEM-9000".to_owned()])
        .expect("an opening");
    let signed = STANDARD.decode(&opening.nonce).expect("base64");
    assert_eq!(&signed[96..98], &[0, 0]);
    assert!(opening.kem_public_key.is_none());
}

#[test]
fn an_unknown_or_late_handshake_is_refused() {
    let key = server_key();
    let handshakes = Handshakes::default();
    let opening = handshakes
        .begin(&key, Some(&[9; 32]), &["ML-KEM-768".to_owned()])
        .expect("an opening");
    let (wrapped, kem_ciphertext, _, _) = client(&key, &opening);
    let unknown = STANDARD.encode(random::<16>());
    assert_eq!(
        handshakes.complete(&key, &unknown, &wrapped, kem_ciphertext.as_deref()),
        Err(Refused("unknown, used, or expired handshake"))
    );
    let opening = handshakes
        .begin(&key, Some(&[9; 32]), &["ML-KEM-768".to_owned()])
        .expect("an opening");
    let (wrapped, kem_ciphertext, _, _) = client(&key, &opening);
    let id = opening.handshake_id.expect("an id");
    if let Some(pending) = handshakes
        .pending
        .lock()
        .expect("the handshakes")
        .get_mut(&id)
    {
        pending.created = Instant::now()
            .checked_sub(Duration::from_secs(PENDING_SECONDS + 1))
            .expect("an instant");
    }
    assert_eq!(
        handshakes.complete(&key, &id, &wrapped, kem_ciphertext.as_deref()),
        Err(Refused("unknown, used, or expired handshake"))
    );
}

#[test]
fn an_exchange_without_the_ml_kem_ciphertext_its_handshake_took_is_refused_and_the_handshake_spent()
{
    let key = server_key();
    let handshakes = Handshakes::default();
    let opening = handshakes
        .begin(&key, Some(&[2; 32]), &["ML-KEM-768".to_owned()])
        .expect("an opening");
    let (wrapped, kem_ciphertext, _, _) = client(&key, &opening);
    let id = opening.handshake_id.expect("an id");
    assert!(handshakes.complete(&key, &id, &wrapped, None).is_err());
    assert_eq!(
        handshakes.complete(&key, &id, &wrapped, kem_ciphertext.as_deref()),
        Err(Refused("unknown, used, or expired handshake")),
        "the refusal spent the handshake"
    );
}

#[test]
fn an_ml_kem_ciphertext_for_a_handshake_without_ml_kem_or_of_another_size_is_refused() {
    let key = server_key();
    let handshakes = Handshakes::default();
    let opening = handshakes
        .begin(&key, Some(&[3; 32]), &[])
        .expect("an opening");
    let (wrapped, _, _, _) = client(&key, &opening);
    let id = opening.handshake_id.expect("an id");
    assert!(
        handshakes
            .complete(&key, &id, &wrapped, Some(&[0; ML_KEM_768_CIPHERTEXT_BYTES]))
            .is_err()
    );
    let opening = handshakes
        .begin(&key, Some(&[3; 32]), &["ML-KEM-768".to_owned()])
        .expect("an opening");
    let (wrapped, _, _, _) = client(&key, &opening);
    let id = opening.handshake_id.expect("an id");
    assert_eq!(
        handshakes.complete(&key, &id, &wrapped, Some(&[0; 1087])),
        Err(Refused("the ML-KEM ciphertext is not 1088 bytes"))
    );
}

#[test]
fn a_tampered_ml_kem_ciphertext_gives_a_confirmation_the_client_refuses() {
    let key = server_key();
    let handshakes = Handshakes::default();
    let opening = handshakes
        .begin(&key, Some(&[4; 32]), &["ML-KEM-768".to_owned()])
        .expect("an opening");
    let (wrapped, kem_ciphertext, session_key, confirmation) = client(&key, &opening);
    let mut tampered = kem_ciphertext.expect("a ciphertext");
    tampered[0] ^= 1;
    let id = opening.handshake_id.expect("an id");
    // ML-KEM rejects implicitly: another secret, so another key and another confirmation.
    let (key_agreed, confirmed) = handshakes
        .complete(&key, &id, &wrapped, Some(&tampered))
        .expect("completed");
    assert_ne!(key_agreed, session_key);
    assert_ne!(confirmed, confirmation);
}

#[test]
fn waiting_handshakes_are_capped_and_the_oldest_go() {
    let key = server_key();
    let handshakes = Handshakes::with_limit(3);
    let ids: Vec<String> = (0..5)
        .map(|_| {
            handshakes
                .begin(&key, Some(&[6; 32]), &[])
                .expect("an opening")
                .handshake_id
                .expect("an id")
        })
        .collect();
    let refused = |id: &str| handshakes.complete(&key, id, b"AAAA", None);
    assert_eq!(
        refused(&ids[1]),
        Err(Refused("unknown, used, or expired handshake")),
        "the oldest went"
    );
    assert_eq!(
        refused(&ids[4]),
        Err(Refused("the wrapped secret does not open")),
        "the newest waits"
    );
}

#[test]
fn crypto_sessions_are_capped_and_those_used_least_recently_go() {
    let sessions = Sessions::with_limit(8);
    let ids: Vec<String> = (0..20)
        .map(|_| sessions.register(vec![1; 32], Duration::from_secs(60)))
        .collect();
    let held: Vec<&String> = ids
        .iter()
        .filter(|id| sessions.touch(id).is_some())
        .collect();
    assert_eq!(held, ids[12..].iter().collect::<Vec<_>>());
}
