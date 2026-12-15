// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! RSA keys in PEM, through aws-lc-rs: the server's own key, which signs the handshake's nonce
//! and unwraps a client's secret, and the key pairs the server makes for its users' key files.
//!
//! The server's key file is PKCS#8 (`PRIVATE KEY`) or PKCS#1 (`RSA PRIVATE KEY`), as the image's
//! init or an operator wrote it; keys are written as the Python server's `cryptography` writes
//! them, PKCS#8 for a private key and `SubjectPublicKeyInfo` for a public one, base64 in lines of
//! 64 characters.

use std::fmt;
use std::path::Path;

use aws_lc_rs::encoding::AsDer as _;
use aws_lc_rs::rsa::{
    KeyPair, KeySize, OAEP_SHA256_MGF1SHA256, OaepPrivateDecryptingKey, PrivateDecryptingKey,
};
use aws_lc_rs::signature::{RSA_PKCS1_SHA256, RSA_PSS_SHA256, RsaKeyPair};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use rustls_pki_types::pem::PemObject as _;
use rustls_pki_types::{PrivateKeyDer, SubjectPublicKeyInfoDer};

/// Why a key could not be read or used.
#[derive(Debug)]
pub struct KeyError(String);

impl fmt::Display for KeyError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for KeyError {}

impl KeyError {
    pub(crate) fn new(why: impl fmt::Display) -> Self {
        Self(why.to_string())
    }
}

/// DER as PEM under a label, as OpenSSL writes it.
#[must_use]
pub fn pem(label: &str, der: &[u8]) -> String {
    let encoded = STANDARD.encode(der);
    let mut out = format!("-----BEGIN {label}-----\n");
    for line in encoded.as_bytes().chunks(64) {
        out.push_str(&String::from_utf8_lossy(line));
        out.push('\n');
    }
    out.push_str(&format!("-----END {label}-----\n"));
    out
}

/// The DER of a public key PEM: `SubjectPublicKeyInfo` (`PUBLIC KEY`), or PKCS#1's
/// `RSAPublicKey` (`RSA PUBLIC KEY`), both of which aws-lc verifies with and the Python server's
/// `cryptography` loads.
///
/// # Errors
///
/// Text that holds no public key.
pub fn public_key_der(text: &str) -> Result<Vec<u8>, KeyError> {
    if let Ok(der) = SubjectPublicKeyInfoDer::from_pem_slice(text.as_bytes()) {
        return Ok(der.as_ref().to_vec());
    }
    let body = text
        .split_once("-----BEGIN RSA PUBLIC KEY-----")
        .and_then(|(_, rest)| rest.split_once("-----END RSA PUBLIC KEY-----"))
        .map(|(body, _)| body.split_whitespace().collect::<String>())
        .ok_or_else(|| KeyError::new("no public key"))?;
    STANDARD.decode(body).map_err(KeyError::new)
}

/// The PKCS#8 DER of a private key PEM, PKCS#1 converted.
fn pkcs8_of(text: &[u8]) -> Result<Vec<u8>, KeyError> {
    match PrivateKeyDer::from_pem_slice(text).map_err(KeyError::new)? {
        PrivateKeyDer::Pkcs8(der) => Ok(der.secret_pkcs8_der().to_vec()),
        PrivateKeyDer::Pkcs1(der) => {
            let pair = KeyPair::from_der(der.secret_pkcs1_der()).map_err(KeyError::new)?;
            Ok(pair.as_der().map_err(KeyError::new)?.as_ref().to_vec())
        }
        _ => Err(KeyError::new("not an RSA key")),
    }
}

/// The server's RSA key.
pub struct ServerKey {
    signing: RsaKeyPair,
    decrypting: OaepPrivateDecryptingKey,
    public_der: Vec<u8>,
}

impl fmt::Debug for ServerKey {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_struct("ServerKey").finish_non_exhaustive()
    }
}

