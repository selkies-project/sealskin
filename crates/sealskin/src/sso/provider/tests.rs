// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use aws_lc_rs::rand::SystemRandom;
use aws_lc_rs::signature::{self, KeyPair as _};

use super::*;

const METADATA: &str =
    include_str!("../../../../../tests/parity/fixtures/origin/saml/metadata.xml");
const REDIRECT_QUERY: &str =
    include_str!("../../../../../tests/parity/fixtures/saml/logout-redirect.txt");
const REDIRECT_QUERY_ML_DSA: &str =
    include_str!("../../../../../tests/parity/fixtures/saml/logout-redirect-mldsa.txt");

#[test]
fn a_sign_in_asks_for_consent_and_credentials_where_the_settings_say() {
    let mut settings = Settings::read(|_| None);
    assert_eq!(oidc_prompt(&settings), None);
    settings.oidc_consent = true;
    assert_eq!(oidc_prompt(&settings), Some("consent"));
    settings.sso_force_login = true;
    assert_eq!(oidc_prompt(&settings), Some("login consent"));
    settings.oidc_consent = false;
    assert_eq!(oidc_prompt(&settings), Some("login"));
}

#[test]
fn a_providers_metadata_names_its_entity_its_sign_on_and_logout_and_its_certificates() {
    let found = parse_metadata(METADATA.as_bytes()).expect("read");
    assert_eq!(
        found.entity_id.as_deref(),
        Some("https://idp.parity.invalid/saml")
    );
    assert!(found.sso_url.ends_with("/saml/sso"));
    assert!(found.slo.iter().any(|(binding, _)| binding == REDIRECT));
    assert_eq!(found.certs.len(), 2);
    let feed = "<rss><channel><title>x</title></channel></rss>";
    assert_eq!(
        parse_metadata(feed.as_bytes())
            .map(|_| ())
            .map_err(|failure| failure.test_words()),
        Err("The provider's configuration is not usable; the server's log says why.")
    );
    assert!(matches!(parse_metadata(b"<a>"), Err(Failure::Xml(_))));
    // The declaration's target ends at any white space, as lxml reads it.
    for space in ["\n", "\r\n", "\t"] {
        let spaced = METADATA.replacen("<?xml ", &format!("<?xml{space}"), 1);
        assert_ne!(spaced, METADATA);
        assert!(parse_metadata(spaced.as_bytes()).is_ok(), "{space:?}");
    }
    let without_redirect = METADATA.replace(REDIRECT, "urn:other");
    assert!(matches!(
        parse_metadata(without_redirect.as_bytes()),
        Err(Failure::Refused("failed", _))
    ));
}

#[test]
fn a_logout_by_redirect_is_checked_over_the_query_as_the_provider_encoded_it() {
    let certs = parse_metadata(METADATA.as_bytes()).expect("read").certs;
    let query = REDIRECT_QUERY.trim();
    assert!(redirect_signature_valid(query, &certs));
    assert!(!redirect_signature_valid(
        &format!("{query}&RelayState=other"),
        &certs
    ));
    assert!(!redirect_signature_valid(
        "SAMLRequest=nothing&RelayState=r",
        &certs
    ));
    let unsigned: String = query
        .split('&')
        .filter(|pair| !pair.starts_with("Signature="))
        .collect::<Vec<_>>()
        .join("&");
    assert!(!redirect_signature_valid(&unsigned, &certs));
    let parts: HashMap<&str, &str> = query
        .split('&')
        .filter_map(|pair| pair.split_once('='))
        .collect();
    let request =
        String::from_utf8(inflated(&unquote_plus(parts["SAMLRequest"])).expect("inflated"))
            .expect("text");
    assert!(request.contains("LogoutRequest"));
}

#[test]
fn a_logout_by_redirect_signed_with_ml_dsa_is_checked_against_a_key_of_its_level() {
    let certs = parse_metadata(METADATA.as_bytes()).expect("read").certs;
    let query = REDIRECT_QUERY_ML_DSA.trim();
    assert!(redirect_signature_valid(query, &certs));
    assert!(!redirect_signature_valid(query, &certs[..1]), "RSA alone");
    assert!(!redirect_signature_valid(
        &format!("{query}&RelayState=other"),
        &certs
    ));
    let other_level = query.replace("ml-dsa-65", "ml-dsa-44");
    assert!(!redirect_signature_valid(&other_level, &certs));
}

