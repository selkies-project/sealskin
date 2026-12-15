// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The peer certificates, as the Python server's `test_peer_pq_certificate.py` and its trust
//! bundle case hold them.

use super::certificates::{self, Certificates};

fn pems(text: &str) -> Vec<String> {
    text.split_inclusive("-----END CERTIFICATE-----")
        .filter_map(|part| {
            part.find("-----BEGIN CERTIFICATE-----")
                .map(|at| part[at..].to_owned())
        })
        .collect()
}

#[test]
fn the_ml_dsa_key_is_issued_once_and_served_only_once_caddy_loads_it() {
    let state = tempfile::tempdir().expect("a directory");
    let refused = Certificates::init_with(state.path(), |_, _, _| false);
    let (pq_cert, pq_key) = certificates::pq_paths(state.path());
    assert!(
        pq_cert.exists() && pq_key.exists(),
        "the key is issued whatever Caddy loads"
    );
    assert_eq!(pems(&refused.own()).len(), 1);
    assert!(refused.pq_tls_line().is_empty());
    let issued = std::fs::read(&pq_key).expect("the key");
    let taken = Certificates::init_with(state.path(), |_, _, _| true);
    assert_eq!(
        std::fs::read(&pq_key).expect("the key"),
        issued,
        "issued once"
    );
    let own = pems(&taken.own());
    assert_eq!(own.len(), 2);
    assert_eq!(
        own[1].trim(),
        std::fs::read_to_string(&pq_cert)
            .expect("the certificate")
            .trim(),
        "the ML-DSA one last"
    );
    assert!(
        taken
            .pq_tls_line()
            .starts_with(&format!("tls {} ", pq_cert.display()))
    );
    assert!(
        taken
            .pq_tls_line()
            .contains("curves x25519mlkem768 x25519 secp256r1 secp384r1")
    );
}

#[test]
fn the_ml_dsa_certificate_is_listed_before_the_ecdsa_one_in_the_peer_site() {
    let state = tempfile::tempdir().expect("a directory");
    let taken = Certificates::init_with(state.path(), |_, _, _| true);
    let settings = crate::settings::Settings::read(|name| {
        (name == "node_state_path").then(|| state.path().to_string_lossy().into_owned())
    });
    let caddyfile = crate::server::caddyfile(&settings, "s3cret", &taken.pq_tls_line());
    let (cert, _, _) = certificates::paths(state.path());
    let (pq_cert, _) = certificates::pq_paths(state.path());
    let pq = caddyfile
        .find(&format!("tls {}", pq_cert.display()))
        .expect("the ML-DSA site");
    let ecdsa = caddyfile
        .find(&format!("tls {}", cert.display()))
        .expect("the ECDSA site");
    assert!(pq < ecdsa);
}

#[test]
fn a_certificate_issued_earlier_is_kept() {
    let state = tempfile::tempdir().expect("a directory");
    let (cert, key, _) = certificates::paths(state.path());
    let earlier = rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).expect("a key");
    let pem = rcgen::CertificateParams::new(vec!["sealskin-peer".to_owned()])
        .expect("parameters")
        .self_signed(&earlier)
        .expect("a certificate")
        .pem();
    std::fs::write(&cert, &pem).expect("written");
    std::fs::write(&key, earlier.serialize_pem()).expect("written");
    let kept = Certificates::init_with(state.path(), |_, _, _| false);
    assert_eq!(kept.own().trim(), pem.trim());
}

#[test]
fn a_trust_bundle_kept_from_the_last_run_survives_the_node_taking_up_a_certificate() {
    let state = tempfile::tempdir().expect("a directory");
    let other = Certificates::init_with(&state.path().join("other"), |_, _, _| false).own();
    let (_, _, trust) = certificates::paths(state.path());
    std::fs::write(&trust, format!("{}\n", other.trim())).expect("written");
    let taken = Certificates::init_with(state.path(), |_, _, _| true);
    let bundle = std::fs::read_to_string(&trust).expect("the bundle");
    assert!(bundle.contains(other.trim()));
    assert!(
        pems(&taken.own())
            .iter()
            .all(|pem| bundle.contains(pem.trim()))
    );
    assert_eq!(pems(&bundle).len(), 3);
    assert_eq!(taken.trusted(), bundle);
    assert!(taken.write_trust(&[taken.own()]), "the bundle changed");
    assert!(
        !taken.write_trust(&[taken.own(), taken.own()]),
        "each certificate once"
    );
    assert_eq!(taken.trusted().trim(), taken.own().trim());
}

#[test]
fn a_secret_setting_sealed_under_the_cluster_key_is_opened_only_with_it() {
    let state = tempfile::tempdir().expect("a directory");
    let name = crate::settings::SECRET_SETTINGS[0];
    let sealed = crate::filecrypt::wrap("the-store-key", b"secret value");
    let written = serde_json::json!({ name: sealed, "session_idle_timeout": 5 });
    crate::persistence::write_yaml(&state.path().join("settings.yml"), &written).expect("written");
    let opened = super::settings_overrides(state.path(), "the-store-key");
    assert_eq!(opened.get(name), Some(&serde_json::json!("secret value")));
    let elsewhere = super::settings_overrides(state.path(), "another-key");
    assert!(elsewhere.get(name).is_none() && elsewhere.contains_key("session_idle_timeout"));
    assert!(
        super::settings_overrides(state.path(), "")
            .get(name)
            .is_none()
    );
}
