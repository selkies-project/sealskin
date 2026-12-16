// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The XML signature check of a SAML sign-in, on Responses shaped as Keycloak, Okta, and Azure
//! AD send them (`tests/fixtures/saml/verify.json`): the document read and its signature
//! verified (`xmldsig`), and the whole consumer read that takes the assertion from it
//! (`saml::signed_assertion`). `tests/fixtures/time_saml.py` times the Python server's
//! `_verify_xml` and `_signed_assertion` on the same documents.

use base64::Engine as _;
use criterion::{Criterion, criterion_group, criterion_main};
use sealskin::sso::saml;
use sealskin::sso::xmldsig::{self, Location};
use serde_json::Value;

const CASES: [&str; 3] = [
    "keycloak response signed",
    "okta response and assertion signed",
    "azure assertion signed",
];

fn bench(criterion: &mut Criterion) {
    let corpus: Value = serde_json::from_slice(
        &std::fs::read(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/saml/verify.json"
        ))
        .expect("the fixture"),
    )
    .expect("JSON");
    let now = corpus["now"]
        .as_str()
        .and_then(|text| text.parse::<jiff::Timestamp>().ok())
        .expect("a time");
    #[expect(clippy::cast_precision_loss, reason = "seconds")]
    let now = now.as_millisecond() as f64 / 1000.0;
    for name in CASES {
        let case = corpus["cases"]
            .as_array()
            .and_then(|cases| cases.iter().find(|case| case["name"] == name))
            .expect("the case");
        let document = case["document"].as_str().expect("a document").as_bytes();
        let location = if case["location"] == "root" {
            Location::Root
        } else {
            Location::Assertion
        };
        let cert = base64::engine::general_purpose::STANDARD
            .decode(corpus["certs"]["rsa2048"].as_str().expect("a certificate"))
            .expect("DER");
        let certs = [cert];
        criterion.bench_function(&format!("verify {name}"), |bencher| {
            bencher.iter(|| {
                let text = xmldsig::text_of(std::hint::black_box(document)).expect("UTF-8");
                let tree = xmldsig::parse(&text).expect("XML");
                xmldsig::verify(&tree, location, &certs, now).expect("verified")
            });
        });
        criterion.bench_function(&format!("signed assertion {name}"), |bencher| {
            bencher.iter(|| {
                saml::signed_assertion(
                    std::hint::black_box(document),
                    &certs,
                    now,
                    |_, assertion| Ok(assertion.attribute("ID").map(str::len)),
                )
                .expect("read")
            });
        });
    }
}

criterion_group!(benches, bench);
criterion_main!(benches);
