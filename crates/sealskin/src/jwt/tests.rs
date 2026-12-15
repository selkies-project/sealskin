// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The tokens of `tests/fixtures/e2ee/tokens.json`, signed or broken by PyJWT
//! (`tests/fixtures/write_e2ee.py`), taken or refused as the Python server takes or refuses them.

use super::*;

#[test]
fn a_token_is_taken_or_refused_as_pyjwt_takes_or_refuses_it() {
    let fixture: Value = serde_json::from_str(
        &std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/e2ee/tokens.json"
        ))
        .expect("the fixture"),
    )
    .expect("JSON");
    let key = crate::keys::public_key_der(fixture["public_key"].as_str().expect("a key"))
        .expect("a public key");
    let pkcs1 = crate::keys::public_key_der(fixture["public_key_pkcs1"].as_str().expect("a key"))
        .expect("a PKCS#1 key");
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("after the epoch")
        .as_secs_f64();
    let tokens = fixture["tokens"].as_object().expect("the tokens");
    assert!(tokens.len() >= 15);
    for (name, case) in tokens {
        let token = case[0].as_str().expect("a token");
        let found = match (unverified_claims(token), verify(token, &key, now)) {
            (Err(_), _) => "format",
            (Ok(_), Err(Refusal::Claims)) => "claims",
            (Ok(_), Err(Refusal::Format)) => "format after all",
            (Ok(_), Ok(claims)) => {
                assert_eq!(claims["sub"], "alice", "{name}");
                assert!(
                    verify(token, &pkcs1, now).is_ok(),
                    "{name}, checked with the key as PKCS#1"
                );
                "ok"
            }
        };
        assert_eq!(found, case[1], "{name}");
    }
}
