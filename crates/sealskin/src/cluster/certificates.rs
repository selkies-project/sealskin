// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The certificates of the peer listener and the bundle of those it trusts.
//!
//! Each is self-signed, a ten-year trust anchor for [`PEER_NAME`]: an ECDSA P-384 one with
//! SHA-384, and an ML-DSA-65 one beside it, served first, where the node's Caddy can load that key
//! (Caddy built with Go 1.26 or older refuses its whole configuration over one). A client whose
//! TLS stack offers ML-DSA signatures takes the second, any other the first. Keys are issued once.

use std::io::Write as _;
use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use rcgen::{BasicConstraints, CertificateParams, DnType, IsCa, KeyPair, SanType};

use super::PEER_NAME;

/// Caddy's default groups, with P-384 for the ECDSA certificate: where two certificates are
/// listed, Go offers a TLS 1.2 client one only if the server's groups include its curve.
const PEER_GROUPS: &str = "x25519mlkem768 x25519 secp256r1 secp384r1";

/// The peer certificates of this node and the trust bundle Caddy reads.
pub struct Certificates {
    state: PathBuf,
    ecdsa: String,
    pq: String,
    trust: Mutex<String>,
}

fn self_signed(key: &KeyPair) -> Result<String, rcgen::Error> {
    let mut params = CertificateParams::new(Vec::<String>::new())?;
    params
        .distinguished_name
        .push(DnType::CommonName, PEER_NAME);
    params.subject_alt_names = vec![SanType::DnsName(PEER_NAME.try_into()?)];
    params.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
    let now = time::OffsetDateTime::now_utc();
    params.not_before = now - time::Duration::days(1);
    params.not_after = now + time::Duration::days(3650);
    params.serial_number = Some(random_serial());
    Ok(params.self_signed(key)?.pem())
}

/// A serial number as `x509.random_serial_number` makes one: 159 random bits, positive.
fn random_serial() -> rcgen::SerialNumber {
    let mut bytes: [u8; 20] = aws_lc_rs::rand::generate(&aws_lc_rs::rand::SystemRandom::new())
        .expect("the system's random source")
        .expose();
    bytes[0] &= 0x7f;
    rcgen::SerialNumber::from_slice(&bytes)
}

/// Write a key, which this process alone may read, and its certificate.
fn write_pair(
    state: &Path,
    cert: &Path,
    key: &Path,
    key_pem: &str,
    pem: &str,
) -> std::io::Result<()> {
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(state)?;
    std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(key)?
        .write_all(key_pem.as_bytes())?;
    std::fs::write(cert, pem)
}

/// The PEM of a certificate kept at `cert_path` beside its key, issued once with `algorithm`.
fn ensure(
    state: &Path,
    cert_path: &Path,
    key_path: &Path,
    algorithm: &'static rcgen::SignatureAlgorithm,
) -> Option<String> {
    if cert_path.exists() && key_path.exists() {
        return std::fs::read_to_string(cert_path).ok();
    }
    let issued = KeyPair::generate_for(algorithm)
        .and_then(|pair| self_signed(&pair).map(|pem| (pair.serialize_pem(), pem)));
    match issued {
        Ok((key_pem, pem)) => match write_pair(state, cert_path, key_path, &key_pem, &pem) {
            Ok(()) => Some(pem),
            Err(error) => {
                log::error!(
                    "Could not write the peer certificate {}: {error}",
                    cert_path.display()
                );
                None
            }
        },
        Err(error) => {
            log::error!("Could not issue a peer certificate: {error}");
            None
        }
    }
}

/// Whether the Caddy on the `PATH` accepts a site served with this certificate and key, tried on
/// a configuration of its own before any real one names them.
fn caddy_loads(state: &Path, cert: &Path, key: &Path) -> bool {
    let probe = state.join("peer_pq_probe.Caddyfile");
    let text = format!(
        "{{\n\tadmin off\n\tauto_https off\n}}\nhttps://127.0.0.1 {{\n\ttls {} {}\n\trespond ok\n}}\n",
        cert.display(),
        key.display()
    );
    let written = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&probe)
        .and_then(|mut file| file.write_all(text.as_bytes()));
    if written.is_err() {
        return false;
    }
    let Ok(mut child) = std::process::Command::new("caddy")
        .args(["validate", "--config"])
        .arg(&probe)
        .args(["--adapter", "caddyfile"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
    else {
        return false;
    };
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return status.success(),
            Ok(None) if std::time::Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(20));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return false;
            }
        }
    }
}

