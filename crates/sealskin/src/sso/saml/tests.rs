// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The assertion a Response yields, held to what the Python server's `_signed_assertion` reads
//! from the same documents (`tests/fixtures/saml/verify.json`), the wrapping corpus included.

use std::path::PathBuf;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde_json::Value;

use super::*;

#[test]
fn responses_yield_the_assertion_python_reads_or_are_refused_as_there() {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/saml/verify.json");
    let corpus: Value =
        serde_json::from_slice(&std::fs::read(path).expect("readable")).expect("JSON");
    let now = corpus["now"]
        .as_str()
        .and_then(|text| text.parse::<jiff::Timestamp>().ok())
        .expect("a time");
    #[expect(clippy::cast_precision_loss, reason = "seconds")]
    let now = now.as_millisecond() as f64 / 1000.0;
    let certs = corpus["certs"].as_object().expect("certificates");
    let mut differing = Vec::new();
    let mut read = 0;
    for case in corpus["cases"].as_array().expect("cases") {
        let Some(expected) = case.get("assertion") else {
            continue;
        };
        let name = case["name"].as_str().expect("a name");
        if super::super::xmldsig::tests_gaps().contains(&name) {
            continue;
        }
        let keys: Vec<Vec<u8>> = case["certs"]
            .as_array()
            .expect("names")
            .iter()
            .map(|cert| {
                STANDARD
                    .decode(
                        certs[cert.as_str().expect("a name")]
                            .as_str()
                            .expect("base64"),
                    )
                    .expect("DER")
            })
            .collect();
        let document = case["document"].as_str().expect("a document");
        let ours = signed_assertion(document.as_bytes(), &keys, now, |response, assertion| {
            let status = child(response, SAMLP, "Status")
                .and_then(|found| child(found, SAMLP, "StatusCode"))
                .and_then(|found| found.attribute("Value"));
            Ok(serde_json::json!({
                "status": status,
                "destination": response.attribute("Destination"),
                "issuer": child_text(assertion, SAML, "Issuer"),
                "name_id": child(assertion, SAML, "Subject").and_then(|found| child_text(found, SAML, "NameID")),
                "id": assertion.attribute("ID"),
            }))
        });
        read += 1;
        let same = match (&ours, expected.get("refused")) {
            (Ok(found), None) => expected.get("error").is_none() && found == expected,
            (Err(Failure::Refused(code, _)), Some(python)) => python == code,
            (Err(_), None) => expected.get("error").is_some(),
            _ => false,
        };
        if !same {
            differing.push(format!("{name}: python {expected}, here {ours:?}"));
        }
    }
    assert!(read > 150, "only {read} responses");
    assert!(differing.is_empty(), "{}", differing.join("\n"));
}
