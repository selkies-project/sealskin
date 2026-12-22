// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The verifier held to what the Python server decides, case by case, from the fixtures
//! `tests/fixtures/write_saml.py` writes with signxml and lxml.

use std::path::PathBuf;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde_json::Value;

use super::*;

fn fixture(name: &str) -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/saml")
        .join(name);
    serde_json::from_slice(&std::fs::read(path).expect("the fixture is readable"))
        .expect("the fixture is JSON")
}

/// Canonicalize the element at `path` (child-element indexes from the root) as signxml
/// canonicalizes a referenced element.
fn canonicalized(
    tree: &Document<'_>,
    path: &[u64],
    method: &str,
    prefixes: &[&str],
) -> Result<String, Refusal> {
    let mut element = tree.root_element();
    for index in path {
        element = element
            .children()
            .filter(Node::is_element)
            .nth(usize::try_from(*index).expect("an index"))
            .expect("the path leads to an element");
    }
    let exclusive = method.starts_with("exc");
    let comments = method.ends_with("#c");
    if element != tree.root_element() {
        check_tail(element)?;
    }
    String::from_utf8(canonical(element, exclusive, comments, prefixes, None))
        .map_err(|error| Refusal(error.to_string()))
}

#[test]
fn canonical_forms_match_lxml_through_signxml() {
    let corpus = fixture("c14n.json");
    let mut checked = 0;
    let mut differing = Vec::new();
    for entry in corpus.as_array().expect("a list") {
        let document = entry["document"].as_str().expect("text");
        let text = text_of(document.as_bytes()).expect("UTF-8");
        let tree = match parse(&text) {
            Ok(tree) => tree,
            Err(refusal) => {
                differing.push(format!("{document:?}: does not parse here: {refusal}"));
                continue;
            }
        };
        for element in entry["elements"].as_array().expect("a list") {
            let path: Vec<u64> = element["path"]
                .as_array()
                .expect("a path")
                .iter()
                .filter_map(Value::as_u64)
                .collect();
            for result in element["results"].as_array().expect("a list") {
                let method = result["method"].as_str().expect("a method");
                let prefixes: Vec<&str> = result["prefixes"]
                    .as_array()
                    .map(|list| list.iter().filter_map(Value::as_str).collect())
                    .unwrap_or_default();
                let ours = canonicalized(&tree, &path, method, &prefixes);
                checked += 1;
                let same = match (&ours, result["out"].as_str()) {
                    (Ok(ours), Some(expected)) => ours == expected,
                    (Err(_), None) => true,
                    _ => false,
                };
                if !same {
                    differing.push(format!(
                        "{document:?} at {path:?} by {method} {prefixes:?}:\n  lxml: {}\n  here: {ours:?}",
                        result.get("out").or_else(|| result.get("error")).unwrap_or(&Value::Null)
                    ));
                }
            }
        }
    }
    assert!(checked > 2000, "only {checked} cases");
    assert!(
        differing.is_empty(),
        "{} of {checked} differ:\n{}",
        differing.len(),
        differing
            .iter()
            .take(400)
            .cloned()
            .collect::<Vec<_>>()
            .join("\n")
    );
}

#[test]
fn base64_reads_as_python_and_its_schema_check_as_libxml2() {
    let corpus = fixture("base64.json");
    let mut differing = Vec::new();
    for case in corpus.as_array().expect("a list") {
        let text = case["text"].as_str().expect("text");
        let ours = b64decode(text).map(|bytes| {
            bytes
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect::<String>()
        });
        let same = match (&ours, case["bytes"].as_str()) {
            (Ok(ours), Some(expected)) => ours == expected,
            (Err(_), None) => true,
            _ => false,
        };
        if !same {
            differing.push(format!(
                "decode {text:?}: python {:?}, here {ours:?}",
                case.get("bytes")
            ));
        }
        if let Some(valid) = case["schema_valid"].as_bool()
            && schema::base64_valid(text) != valid
        {
            differing.push(format!("schema {text:?}: libxml2 {valid}"));
        }
    }
    assert!(differing.is_empty(), "{}", differing.join("\n"));
}

/// A case of the signed corpora: its record, the certificates it names, and the time Python
/// checked it at.
pub(crate) struct Case {
    pub(crate) record: Value,
    pub(crate) certs: Vec<Vec<u8>>,
    pub(crate) now: f64,
}

/// The cases of `verify.json` and of `verify-mldsa.json`, each with its own certificates.
pub(crate) fn signed_corpus() -> Vec<Case> {
    let mut cases = Vec::new();
    for file in ["verify.json", "verify-mldsa.json"] {
        let corpus = fixture(file);
        let now = corpus["now"]
            .as_str()
            .and_then(|text| text.parse::<jiff::Timestamp>().ok())
            .expect("a time");
        #[expect(clippy::cast_precision_loss, reason = "seconds")]
        let now = now.as_millisecond() as f64 / 1000.0;
        let certs = corpus["certs"].as_object().expect("certificates");
        for record in corpus["cases"].as_array().expect("cases") {
            let named = record["certs"]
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
            cases.push(Case {
                record: record.clone(),
                certs: named,
                now,
            });
        }
    }
    cases
}

