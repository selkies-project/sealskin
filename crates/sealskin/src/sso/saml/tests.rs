// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The assertion a Response yields, held to what the Python server's `_signed_assertion` reads
//! from the same documents (`tests/fixtures/saml/verify.json` and `verify-mldsa.json`), the
//! wrapping corpus included.

use super::super::xmldsig::tests::{Case, GAPS, signed_corpus};
use super::*;

#[test]
fn responses_yield_the_assertion_python_reads_or_are_refused_as_there() {
    let mut differing = Vec::new();
    let mut read = 0;
    for Case {
        record: case,
        certs: keys,
        now,
    } in signed_corpus()
    {
        let Some(expected) = case.get("assertion") else {
            continue;
        };
        let name = case["name"].as_str().expect("a name");
        if GAPS.contains(&name) {
            continue;
        }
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
            (Err(failure @ (Failure::Refused(..) | Failure::Unverified(_))), Some(python)) => {
                python == failure.code()
            }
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