#[test]
fn a_message_is_deflated_and_quoted_as_python_deflates_and_quotes_it() {
    // base64.b64encode(zlib.compressobj(wbits=-15) of the text), and urlencode of it.
    assert_eq!(
        deflated("<samlp:LogoutResponse/>"),
        "sylOzM0psPLJT88vLQlKLS7IzytO1bcDAA=="
    );
    assert_eq!(
        urlencode(&[("SAMLRequest", "a+b/c="), ("RelayState", "x y&z")]),
        "SAMLRequest=a%2Bb%2Fc%3D&RelayState=x+y%26z"
    );
    assert_eq!(unquote_plus("a%2Bb+c"), "a+b c");
}

fn jwk_of(pairs: &[(&str, &str)]) -> Map<String, Value> {
    pairs
        .iter()
        .map(|(name, value)| ((*name).to_owned(), json!(value)))
        .collect()
}

#[test]
fn a_token_is_checked_with_the_provider_key_of_its_algorithm() {
    let random = SystemRandom::new();
    let document = signature::EcdsaKeyPair::generate_pkcs8(
        &signature::ECDSA_P256_SHA256_FIXED_SIGNING,
        &random,
    )
    .expect("a key");
    let pair = signature::EcdsaKeyPair::from_pkcs8(
        &signature::ECDSA_P256_SHA256_FIXED_SIGNING,
        document.as_ref(),
    )
    .expect("a key");
    let point = pair.public_key().as_ref().to_vec();
    let (x, y) = (
        URL_SAFE_NO_PAD.encode(&point[1..33]),
        URL_SAFE_NO_PAD.encode(&point[33..]),
    );
    let jwk = jwk_of(&[("kty", "EC"), ("crv", "P-256"), ("x", &x), ("y", &y)]);
    let signed = b"header.claims";
    let sig = pair.sign(&random, signed).expect("signed");
    assert!(jwk_verifies(&jwk, "ES256", signed, sig.as_ref()));
    assert!(!jwk_verifies(&jwk, "ES384", signed, sig.as_ref()));
    assert!(!jwk_verifies(&jwk, "ES256", b"header.other", sig.as_ref()));
    assert!(!jwk_verifies(&jwk, "RS256", signed, sig.as_ref()));
    let edwards = signature::Ed25519KeyPair::generate().expect("a key");
    let okp = jwk_of(&[
        ("kty", "OKP"),
        ("crv", "Ed25519"),
        ("x", &URL_SAFE_NO_PAD.encode(edwards.public_key().as_ref())),
    ]);
    assert!(jwk_verifies(
        &okp,
        "EdDSA",
        signed,
        edwards.sign(signed).as_ref()
    ));
}

#[test]
fn a_logout_tokens_claims_are_checked_as_pyjwt_checks_them() {
    let now = crate::running::now() as i64;
    let claims = |value: Value| value.as_object().cloned().expect("an object");
    let good =
        claims(json!({ "iss": "https://op", "aud": ["client", "other"], "iat": now, "jti": "j" }));
    let required = ["iat", "iss", "aud", "jti"];
    assert_eq!(
        check_claims(&good, "client", "https://op", &required),
        Ok(())
    );
    let refusal = |value: Value| {
        check_claims(&claims(value), "client", "https://op", &required)
            .map_err(|failure| failure.to_string())
    };
    assert_eq!(
        refusal(json!({ "iss": "https://op", "aud": "client", "iat": now })),
        Err("the token does not verify: Token is missing the \"jti\" claim".into())
    );
    assert_eq!(
        refusal(json!({ "iss": "https://op", "aud": "else", "iat": now, "jti": "j" })),
        Err("the token does not verify: Audience doesn't match".into())
    );
    assert_eq!(
        refusal(json!({ "iss": "https://other", "aud": "client", "iat": now, "jti": "j" })),
        Err("the token does not verify: Invalid issuer".into())
    );
    assert_eq!(
        refusal(json!({ "iss": "https://op", "aud": "client", "iat": now + 3600, "jti": "j" })),
        Err("the token does not verify: The token is not yet valid (iat)".into())
    );
    assert_eq!(
        refusal(
            json!({ "iss": "https://op", "aud": "client", "iat": now, "exp": now - 3600, "jti": "j" })
        ),
        Err("the token does not verify: Signature has expired".into())
    );
}