impl Certificates {
    /// Issue this node's peer certificates where it has none, and take up the trust bundle of the
    /// last run with this node's own certificates in it.
    #[must_use]
    pub fn init(state: &Path) -> Self {
        Self::init_with(state, caddy_loads)
    }

    /// [`Certificates::init`], asking `loads` whether Caddy loads the ML-DSA key.
    pub(super) fn init_with(state: &Path, loads: impl Fn(&Path, &Path, &Path) -> bool) -> Self {
        let (cert_path, key_path, trust) = paths(state);
        let ecdsa = ensure(state, &cert_path, &key_path, &rcgen::PKCS_ECDSA_P384_SHA384)
            .unwrap_or_default();
        let (pq_cert_path, pq_key_path) = pq_paths(state);
        let pq = ensure(state, &pq_cert_path, &pq_key_path, &rcgen::PKCS_ML_DSA_65)
            .filter(|_| loads(state, &pq_cert_path, &pq_key_path))
            .unwrap_or_default();
        let certificates = Self {
            state: state.to_path_buf(),
            ecdsa,
            pq,
            trust: Mutex::new(std::fs::read_to_string(trust).unwrap_or_default()),
        };
        let own = certificates.own();
        let held = certificates.trusted();
        if !held.contains(own.trim()) {
            let text = format!("{}\n{own}", held.trim());
            certificates.write_text(text.trim_start());
        }
        certificates
    }

    /// The PEM of every peer certificate this node serves, the ML-DSA one last.
    #[must_use]
    pub fn own(&self) -> String {
        if self.pq.is_empty() {
            format!("{}\n", self.ecdsa.trim())
        } else {
            format!("{}\n{}\n", self.ecdsa.trim(), self.pq.trim())
        }
    }

    /// The Caddyfile block that serves the ML-DSA certificate, empty where there is none to serve.
    #[must_use]
    pub fn pq_tls_line(&self) -> String {
        if self.pq.is_empty() {
            return String::new();
        }
        let (cert, key) = pq_paths(&self.state);
        format!(
            "tls {} {} {{\n                curves {PEER_GROUPS}\n        }}",
            cert.display(),
            key.display()
        )
    }

    /// The trust bundle: the PEM of every certificate a peer may serve.
    #[must_use]
    pub fn trusted(&self) -> String {
        self.trust
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Write the trust bundle of these certificates, each once; whether it changed.
    pub fn write_trust(&self, certificates: &[String]) -> bool {
        let mut seen: Vec<&str> = Vec::new();
        for certificate in certificates {
            let trimmed = certificate.trim();
            if !seen.contains(&trimmed) {
                seen.push(trimmed);
            }
        }
        self.write_text(&format!("{}\n", seen.join("\n")))
    }

    fn write_text(&self, text: &str) -> bool {
        let mut held = self.trust.lock().unwrap_or_else(PoisonError::into_inner);
        if *held == text {
            return false;
        }
        text.clone_into(&mut held);
        let (_, _, path) = paths(&self.state);
        let temporary = path.with_extension("pem.tmp");
        let written = std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&self.state)
            .and_then(|()| std::fs::write(&temporary, text))
            .and_then(|()| std::fs::rename(&temporary, &path));
        if let Err(error) = written {
            log::error!("Could not write the peer trust bundle: {error}");
        }
        true
    }
}

/// The paths of the ECDSA certificate, its key, and the trust bundle.
#[must_use]
pub fn paths(state: &Path) -> (PathBuf, PathBuf, PathBuf) {
    (
        state.join("peer_cert.pem"),
        state.join("peer_key.pem"),
        state.join("peer_trust.pem"),
    )
}

pub(super) fn pq_paths(state: &Path) -> (PathBuf, PathBuf) {
    (
        state.join("peer_pq_cert.pem"),
        state.join("peer_pq_key.pem"),
    )
}