#[test]
fn signatures_are_accepted_and_refused_as_signxml_decides() {
    let mut differing = Vec::new();
    let mut counted = (0, 0);
    for Case {
        record: case,
        certs,
        now,
    } in signed_corpus()
    {
        let name = case["name"].as_str().expect("a name");
        let document = case["document"].as_str().expect("a document");
        let location = if case["location"] == "root" {
            Location::Root
        } else {
            Location::Assertion
        };
        let ours = text_of(document.as_bytes())
            .and_then(|text| verify(&parse(&text)?, location, &certs, now));
        let python = case["python"].as_str().expect("an outcome");
        let gap = GAPS.contains(&name);
        let same = match (&ours, python) {
            (Ok(signed), "ok") => case["signed"].as_str() == Some(signed.as_str()),
            (Err(_), "ok") => gap,
            (Err(_), _) => true,
            (Ok(_), _) => false,
        };
        if python == "ok" {
            counted.0 += 1;
        } else {
            counted.1 += 1;
        }
        if !same {
            differing.push(format!(
                "{name}: python {python} {}, here {:?}",
                case["reason"].as_str().unwrap_or_default(),
                ours.as_ref()
                    .map(|signed| signed.chars().take(80).collect::<String>())
            ));
        }
        if gap && ours.is_ok() {
            differing.push(format!("{name}: listed as a gap, but verifies here"));
        }
    }
    assert!(counted.0 > 110 && counted.1 > 80, "{counted:?}");
    assert!(differing.is_empty(), "{}", differing.join("\n"));
}

/// What signxml accepts and this verifier refuses: algorithms and keys aws-lc has no
/// implementation of.
pub(crate) const GAPS: [&str; 9] = [
    "method pss-sha3-224 rsa2048",
    "method ecdsa-sha3-224 p256",
    "method ecdsa-sha3-224 p384",
    "method ecdsa-sha3-224 p521",
    "method dsa-sha256 dsa",
    "digest sha3-224",
    "key p192 ecdsa-sha256",
    "key rsa1024 rsa-sha384",
    "key rsa1024 pss-sha256",
];

#[test]
fn a_template_signed_here_verifies_and_yields_its_signed_element() {
    use aws_lc_rs::rand::SystemRandom;
    use aws_lc_rs::signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair};
    let pair = rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).expect("a key");
    let cert = rcgen::CertificateParams::new(vec!["idp.test".to_owned()])
        .expect("parameters")
        .self_signed(&pair)
        .expect("a certificate");
    let key = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &pair.serialize_der())
        .expect("a key");
    let template = format!(
        "<r xmlns=\"urn:r\" ID=\"x1\"><n>alice</n><ds:Signature xmlns:ds=\"{DS}\"><ds:SignedInfo>\
         <ds:CanonicalizationMethod Algorithm=\"http://www.w3.org/2001/10/xml-exc-c14n#\"/>\
         <ds:SignatureMethod Algorithm=\"http://www.w3.org/2001/04/xmldsig-more#ecdsa-sha256\"/>\
         <ds:Reference URI=\"#x1\"><ds:Transforms><ds:Transform Algorithm=\"{ENVELOPED}\"/></ds:Transforms>\
         <ds:DigestMethod Algorithm=\"http://www.w3.org/2001/04/xmlenc#sha256\"/><ds:DigestValue>DIGEST</ds:DigestValue>\
         </ds:Reference></ds:SignedInfo><ds:SignatureValue>SIGNATURE</ds:SignatureValue></ds:Signature></r>"
    );
    let signed = sign_template(&template, Location::Root, |data| {
        key.sign(&SystemRandom::new(), data)
            .expect("signed")
            .as_ref()
            .to_vec()
    });
    let certs = [cert.der().to_vec()];
    let tree = parse(&signed).expect("XML");
    assert_eq!(
        verify(&tree, Location::Root, &certs, crate::running::now()),
        Ok("<r xmlns=\"urn:r\" ID=\"x1\"><n>alice</n></r>".to_owned())
    );
    let changed = signed.replace("alice", "mallory");
    let tree = parse(&changed).expect("XML");
    assert!(verify(&tree, Location::Root, &certs, crate::running::now()).is_err());
}