impl ServerKey {
    /// Read the server's key from its PEM.
    ///
    /// # Errors
    ///
    /// Text that holds no RSA private key aws-lc takes.
    pub fn from_pem(text: &[u8]) -> Result<Self, KeyError> {
        let pkcs8 = pkcs8_of(text)?;
        let signing = RsaKeyPair::from_pkcs8(&pkcs8).map_err(KeyError::new)?;
        let private = PrivateDecryptingKey::from_pkcs8(&pkcs8).map_err(KeyError::new)?;
        let public_der = private
            .public_key()
            .as_der()
            .map_err(KeyError::new)?
            .as_ref()
            .to_vec();
        let decrypting = OaepPrivateDecryptingKey::new(private).map_err(KeyError::new)?;
        Ok(Self {
            signing,
            decrypting,
            public_der,
        })
    }

    /// Read the server's key file.
    ///
    /// # Errors
    ///
    /// A file that cannot be read, or holds no RSA private key.
    pub fn load(path: &Path) -> Result<Self, KeyError> {
        Self::from_pem(&std::fs::read(path).map_err(KeyError::new)?)
    }

    /// The public key as DER `SubjectPublicKeyInfo`.
    #[must_use]
    pub fn public_der(&self) -> &[u8] {
        &self.public_der
    }

    /// The public key as PEM, which key files carry for their clients to check the server with.
    #[must_use]
    pub fn public_pem(&self) -> String {
        pem("PUBLIC KEY", &self.public_der)
    }

    /// An RSA-PSS signature over `data`: SHA-256, MGF1 with SHA-256, a 32-byte salt.
    ///
    /// # Errors
    ///
    /// aws-lc failing to sign.
    pub fn sign(&self, data: &[u8]) -> Result<Vec<u8>, KeyError> {
        let mut signature = vec![0; self.signing.public_modulus_len()];
        self.signing
            .sign(
                &RSA_PSS_SHA256,
                &aws_lc_rs::rand::SystemRandom::new(),
                data,
                &mut signature,
            )
            .map_err(KeyError::new)?;
        Ok(signature)
    }

    /// An RSA PKCS#1 v1.5 signature over `data` with SHA-256, as RS256 tokens carry.
    ///
    /// # Errors
    ///
    /// aws-lc failing to sign.
    pub fn sign_pkcs1(&self, data: &[u8]) -> Result<Vec<u8>, KeyError> {
        let mut signature = vec![0; self.signing.public_modulus_len()];
        self.signing
            .sign(
                &RSA_PKCS1_SHA256,
                &aws_lc_rs::rand::SystemRandom::new(),
                data,
                &mut signature,
            )
            .map_err(KeyError::new)?;
        Ok(signature)
    }

    /// The plaintext of an RSA-OAEP (SHA-256, MGF1 with SHA-256, no label) ciphertext.
    ///
    /// # Errors
    ///
    /// A ciphertext that does not open under this key.
    pub fn unwrap(&self, ciphertext: &[u8]) -> Result<Vec<u8>, KeyError> {
        let mut plaintext = vec![0; self.decrypting.min_output_size()];
        let opened = self
            .decrypting
            .decrypt(&OAEP_SHA256_MGF1SHA256, ciphertext, &mut plaintext, None)
            .map_err(KeyError::new)?;
        Ok(opened.to_vec())
    }
}

/// A new RSA key pair: the private key as PKCS#8 PEM and the public one as PEM.
///
/// # Errors
///
/// aws-lc failing to make or encode the key.
pub fn generate(size: KeySize) -> Result<(String, String), KeyError> {
    let pair = KeyPair::generate(size).map_err(KeyError::new)?;
    let private = pair.as_der().map_err(KeyError::new)?;
    let public = aws_lc_rs::signature::KeyPair::public_key(&pair)
        .as_der()
        .map_err(KeyError::new)?;
    Ok((
        pem("PRIVATE KEY", private.as_ref()),
        pem("PUBLIC KEY", public.as_ref()),
    ))
}