#[test]
fn a_logout_ends_the_sign_ins_of_its_session_or_of_its_subject() {
    let record = json!({ "via": "oidc", "subject": "oidc https://op alice-sub", "oidc_sub": "alice-sub", "oidc_sid": "s1" });
    assert!(ends_oidc(&record, "https://op", Some("s1"), None));
    assert!(!ends_oidc(&record, "https://op", Some("s2"), None));
    assert!(ends_oidc(&record, "https://op", None, Some("alice-sub")));
    assert!(!ends_oidc(&record, "https://other", Some("s1"), None));
    let sessionless =
        json!({ "via": "oidc", "subject": "oidc https://op alice-sub", "oidc_sub": "alice-sub" });
    assert!(!ends_oidc(&sessionless, "https://op", Some("s1"), None));
    assert!(ends_oidc(
        &sessionless,
        "https://op",
        Some("s1"),
        Some("alice-sub")
    ));
}

#[test]
fn a_flow_is_taken_once_by_its_protocol_and_finishes_in_its_browser() {
    let flows = Flows::default();
    let flow = json!({ "via": "oidc", "binding": "b", "created": crate::running::now() })
        .as_object()
        .cloned()
        .expect("an object");
    flows.keep("s".into(), flow.clone());
    assert!(matches!(
        flows.take("s", "saml"),
        Err(Failure::Refused("expired", _))
    ));
    flows.keep("s".into(), flow);
    let taken = flows.take("s", "oidc").expect("taken");
    assert!(matches!(
        flows.take("s", "oidc"),
        Err(Failure::Refused("expired", _))
    ));
    assert_eq!(
        check_binding(taken["binding"].as_str().expect("text"), "b"),
        Ok(())
    );
    assert!(matches!(
        check_binding("b", "c"),
        Err(Failure::Refused("browser", _))
    ));
    assert!(matches!(
        check_binding("b", ""),
        Err(Failure::Refused("browser", _))
    ));
}

#[test]
fn a_logout_by_redirect_is_checked_with_the_digest_it_names_on_the_key_the_certificate_holds() {
    use aws_lc_rs::signature::{
        ECDSA_P256_SHA256_ASN1_SIGNING, ECDSA_P521_SHA256_ASN1_SIGNING, EcdsaKeyPair,
    };
    let signed = |certified: &'static rcgen::SignatureAlgorithm,
                  signing: &'static aws_lc_rs::signature::EcdsaSigningAlgorithm,
                  sig_alg: &str| {
        let pair = rcgen::KeyPair::generate_for(certified).expect("a key");
        let cert = rcgen::CertificateParams::new(vec!["idp.test".to_owned()])
            .expect("parameters")
            .self_signed(&pair)
            .expect("a certificate");
        let key = EcdsaKeyPair::from_pkcs8(signing, &pair.serialize_der()).expect("a key");
        let query = urlencode(&[
            ("SAMLRequest", "x"),
            ("RelayState", "r"),
            ("SigAlg", sig_alg),
        ]);
        let signature = key
            .sign(&SystemRandom::new(), query.as_bytes())
            .expect("signed");
        let query = format!(
            "{query}&{}",
            urlencode(&[("Signature", &STANDARD.encode(signature.as_ref()))])
        );
        (query, vec![cert.der().to_vec()])
    };
    // The Python server takes the digest from `SigAlg` and the algorithm from the key, so an ECDSA
    // key's signature under an `rsa-` name verifies, and any curve takes any of the three digests.
    for (certified, signing, sig_alg) in [
        (
            &rcgen::PKCS_ECDSA_P256_SHA256,
            &ECDSA_P256_SHA256_ASN1_SIGNING,
            "http://www.w3.org/2001/04/xmldsig-more#rsa-sha256",
        ),
        (
            &rcgen::PKCS_ECDSA_P521_SHA512,
            &ECDSA_P521_SHA256_ASN1_SIGNING,
            "http://www.w3.org/2001/04/xmldsig-more#ecdsa-sha256",
        ),
    ] {
        let (query, certs) = signed(certified, signing, sig_alg);
        assert!(redirect_signature_valid(&query, &certs), "{sig_alg}");
        let other = query.replace("sha256", "sha384");
        assert!(
            !redirect_signature_valid(&other, &certs),
            "{sig_alg} as sha384"
        );
    }
}

#[test]
fn pending_flows_are_capped() {
    let flows = Flows::default();
    let flow = json!({ "via": "oidc", "binding": "b", "created": crate::running::now() })
        .as_object()
        .cloned()
        .expect("an object");
    for index in 0..5 {
        flows.keep_within(format!("s{index}"), flow.clone(), 3);
    }
    assert_eq!(flows.held().flows.len(), 3);
    assert!(matches!(
        flows.take("s1", "oidc"),
        Err(Failure::Refused("expired", _))
    ));
    assert!(flows.take("s4", "oidc").is_ok());
}