#[test]
fn an_ml_dsa_signature_verifies_under_the_context_it_carries_and_no_other() {
    use aws_lc_rs::signature::{
        ML_DSA_44_SIGNING, ML_DSA_65_SIGNING, ML_DSA_87_SIGNING, PqdsaKeyPair,
    };
    let levels = [
        ("44", &rcgen::PKCS_ML_DSA_44, &ML_DSA_44_SIGNING),
        ("65", &rcgen::PKCS_ML_DSA_65, &ML_DSA_65_SIGNING),
        ("87", &rcgen::PKCS_ML_DSA_87, &ML_DSA_87_SIGNING),
    ];
    for (level, certified, signing) in levels {
        let pair = rcgen::KeyPair::generate_for(certified).expect("a key");
        let cert = rcgen::CertificateParams::new(vec!["idp.test".to_owned()])
            .expect("parameters")
            .self_signed(&pair)
            .expect("a certificate");
        let key = PqdsaKeyPair::from_pkcs8(signing, &pair.serialize_der()).expect("a key");
        let certs = [cert.der().to_vec()];
        let template = |context: &str| {
            format!(
                "<r xmlns=\"urn:r\" ID=\"x1\"><n>alice</n><ds:Signature xmlns:ds=\"{DS}\"><ds:SignedInfo>\
                 <ds:CanonicalizationMethod Algorithm=\"http://www.w3.org/2001/10/xml-exc-c14n#\"/>\
                 <ds:SignatureMethod Algorithm=\"{MORE26}ml-dsa-{level}\">{context}</ds:SignatureMethod>\
                 <ds:Reference URI=\"#x1\"><ds:Transforms><ds:Transform Algorithm=\"{ENVELOPED}\"/></ds:Transforms>\
                 <ds:DigestMethod Algorithm=\"http://www.w3.org/2001/04/xmlenc#sha256\"/><ds:DigestValue>DIGEST</ds:DigestValue>\
                 </ds:Reference></ds:SignedInfo><ds:SignatureValue>SIGNATURE</ds:SignatureValue></ds:Signature></r>"
            )
        };
        let signed_under = |context: &[u8], carried: &str| {
            sign_template(&template(carried), Location::Root, |data| {
                let mut signature = vec![0; signing.signature_len()];
                let length = key
                    .sign_with_context(data, context, &mut signature)
                    .expect("signed");
                signature.truncate(length);
                signature
            })
        };
        let verified = |document: &str| {
            verify(
                &parse(document).expect("XML"),
                Location::Root,
                &certs,
                crate::running::now(),
            )
        };
        let carried =
            format!("<m:SignatureContext xmlns:m=\"{MORE26}\">c2VhbHNraW4=</m:SignatureContext>");
        let signed = signed_under(b"sealskin", &carried);
        assert_eq!(
            verified(&signed),
            Ok("<r xmlns=\"urn:r\" ID=\"x1\"><n>alice</n></r>".to_owned()),
            "ML-DSA-{level} under its context"
        );
        assert!(verified(&signed.replace("c2VhbHNraW4=", "b3RoZXI=")).is_err());
        assert!(verified(&signed.replace(&carried, "")).is_err());
        assert!(verified(&signed_under(b"sealskin", "")).is_err());
        assert!(verified(&signed_under(b"", &carried)).is_err());
        assert!(verified(&signed_under(b"", "")).is_ok());
    }
}

#[test]
fn a_prefix_bound_to_no_namespace_is_refused_as_libxml2_refuses_it() {
    // Its canonical form would leave the declaration out and the prefix undeclared.
    assert!(parse("<r xmlns:saml=\"\"><saml:Issuer>i</saml:Issuer></r>").is_err());
    assert!(parse("<r xmlns=\"\"/>").is_ok());
}

#[test]
fn a_hostile_document_is_refused_before_it_costs() {
    let reference = "<ds:Reference URI=\"#r\"><ds:DigestMethod Algorithm=\"http://www.w3.org/2001/04/xmlenc#sha256\"/>\
                     <ds:DigestValue>AAAA</ds:DigestValue></ds:Reference>";
    let signature = |references: usize| {
        format!(
            "<ds:Signature xmlns:ds=\"{DS}\"><ds:SignedInfo>\
             <ds:CanonicalizationMethod Algorithm=\"http://www.w3.org/TR/2001/REC-xml-c14n-20010315\"/>\
             <ds:SignatureMethod Algorithm=\"http://www.w3.org/2001/04/xmldsig-more#rsa-sha256\"/>{}</ds:SignedInfo>\
             <ds:SignatureValue>AAAA</ds:SignatureValue></ds:Signature>",
            reference.repeat(references)
        )
    };
    // The canonicalizer's work grows with one element's namespace declarations times the tags.
    let namespaces: String = (0..30_000)
        .map(|index| format!(" xmlns:p{index}=\"urn:p{index}\""))
        .collect();
    let document = format!("<r ID=\"r\"{namespaces}>{}</r>", signature(1));
    assert!(
        parse(&document).is_err_and(|refusal| refusal.0.contains("namespace declarations")),
        "30,000 namespaces"
    );
    // A count of references signxml refuses is refused before any is canonicalized.
    let document = format!("<r ID=\"r\">{}</r>", signature(5_000));
    let tree = parse(&document).expect("XML");
    assert_eq!(
        verify(&tree, Location::Root, &[], 0.0),
        Err(Refusal(
            "Expected to find 1 references, but found 5000".into()
        ))
    );
    // Nesting is refused past libxml2's limit, and the parser does not recurse into it.
    let deep = "<a>".repeat(300_000) + &"</a>".repeat(300_000);
    let refused = std::thread::Builder::new()
        .stack_size(2 << 20)
        .spawn(move || parse(&deep).err())
        .expect("a thread")
        .join()
        .expect("the parse ran in a 2 MiB stack");
    assert_eq!(
        refused,
        Some(Refusal("Excessive depth in document: 256".into()))
    );
}
