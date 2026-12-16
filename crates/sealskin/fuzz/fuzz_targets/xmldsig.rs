// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! What a browser posts to the SAML consumer or the logout route, after its base64: a document
//! read as the server reads it (`xmldsig::text_of`, `xmldsig::parse`).
//!
//! The first byte picks the location of the signature, the rest is the document. Each element
//! of a parsed document, up to the first 16, is canonicalized under all four methods, with the
//! first `ds:Signature` under the element left out as an enveloped transform leaves it, and the
//! output parses again; the signature is verified against the parity fixture's certificate
//! (`xmldsig::verify`), and the reference it names is followed through its transforms without
//! the signature check a fuzzer cannot pass (`xmldsig::digest_input`). Nothing may panic.
#![no_main]

use base64::Engine as _;
use libfuzzer_sys::fuzz_target;

// The module compiled on its own: what the server alone calls of it is unused here.
#[allow(dead_code)]
#[path = "../../src/xml.rs"]
mod xml;

#[path = "../../src/sso"]
mod sso {
    pub mod xmldsig;
}

use sso::xmldsig;

/// The identity provider certificate of the parity fixtures.
const CERTIFICATE: &str = "MIICszCCAZugAwIBAgIBATANBgkqhkiG9w0BAQsFADAdMRswGQYDVQQDDBJwYXJpdHktZml4dHVyZS1pZHAwHhcNMjYwMTAxMDAwMDAwWhcNNDYwMTAxMDAwMDAwWjAdMRswGQYDVQQDDBJwYXJpdHktZml4dHVyZS1pZHAwggEiMA0GCSqGSIb3DQEBAQUAA4IBDwAwggEKAoIBAQC4fKSEM56oxfzLJ//wf8sjORCPQ/nA5ua36xvJq0Fkerq1AH01/ZWGbWZVNqyseLDHpBpCfguIJ96VS0Y485aQJw1ZTNiSakb7o4CRJNExQrPN/COU3VTxCXVt8iWisBn7fyFaonyLkeaEGDRZIstFeq2pCi6Vfgqt0bpdESCnW5Fs1Q6tXgBddi1SXNpWPkne7HH0twvyBIpS0vUcI0xqavWjcV5MlAZ3RwVV+Rqv7u/bAeVSuOrsXzAyBFnbKEqcpdgsr4GWGrSx3BTE1SsieDsBYHpBB5rQHRwhdKLA/BJBAIse7rgYS5YitTcI75bU9093hmy5PAFtzjKNdzi9AgMBAAEwDQYJKoZIhvcNAQELBQADggEBABPjNqC/4HpJE9ddH5eDvAyvBnZUC96GWmyllKDQzZHW17l+vLcp1Qa+TyAdFuadYDTFy2xtFuen3KKuopPDyq85KYkFt4kU7IkQfx2ftsd+lCqBDPYcerI9ephgJOkxQkqlIMgXmGGK8vXLtHNohmWYvT+0cdCnsUeyFGrBGZO9fB2OrP/lmqNAFSSTSfzqPyZEPz3vJQ3ZYJKUHBMbDpkIPDM1t4WwcWO0fPevjz+4WC4tIwZR15ZXQ5mIte1YXAI3gk64IaxiSeyTY06FSDsR3MqIY3WWtXMF4TMeeDkq1/E4ufhSxXlmYslIroyw23Q+poE777maDmE7PaXH+nY=";

fuzz_target!(|data: &[u8]| {
    let Some((first, document)) = data.split_first() else {
        return;
    };
    let location = if first & 1 == 0 {
        xmldsig::Location::Root
    } else {
        xmldsig::Location::Assertion
    };
    let Ok(text) = xmldsig::text_of(document) else {
        return;
    };
    let Ok(tree) = xmldsig::parse(&text) else {
        return;
    };
    for element in tree
        .descendants()
        .filter(roxmltree::Node::is_element)
        .take(16)
    {
        let excluded = element
            .descendants()
            .skip(1)
            .find(|node| node.tag_name().name() == "Signature")
            .map(|node| node.id());
        for (exclusive, comments) in [(false, false), (false, true), (true, false), (true, true)] {
            let method = xmldsig::Method {
                exclusive,
                comments,
                prefixes: &["a", "", "#default"],
            };
            let mut out = Vec::new();
            xmldsig::c14n_into(element, method, excluded, &mut out);
            let canonical = std::str::from_utf8(&out).expect("canonical XML is UTF-8");
            assert!(
                xmldsig::parse(canonical).is_ok(),
                "the canonical form parses again: {canonical:?}"
            );
        }
    }
    let certificate = base64::engine::general_purpose::STANDARD
        .decode(CERTIFICATE)
        .expect("the certificate is base64");
    let _ = xmldsig::verify(&tree, location, &[certificate], 1_800_000_000.0);
    let _ = xmldsig::digest_input(&tree, location);
});
