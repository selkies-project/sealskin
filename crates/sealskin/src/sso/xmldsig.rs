// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! XML Signature verification of a SAML message against the provider's certificates, step for
//! step as the Python server's signxml 5.4 does it with lxml, which the fixtures under
//! `tests/fixtures/saml` hold this module to.
//!
//! The digests and signatures are aws-lc's; the document is read by `roxmltree` with DTDs refused
//! (so no entity is ever expanded) and nesting held to libxml2's 256 elements, its line ends
//! normalized first as XML 1.0 has a parser do. Verifying [`verify`] a document:
//!
//! 1. A `ds:Manifest` anywhere is refused. The signature is the first `ds:Signature` child of the
//!    root ([`Location::Root`]) or of its first `saml:Assertion` child that has one
//!    ([`Location::Assertion`]), and the schema holds it ([`schema`]).
//! 2. Its `SignedInfo` is canonicalized as its `CanonicalizationMethod` says and checked against
//!    each certificate in turn: the certificate's validity at `now`, a key of the kind the
//!    `SignatureMethod` needs, the signature itself (RSA PKCS#1 v1.5 or PSS with the salt as long
//!    as the digest, ECDSA as `r || s` of the curve's width, ML-DSA under the `SignatureContext`
//!    it carries or an empty one), and any `KeyValue` or `DEREncodedKeyValue` beside it naming the
//!    same key. SHA-1 and HMAC are refused, as signxml's default configuration refuses them.
//! 3. The references are read from the canonical `SignedInfo` that verified, never from the
//!    document, and there has to be exactly one. Its `URI` is empty (the whole document) or
//!    `#id`: the one element whose attribute of local name `Id`, else `ID`, else `id` has that
//!    value, two of a name being refused as ambiguous.
//! 4. Comments are taken out of the referenced element, its transforms applied in order
//!    (enveloped signature, the six canonicalization methods, an InclusiveNamespaces PrefixList
//!    on an exclusive one; canonical Canonical XML 1.1 where none canonicalizes), and the digest
//!    compared.
//!
//! What is returned is the canonical form whose digest matched: a caller reads its identity from
//! those bytes parsed again, never from the document, so whatever is wrapped around the signed
//! element, or a comment splitting its text, is never read. Where signxml raises something other
//! than its own refusals (a schema break, a text after the signature, a key value under RSA-PSS),
//! the Python server refuses as for any other; so does this.
//!
//! Not verified here, though signxml would: DSA keys, SHA3-224, RSA keys under 2048 bits other
//! than PKCS#1 v1.5 with SHA-256 or SHA-512 (and none under 1024), the P-192 and P-224 curves
//! (aws-lc has none of them), a base64 transform, and documents not in UTF-8. Each is refused.
//! ML-DSA's context goes through aws-lc-rs's `PqdsaVerifier`, which the crate's `unstable` feature
//! exposes; that feature changes nothing aws-lc itself is built with.

mod c14n;
pub mod schema;

use std::borrow::Cow;

use aws_lc_rs::digest;
use aws_lc_rs::signature as sig;
use roxmltree::{Document, Node, NodeId};
use x509_parser::prelude::FromDer as _;
use x509_parser::public_key::PublicKey;
use x509_parser::x509::SubjectPublicKeyInfo;

pub use c14n::Method;

/// The XML Signature namespace.
pub const DS: &str = "http://www.w3.org/2000/09/xmldsig#";
/// XML Signature 1.1's namespace.
pub const DSIG11: &str = "http://www.w3.org/2009/xmldsig11#";
/// The namespace of the 2026 identifiers of ML-DSA and its `SignatureContext`.
pub const MORE26: &str = "http://www.w3.org/2026/08/xmldsig-more#";
const EXC_C14N: &str = "http://www.w3.org/2001/10/xml-exc-c14n#";
const SAML: &str = "urn:oasis:names:tc:SAML:2.0:assertion";
const ENVELOPED: &str = "http://www.w3.org/2000/09/xmldsig#enveloped-signature";
/// libxml2's nesting limit without `XML_PARSE_HUGE`.
const MAX_DEPTH: usize = 256;
/// What a document's namespace declarations times its tags (or its declarations squared) may come
/// to: above the 32 million of a Response with 2,000 group values that each declare two
/// namespaces, and low enough that the canonicalizer's unkeyed index of them has nothing to flood.
const PARSE_BUDGET: usize = 50_000_000;

/// Why a signature was refused, worded after signxml.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal(pub String);

impl std::fmt::Display for Refusal {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for Refusal {}

fn refuse<T>(why: impl Into<String>) -> Result<T, Refusal> {
    Err(Refusal(why.into()))
}

/// Where the signature is expected: signxml's `location`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Location {
    /// A child of the root (`./`).
    Root,
    /// A child of the root's `saml:Assertion` (`./saml:Assertion/`).
    Assertion,
}

/// The document's text with XML's line-end normalization, a byte order mark dropped.
///
/// # Errors
///
/// A document that is not UTF-8.
pub fn text_of(document: &[u8]) -> Result<Cow<'_, str>, Refusal> {
    let text = std::str::from_utf8(document)
        .map_err(|error| Refusal(format!("the document is not UTF-8: {error}")))?;
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    if text.contains('\r') {
        Ok(Cow::Owned(text.replace("\r\n", "\n").replace('\r', "\n")))
    } else {
        Ok(Cow::Borrowed(text))
    }
}

/// Parse a document as the Python server's parsers take it: no DTD, at most 256 levels deep. Unlike
/// them, a document whose namespace declarations times its tags exceed [`PARSE_BUDGET`] is refused,
/// as the canonicalization of its elements works through that product.
///
/// # Errors
///
/// Text that is no well-formed XML, carries a document type, nests deeper, or is over the budget.
pub fn parse(text: &str) -> Result<Document<'_>, Refusal> {
    // A canonicalized element declares what is in scope at it and its descendants what changes,
    // through an index of the declarations an attacker names; a document too short to reach the
    // budget is not counted.
    if text.len() > 32 * 1024 {
        let declarations = text.matches("xmlns").count();
        let tags = text.bytes().filter(|byte| *byte == b'<').count();
        if declarations.saturating_mul(tags.max(declarations)) > PARSE_BUDGET {
            return refuse(format!(
                "{declarations} namespace declarations among {tags} tags"
            ));
        }
    }
    let tree =
        Document::parse_with_options(text, crate::xml::options(false)).map_err(
            |error| match error {
                roxmltree::Error::DtdDetected => {
                    Refusal("DTD declarations are not supported in XML input".into())
                }
                other => Refusal(other.to_string()),
            },
        )?;
    let mut stack = vec![(tree.root_element(), 1usize)];
    while let Some((node, depth)) = stack.pop() {
        if depth > MAX_DEPTH {
            return refuse(format!("Excessive depth in document: {MAX_DEPTH}"));
        }
        stack.extend(
            node.children()
                .filter(Node::is_element)
                .map(|child| (child, depth + 1)),
        );
    }
    Ok(tree)
}

/// Decode base64 as Python's `base64.b64decode` does without `validate`: characters outside the
/// alphabet are passed over, the first complete padding ends the data, and a final group of one
/// character, or of two or three without their padding, is an error.
///
/// # Errors
///
/// Text outside ASCII, or a final group left incomplete.
pub fn b64decode(text: &str) -> Result<Vec<u8>, Refusal> {
    if !text.is_ascii() {
        return refuse("string argument should contain only ASCII characters");
    }
    let mut out = Vec::with_capacity(text.len() / 4 * 3);
    let (mut position, mut left, mut pads) = (0u8, 0u8, 0u8);
    for byte in text.bytes() {
        if byte == b'=' {
            if position >= 2 {
                pads += 1;
                if position + pads >= 4 {
                    return Ok(out);
                }
            }
            continue;
        }
        let value = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => continue,
        };
        pads = 0;
        match position {
            0 => {
                position = 1;
                left = value;
            }
            1 => {
                position = 2;
                out.push((left << 2) | (value >> 4));
                left = value & 0x0f;
            }
            2 => {
                position = 3;
                out.push((left << 4) | (value >> 2));
                left = value & 0x03;
            }
            _ => {
                position = 0;
                out.push((left << 6) | value);
                left = 0;
            }
        }
    }
    match position {
        0 => Ok(out),
        1 => refuse("Invalid base64-encoded string: one character more than a multiple of 4"),
        _ => refuse("Incorrect padding"),
    }
}

fn is(node: Node<'_, '_>, namespace: &str, name: &str) -> bool {
    node.is_element()
        && node.tag_name().namespace() == Some(namespace)
        && node.tag_name().name() == name
}

/// The first child of `node` that is `{namespace}name`.
fn child<'a, 'input>(
    node: Node<'a, 'input>,
    namespace: &str,
    name: &str,
) -> Option<Node<'a, 'input>> {
    node.children().find(|found| is(*found, namespace, name))
}

fn need<'a, 'input>(
    node: Node<'a, 'input>,
    namespace: &str,
    name: &str,
) -> Result<Node<'a, 'input>, Refusal> {
    child(node, namespace, name).ok_or_else(|| {
        Refusal(format!(
            "Expected to find XML element {name} in {{{}}}{}",
            node.tag_name().namespace().unwrap_or_default(),
            node.tag_name().name()
        ))
    })
}

/// An element's text as lxml's `.text` gives it: the text before its first child of any kind.
fn leading_text<'a>(node: Node<'a, '_>) -> Option<&'a str> {
    node.first_child()
        .filter(|first| first.is_text())
        .and_then(|first| first.text())
}

/// Refuse an element followed by text other than white space before its next sibling: signxml
/// serializes the element with that text and cannot parse the result.
fn check_tail(node: Node<'_, '_>) -> Result<(), Refusal> {
    let tail = node
        .next_sibling()
        .filter(|next| next.is_text())
        .and_then(|next| next.text())
        .unwrap_or_default();
    if tail
        .chars()
        .all(|ch| matches!(ch, ' ' | '\t' | '\n' | '\r'))
    {
        Ok(())
    } else {
        refuse("Extra content at the end of the document")
    }
}

/// A canonicalization method by its URI.
fn method_of(uri: &str) -> Option<(bool, bool)> {
    Some(match uri {
        "http://www.w3.org/TR/2001/REC-xml-c14n-20010315"
        | "http://www.w3.org/2006/12/xml-c14n11" => (false, false),
        "http://www.w3.org/TR/2001/REC-xml-c14n-20010315#WithComments"
        | "http://www.w3.org/2006/12/xml-c14n11#WithComments" => (false, true),
        "http://www.w3.org/2001/10/xml-exc-c14n#" => (true, false),
        "http://www.w3.org/2001/10/xml-exc-c14n#WithComments" => (true, true),
        _ => return None,
    })
}

/// The digest a digest method names; SHA-1 is refused, SHA3-224 has no aws-lc implementation.
fn digest_of(uri: &str) -> Result<&'static digest::Algorithm, Refusal> {
    Ok(match uri {
        "http://www.w3.org/2001/04/xmldsig-more#sha224" => &digest::SHA224,
        "http://www.w3.org/2001/04/xmlenc#sha256" => &digest::SHA256,
        "http://www.w3.org/2001/04/xmldsig-more#sha384" => &digest::SHA384,
        "http://www.w3.org/2001/04/xmlenc#sha512" => &digest::SHA512,
        "http://www.w3.org/2007/05/xmldsig-more#sha3-256" => &digest::SHA3_256,
        "http://www.w3.org/2007/05/xmldsig-more#sha3-384" => &digest::SHA3_384,
        "http://www.w3.org/2007/05/xmldsig-more#sha3-512" => &digest::SHA3_512,
        "http://www.w3.org/2000/09/xmldsig#sha1" => {
            return refuse("Digest algorithm SHA1 forbidden by configuration");
        }
        "http://www.w3.org/2007/05/xmldsig-more#sha3-224" => {
            return refuse("Digest algorithm SHA3_224 is not supported here");
        }
        other => return refuse(format!("Unrecognized DigestAlgorithm: {other}")),
    })
}

/// The kind of key a signature method needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Family {
    Pkcs1,
    Pss,
    Ecdsa,
    MlDsa(u8),
}

/// A signature method by its URI: its key's family and its digest.
fn signature_method(uri: &str) -> Result<(Family, Option<&'static digest::Algorithm>), Refusal> {
    const MORE: &str = "http://www.w3.org/2001/04/xmldsig-more#";
    const MORE07: &str = "http://www.w3.org/2007/05/xmldsig-more#";
    const MORE21: &str = "http://www.w3.org/2021/04/xmldsig-more#";
    let sha2 = |name: &str| match name {
        "sha224" => Some(&digest::SHA224),
        "sha256" => Some(&digest::SHA256),
        "sha384" => Some(&digest::SHA384),
        "sha512" => Some(&digest::SHA512),
        "sha3-256" => Some(&digest::SHA3_256),
        "sha3-384" => Some(&digest::SHA3_384),
        "sha3-512" => Some(&digest::SHA3_512),
        _ => None,
    };
    let unsupported = |name: &str| refuse(format!("Signature method {name} is not supported here"));
    let forbidden = |name: &str| {
        refuse(format!(
            "Signature method {name} forbidden by configuration"
        ))
    };
    if let Some(name) = uri
        .strip_prefix(MORE)
        .and_then(|rest| rest.strip_prefix("rsa-"))
    {
        return match sha2(name) {
            Some(found) if !name.starts_with("sha3-") => Ok((Family::Pkcs1, Some(found))),
            _ => refuse(format!("Unrecognized SignatureMethod: {uri}")),
        };
    }
    if let Some(name) = uri
        .strip_prefix(MORE)
        .and_then(|rest| rest.strip_prefix("ecdsa-"))
    {
        return match (name, sha2(name)) {
            ("sha1", _) => forbidden("ECDSA_SHA1"),
            (_, Some(found)) if !name.starts_with("sha3-") => Ok((Family::Ecdsa, Some(found))),
            _ => refuse(format!("Unrecognized SignatureMethod: {uri}")),
        };
    }
    if let Some(name) = uri
        .strip_prefix(MORE21)
        .and_then(|rest| rest.strip_prefix("ecdsa-"))
    {
        return match (name, sha2(name)) {
            ("sha3-224", _) => unsupported("ECDSA_SHA3_224"),
            (_, Some(found)) if name.starts_with("sha3-") => Ok((Family::Ecdsa, Some(found))),
            _ => refuse(format!("Unrecognized SignatureMethod: {uri}")),
        };
    }
    if let Some(name) = uri
        .strip_prefix(MORE07)
        .and_then(|rest| rest.strip_suffix("-rsa-MGF1"))
    {
        return match (name, sha2(name)) {
            ("sha1", _) => forbidden("SHA1_RSA_MGF1"),
            ("sha3-224", _) => unsupported("SHA3_224_RSA_MGF1"),
            (_, Some(found)) => Ok((Family::Pss, Some(found))),
            _ => refuse(format!("Unrecognized SignatureMethod: {uri}")),
        };
    }
    if let Some(level) = uri
        .strip_prefix(MORE26)
        .and_then(|rest| rest.strip_prefix("ml-dsa-"))
    {
        return match level {
            "44" => Ok((Family::MlDsa(44), None)),
            "65" => Ok((Family::MlDsa(65), None)),
            "87" => Ok((Family::MlDsa(87), None)),
            _ => refuse(format!("Unrecognized SignatureMethod: {uri}")),
        };
    }
    match uri {
        "http://www.w3.org/2000/09/xmldsig#rsa-sha1" => forbidden("RSA_SHA1"),
        "http://www.w3.org/2000/09/xmldsig#dsa-sha1" => forbidden("DSA_SHA1"),
        "http://www.w3.org/2000/09/xmldsig#hmac-sha1" => forbidden("HMAC_SHA1"),
        "http://www.w3.org/2009/xmldsig11#dsa-sha256" => unsupported("DSA_SHA256"),
        _ if uri.starts_with(MORE) && uri[MORE.len()..].starts_with("hmac-") => refuse(format!(
            "Unsupported signature algorithm {uri} without an HMAC key"
        )),
        _ => refuse(format!("Unrecognized SignatureMethod: {uri}")),
    }
}

/// An elliptic curve by the OID of its certificate's parameters, with signxml's `NamedCurve` URI.
pub(super) fn curve_of(oid: &str) -> Option<(sig::EcdsaCurve, &'static str)> {
    Some(match oid {
        "1.2.840.10045.3.1.7" => (sig::EcdsaCurve::P256, "urn:oid:1.2.840.10045.3.1.7"),
        "1.3.132.0.34" => (sig::EcdsaCurve::P384, "urn:oid:1.3.132.0.34"),
        "1.3.132.0.35" => (sig::EcdsaCurve::P521, "urn:oid:1.3.132.0.35"),
        "1.3.132.0.10" => (sig::EcdsaCurve::P256K1, "urn:oid:1.3.132.0.10"),
        _ => return None,
    })
}

/// The `NamedCurve` URIs signxml knows; another is refused (a `KeyError` in signxml).
const KNOWN_CURVES: [&str; 5] = [
    "urn:oid:1.2.840.10045.3.1.7",
    "urn:oid:1.3.132.0.34",
    "urn:oid:1.3.132.0.35",
    "urn:oid:1.2.840.10045.3.1.1",
    "urn:oid:1.3.132.0.33",
];

/// A big-endian integer without its leading zeros, for comparing key components.
fn magnitude(bytes: &[u8]) -> &[u8] {
    let start = bytes
        .iter()
        .position(|byte| *byte != 0)
        .unwrap_or(bytes.len());
    &bytes[start..]
}

/// A public key as signxml compares key values: RSA's modulus and exponent, a curve's point, or
/// ML-DSA's key bytes.
#[derive(Debug, PartialEq, Eq)]
enum KeyParts<'a> {
    Rsa(&'a [u8], &'a [u8]),
    Ec(String, &'a [u8], &'a [u8]),
    MlDsa(String, &'a [u8]),
    Other,
}

fn key_parts<'a>(spki: &'a SubjectPublicKeyInfo<'a>) -> KeyParts<'a> {
    let oid = spki.algorithm.algorithm.to_id_string();
    match spki.parsed() {
        Ok(PublicKey::RSA(rsa)) => KeyParts::Rsa(magnitude(rsa.modulus), magnitude(rsa.exponent)),
        Ok(PublicKey::EC(_)) => {
            let data: &'a [u8] = spki.subject_public_key.data.as_ref();
            let curve = spki
                .algorithm
                .parameters
                .as_ref()
                .and_then(|parameters| parameters.as_oid().ok())
                .map(|oid| oid.to_id_string())
                .unwrap_or_default();
            if data.first() == Some(&4) && data.len() % 2 == 1 {
                let half = (data.len() - 1) / 2;
                KeyParts::Ec(
                    curve,
                    magnitude(&data[1..=half]),
                    magnitude(&data[1 + half..]),
                )
            } else {
                KeyParts::Other
            }
        }
        _ if oid.starts_with("2.16.840.1.101.3.4.3.") => {
            KeyParts::MlDsa(oid, spki.subject_public_key.data.as_ref())
        }
        _ => KeyParts::Other,
    }
}

/// What a signature's `SignedInfo` and key material come to, checked against one certificate.
struct Signed<'a> {
    family: Family,
    digest: Option<&'static digest::Algorithm>,
    canonical: &'a [u8],
    value: &'a [u8],
    context: &'a [u8],
    key_value: Option<Node<'a, 'a>>,
    der_key_value: Option<Node<'a, 'a>>,
}

pub(super) fn rsa_parameters(
    padding: sig::RsaSignaturePadding,
    hash: &'static digest::Algorithm,
    bits: usize,
) -> Option<&'static sig::RsaParameters> {
    if bits >= 2048 {
        return sig::RsaParameters::get(padding, hash, aws_lc_rs::rsa::KeySize::Rsa2048);
    }
    if !(1024..2048).contains(&bits) || padding != sig::RsaSignaturePadding::PKCS1 {
        return None;
    }
    if hash == &digest::SHA256 {
        Some(&sig::RSA_PKCS1_1024_8192_SHA256_FOR_LEGACY_USE_ONLY)
    } else if hash == &digest::SHA512 {
        Some(&sig::RSA_PKCS1_1024_8192_SHA512_FOR_LEGACY_USE_ONLY)
    } else {
        None
    }
}

/// Check the signature against one certificate, as signxml does with `x509_cert` set.
fn check_certificate(signed: &Signed<'_>, der: &[u8], now: f64) -> Result<(), Refusal> {
    let (_, cert) = x509_parser::parse_x509_certificate(der)
        .map_err(|error| Refusal(format!("the certificate does not parse: {error}")))?;
    #[expect(clippy::cast_precision_loss, reason = "seconds since the epoch")]
    let (not_before, not_after) = (
        cert.validity().not_before.timestamp() as f64,
        cert.validity().not_after.timestamp() as f64,
    );
    if now < not_before {
        return refuse("provided x509_cert: certificate is not yet valid at validation time");
    }
    if now > not_after {
        return refuse("provided x509_cert: certificate has expired at validation time");
    }
    let spki = cert.public_key();
    let parts = key_parts(spki);
    let mismatch =
        || Refusal("DER encoded key value does not match specified signature algorithm".into());
    let verified = match (signed.family, &parts) {
        (Family::Pkcs1 | Family::Pss, KeyParts::Rsa(modulus, _)) => {
            let padding = if signed.family == Family::Pss {
                sig::RsaSignaturePadding::PSS
            } else {
                sig::RsaSignaturePadding::PKCS1
            };
            let bits = modulus.len() * 8
                - modulus
                    .first()
                    .map_or(8, |top| top.leading_zeros() as usize);
            let hash = signed.digest.ok_or_else(mismatch)?;
            let Some(parameters) = rsa_parameters(padding, hash, bits) else {
                return refuse(format!(
                    "an RSA key of {bits} bits is not supported here for this method"
                ));
            };
            sig::UnparsedPublicKey::new(parameters, spki.raw).verify(signed.canonical, signed.value)
        }
        (Family::Ecdsa, KeyParts::Ec(curve, _, _)) => {
            let Some((curve, _)) = curve_of(curve) else {
                return refuse(format!("the curve {curve} is not supported here"));
            };
            let hash = signed.digest.ok_or_else(mismatch)?;
            let Some(algorithm) =
                sig::EcdsaVerificationAlgorithm::get(curve, hash, sig::EcdsaSignatureFormat::Fixed)
            else {
                return refuse("this curve and digest are not supported here");
            };
            let point = spki.subject_public_key.data.as_ref();
            let width = (point.len().saturating_sub(1)) / 2;
            if signed.value.len() != width * 2 {
                return refuse(format!(
                    "Expected {} byte SignatureValue, got {}",
                    width * 2,
                    signed.value.len()
                ));
            }
            sig::UnparsedPublicKey::new(algorithm, point).verify(signed.canonical, signed.value)
        }
        (Family::MlDsa(level), KeyParts::MlDsa(oid, _)) => {
            let (algorithm, expected) = match level {
                44 => (&sig::ML_DSA_44, "2.16.840.1.101.3.4.3.17"),
                65 => (&sig::ML_DSA_65, "2.16.840.1.101.3.4.3.18"),
                _ => (&sig::ML_DSA_87, "2.16.840.1.101.3.4.3.19"),
            };
            if oid != expected {
                return refuse("Signature method ML-DSA requires a matching ML-DSA public key");
            }
            sig::ParsedPublicKey::new(algorithm, spki.raw)
                .ok()
                .and_then(|key| sig::PqdsaVerifier::new(&key).ok())
                .ok_or(aws_lc_rs::error::Unspecified)
                .and_then(|verifier| {
                    verifier.verify_with_context(signed.canonical, signed.context, signed.value)
                })
        }
        (Family::MlDsa(_), _) => {
            return refuse("Signature method ML-DSA requires a matching ML-DSA public key");
        }
        _ => return Err(mismatch()),
    };
    verified.map_err(|_| Refusal("Signature verification failed".into()))?;
    match_key_values(signed, &parts)
}

/// Refuse a `KeyValue` or `DEREncodedKeyValue` beside the certificate that names another key,
/// as signxml's `_match_key_values` does.
fn match_key_values(signed: &Signed<'_>, parts: &KeyParts<'_>) -> Result<(), Refusal> {
    let differs = |what: &str| {
        refuse(format!(
            "Both X509Data and {what} found and they represent different public keys"
        ))
    };
    if let Some(key_value) = signed.key_value {
        match (signed.family, parts) {
            (Family::MlDsa(_), _) => return differs("KeyValue"),
            (Family::Ecdsa, KeyParts::Ec(curve, x, y)) => {
                let ec = need(key_value, DSIG11, "ECKeyValue")?;
                let named = need(ec, DSIG11, "NamedCurve")?;
                let public = need(ec, DSIG11, "PublicKey")?;
                let data = b64decode(leading_text(public).unwrap_or_default())?;
                let data = data.get(1..).unwrap_or_default();
                let half = data.len() / 2;
                let Some(uri) = named.attribute("URI") else {
                    return differs("KeyValue");
                };
                if !KNOWN_CURVES.contains(&uri) {
                    return refuse(format!("the curve {uri} is not known"));
                }
                let same = curve_of(curve).is_some_and(|(_, known)| known == uri)
                    && magnitude(&data[..half]) == *x
                    && magnitude(&data[half..]) == *y;
                if !same {
                    return differs("KeyValue");
                }
            }
            (Family::Pkcs1, KeyParts::Rsa(modulus, exponent)) => {
                let rsa = need(key_value, DS, "RSAKeyValue")?;
                let number = |name: &str| -> Result<Vec<u8>, Refusal> {
                    let found = need(rsa, DS, name)?;
                    let Some(text) = leading_text(found) else {
                        return refuse("a key component has no value");
                    };
                    b64decode(text)
                };
                let (found_modulus, found_exponent) = (number("Modulus")?, number("Exponent")?);
                if magnitude(&found_modulus) != *modulus || magnitude(&found_exponent) != *exponent
                {
                    return differs("KeyValue");
                }
            }
            _ => return refuse("a KeyValue is not compared under this signature method"),
        }
    }
    if let Some(der_key_value) = signed.der_key_value {
        let der = b64decode(leading_text(der_key_value).unwrap_or_default())?;
        let Ok((_, spki)) = SubjectPublicKeyInfo::from_der(&der) else {
            return refuse("the DEREncodedKeyValue does not parse");
        };
        let found = key_parts(&spki);
        let comparable = matches!(
            (signed.family, &found, parts),
            (Family::MlDsa(_), _, _)
                | (Family::Ecdsa, KeyParts::Ec(..), KeyParts::Ec(..))
                | (Family::Pkcs1, KeyParts::Rsa(..), KeyParts::Rsa(..))
        );
        if !comparable {
            return refuse("a DEREncodedKeyValue is not compared under this signature method");
        }
        if found != *parts {
            return differs("DEREncodedKeyValue");
        }
    }
    Ok(())
}

/// The element a reference URI names: the whole document, or the one element of that ID.
fn dereference<'a>(tree: &'a Document<'a>, uri: Option<&str>) -> Result<Node<'a, 'a>, Refusal> {
    let Some(uri) = uri else {
        return refuse("References without URIs are not supported");
    };
    if uri.is_empty() {
        return Ok(tree.root_element());
    }
    if uri.starts_with("#xpointer(") {
        return refuse("XPointer references are not supported");
    }
    let Some(fragment) = uri.strip_prefix('#') else {
        return refuse(format!(
            "External URI dereferencing is not configured: {uri}"
        ));
    };
    let wanted = fragment.trim_start_matches('#');
    for name in ["Id", "ID", "id"] {
        let mut found = tree.descendants().filter(|node| {
            node.is_element()
                && node
                    .attributes()
                    .any(|attribute| attribute.name() == name && attribute.value() == wanted)
        });
        match (found.next(), found.next()) {
            (Some(_), Some(_)) => {
                return refuse(format!(
                    "Ambiguous reference URI {uri} resolved to {} nodes",
                    2 + found.count()
                ));
            }
            (Some(one), None) => return Ok(one),
            _ => {}
        }
    }
    refuse(format!("Unable to resolve reference URI: {uri}"))
}

/// The payload of a reference between transforms, as signxml's `_apply_transforms` holds it.
enum Payload<'a> {
    /// An element of the received document, with the signature an enveloped transform took out.
    Node(Node<'a, 'a>, Option<NodeId>),
    /// Canonical bytes, parsed again for the next transform that needs a tree; `signature` is
    /// the place of the signature among the `ds:Signature` elements, where it was not taken out.
    Bytes(Vec<u8>, Option<usize>),
    /// What an enveloped transform leaves of a reference to the signature itself.
    Nothing,
}

/// The InclusiveNamespaces PrefixList of a transform, split on single spaces as signxml splits it.
fn prefix_list<'a>(transform: Node<'a, '_>) -> Option<Vec<&'a str>> {
    transform
        .children()
        .find(|node| is(*node, EXC_C14N, "InclusiveNamespaces") && node.has_attribute("PrefixList"))
        .and_then(|node| node.attribute("PrefixList"))
        .map(|list| list.split(' ').collect())
}

/// Canonicalize `apex` into `out` as [`Method`] says, leaving `excluded` out.
#[cfg(fuzzing)]
pub fn c14n_into<'a>(
    apex: Node<'a, 'a>,
    method: Method<'_>,
    excluded: Option<NodeId>,
    out: &mut Vec<u8>,
) {
    c14n::canonicalize(apex, method, excluded, out);
}

fn canonical(
    apex: Node<'_, '_>,
    exclusive: bool,
    comments: bool,
    prefixes: &[&str],
    excluded: Option<NodeId>,
) -> Vec<u8> {
    let mut out = Vec::new();
    let method = Method {
        exclusive,
        comments,
        prefixes,
    };
    c14n::canonicalize(apex, method, excluded, &mut out);
    out
}

/// The `ds:Signature` elements under (and including) `node`, in document order, leaving out
/// those an enveloped transform took out with `excluded`.
fn signatures_under<'a>(
    node: Node<'a, 'a>,
    excluded: Option<NodeId>,
) -> impl Iterator<Item = Node<'a, 'a>> {
    node.descendants().filter(move |found| {
        is(*found, DS, "Signature")
            && !found
                .ancestors()
                .take_while(|ancestor| *ancestor != node)
                .chain(std::iter::once(node))
                .any(|ancestor| Some(ancestor.id()) == excluded)
    })
}

/// Apply a reference's transforms to the element it names and canonicalize what is left.
fn transformed(
    payload: Node<'_, '_>,
    transforms: &[Node<'_, '_>],
    signature: NodeId,
) -> Result<Vec<u8>, Refusal> {
    // Each canonicalization parsed again costs a frame of `run`, so the chain is bounded.
    if transforms.len() > 64 {
        return refuse("too many transforms");
    }
    run(Payload::Node(payload, None), transforms, Some(signature))
}

/// Apply `transforms` to `current`; `signature` is the one an enveloped transform takes out.
fn run(
    mut current: Payload<'_>,
    transforms: &[Node<'_, '_>],
    signature: Option<NodeId>,
) -> Result<Vec<u8>, Refusal> {
    for (at, transform) in transforms.iter().enumerate() {
        let algorithm = transform.attribute("Algorithm").unwrap_or_default();
        let method =
            if algorithm == ENVELOPED {
                None
            } else {
                Some(method_of(algorithm).ok_or_else(|| {
                    Refusal(format!("Unsupported transform algorithm: {algorithm}"))
                })?)
            };
        current = match current {
            Payload::Bytes(bytes, index) => {
                let text = String::from_utf8(bytes).map_err(|error| {
                    Refusal(format!("the transformed data is not UTF-8: {error}"))
                })?;
                let tree = parse(&text)?;
                if tree.descendants().any(|node| is(node, DS, "Manifest")) {
                    return refuse("XMLDSig Manifest elements are not supported");
                }
                let root = tree.root_element();
                let signature = match index {
                    Some(index) => Some(
                        signatures_under(root, None)
                            .nth(index)
                            .ok_or_else(|| {
                                Refusal("the signature is gone after a transform".into())
                            })?
                            .id(),
                    ),
                    None => None,
                };
                return run(Payload::Node(root, None), &transforms[at..], signature);
            }
            Payload::Node(node, excluded) => step(node, excluded, signature, method, *transform)?,
            Payload::Nothing => match method {
                None => Payload::Nothing,
                Some(_) => Payload::Bytes(Vec::new(), None),
            },
        };
    }
    match current {
        Payload::Nothing => Ok(Vec::new()),
        Payload::Bytes(bytes, _) => Ok(bytes),
        Payload::Node(node, excluded) => {
            check_tail(node)?;
            Ok(canonical(node, false, false, &[], excluded))
        }
    }
}

/// One transform over an element: the enveloped one takes `signature` out where it lies under the
/// element, a canonicalization writes the element out. The result of a canonicalization that is
/// parsed again keeps where the signature was, as signxml's `signature_index` does.
fn step<'a>(
    node: Node<'a, 'a>,
    excluded: Option<NodeId>,
    signature: Option<NodeId>,
    method: Option<(bool, bool)>,
    transform: Node<'_, '_>,
) -> Result<Payload<'a>, Refusal> {
    let present = |id: NodeId| signatures_under(node, excluded).any(|found| found.id() == id);
    match method {
        None => {
            if signature == Some(node.id()) && excluded.is_none() {
                return Ok(Payload::Nothing);
            }
            let excluded = match signature {
                Some(id) if present(id) => Some(id),
                _ => excluded,
            };
            Ok(Payload::Node(node, excluded))
        }
        Some((exclusive, _)) => {
            let index = signature
                .and_then(|id| signatures_under(node, excluded).position(|found| found.id() == id));
            check_tail(node)?;
            let prefixes = if exclusive {
                prefix_list(transform)
            } else {
                None
            };
            let bytes = canonical(
                node,
                exclusive,
                false,
                prefixes.as_deref().unwrap_or_default(),
                excluded,
            );
            Ok(Payload::Bytes(bytes, index))
        }
    }
}

/// The signature signxml reads at `location`: the root itself where it is one, else the first
/// `ds:Signature` child of the root, or of its first `saml:Assertion` child that has one.
fn locate<'a>(tree: &'a Document<'a>, location: Location) -> Option<Node<'a, 'a>> {
    let root = tree.root_element();
    if is(root, DS, "Signature") {
        return Some(root);
    }
    match location {
        Location::Root => child(root, DS, "Signature"),
        Location::Assertion => root
            .children()
            .filter(|node| is(*node, SAML, "Assertion"))
            .find_map(|assertion| child(assertion, DS, "Signature")),
    }
}

/// Verify the signature at `location` in `tree` (read by [`text_of`] and [`parse`]) against
/// `certs` (DER) at `now` (seconds since the epoch), and return the canonical form of what it
/// signs.
///
/// # Errors
///
/// A document that is not one this server reads, a signature that is missing, malformed, made
/// with another key or a method refused here, or whose reference is ambiguous or does not match.
pub fn verify(
    tree: &Document<'_>,
    location: Location,
    certs: &[Vec<u8>],
    now: f64,
) -> Result<String, Refusal> {
    if tree.descendants().any(|node| is(node, DS, "Manifest")) {
        return refuse("XMLDSig Manifest elements are not supported");
    }
    let root = tree.root_element();
    let signature = locate(tree, location).ok_or_else(|| {
        Refusal(format!(
            "Expected to find XML element Signature in {{{}}}{}",
            root.tag_name().namespace().unwrap_or_default(),
            root.tag_name().name()
        ))
    })?;
    if signature != root {
        check_tail(signature)?;
    }
    schema::validate(signature).map_err(Refusal)?;
    let signed_info = need(signature, DS, "SignedInfo")?;
    // signxml refuses any count but one once every reference is processed; refusing it first
    // spares canonicalizing and digesting thousands of them for a refusal.
    let references = signed_info
        .children()
        .filter(|node| is(*node, DS, "Reference"))
        .count();
    if references != 1 {
        return refuse(format!(
            "Expected to find 1 references, but found {references}"
        ));
    }
    let canonicalization = need(signed_info, DS, "CanonicalizationMethod")?;
    let algorithm = canonicalization.attribute("Algorithm").unwrap_or_default();
    let Some((exclusive, comments)) = method_of(algorithm) else {
        return refuse(format!("Unrecognized CanonicalizationMethod: {algorithm}"));
    };
    let method = need(signed_info, DS, "SignatureMethod")?;
    let (family, hash) = signature_method(method.attribute("Algorithm").unwrap_or_default())?;
    let contexts: Vec<Node<'_, '_>> = method
        .children()
        .filter(|node| is(*node, MORE26, "SignatureContext"))
        .collect();
    let context = match (contexts.as_slice(), family) {
        ([], _) => Vec::new(),
        ([one], Family::MlDsa(_)) => {
            let joined: String = one
                .descendants()
                .filter(Node::is_text)
                .filter_map(|node| node.text())
                .flat_map(|text| text.split_ascii_whitespace())
                .collect();
            let decoded =
                base64::Engine::decode(&base64::engine::general_purpose::STANDARD, joined)
                    .map_err(|_| Refusal("Invalid SignatureContext".into()))?;
            if decoded.len() > 255 {
                return refuse("Signature context must be bytes with a maximum length of 255");
            }
            decoded
        }
        _ => return refuse("SignatureContext is allowed once, on an ML-DSA SignatureMethod"),
    };
    if child(method, DS, "HMACOutputLength").is_some() {
        return refuse("HMACOutputLength is only supported for HMAC signatures");
    }
    let Some(value_text) = leading_text(need(signature, DS, "SignatureValue")?) else {
        return refuse("the signature value is empty");
    };
    let value = b64decode(value_text)?;
    let key_info = child(signature, DS, "KeyInfo");
    let signed_info_canonical = canonical(signed_info, exclusive, comments, &[], None);
    let checked = Signed {
        family,
        digest: hash,
        canonical: &signed_info_canonical,
        value: &value,
        context: &context,
        key_value: key_info.and_then(|info| child(info, DS, "KeyValue")),
        der_key_value: key_info.and_then(|info| child(info, DSIG11, "DEREncodedKeyValue")),
    };
    let mut last = Refusal("no certificate to check the signature with".into());
    let verified = certs
        .iter()
        .any(|der| match check_certificate(&checked, der, now) {
            Ok(()) => true,
            Err(refusal) => {
                last = refusal;
                false
            }
        });
    if !verified {
        return Err(last);
    }
    let signed_info_text =
        std::str::from_utf8(&signed_info_canonical).map_err(|error| Refusal(error.to_string()))?;
    let signed_info_tree = parse(signed_info_text)?;
    let references: Vec<Node<'_, '_>> = signed_info_tree
        .root_element()
        .children()
        .filter(|node| is(*node, DS, "Reference"))
        .collect();
    let [reference] = references.as_slice() else {
        return refuse(format!(
            "Expected to find 1 references, but found {}",
            references.len()
        ));
    };
    let payload = dereference(tree, reference.attribute("URI"))?;
    let transforms: Vec<Node<'_, '_>> = child(*reference, DS, "Transforms")
        .map(|found| {
            found
                .children()
                .filter(|node| is(*node, DS, "Transform"))
                .collect()
        })
        .unwrap_or_default();
    let bytes = transformed(payload, &transforms, signature.id())?;
    let digest_method = need(*reference, DS, "DigestMethod")?;
    let algorithm = digest_of(digest_method.attribute("Algorithm").unwrap_or_default())?;
    let Some(expected) = leading_text(need(*reference, DS, "DigestValue")?) else {
        return refuse("the digest value is empty");
    };
    let expected = b64decode(expected)?;
    if digest::digest(algorithm, &bytes).as_ref() != expected.as_slice() {
        return refuse(format!(
            "Digest mismatch for reference 0 ({})",
            reference.attribute("URI").unwrap_or_default()
        ));
    }
    let signed = String::from_utf8(bytes).map_err(|error| Refusal(error.to_string()))?;
    if signed.contains("Manifest") {
        let reparsed = parse(&signed)?;
        if reparsed.descendants().any(|node| is(node, DS, "Manifest")) {
            return refuse("XMLDSig Manifest elements are not supported");
        }
    }
    Ok(signed)
}

#[cfg(test)]
pub(crate) mod tests;

/// What a reference of the document's own signature at `location` digests, its signature left
/// unchecked: the dereference, the transforms, and the canonicalization a fuzzer reaches only
/// past a signature it cannot make.
///
/// # Errors
///
/// What [`verify`] refuses the reference for.
#[cfg(fuzzing)]
pub fn digest_input(tree: &Document<'_>, location: Location) -> Result<Vec<u8>, Refusal> {
    let signature = locate(tree, location).ok_or_else(|| Refusal("no signature".into()))?;
    let reference = child(need(signature, DS, "SignedInfo")?, DS, "Reference")
        .ok_or_else(|| Refusal("no reference".into()))?;
    let payload = dereference(tree, reference.attribute("URI"))?;
    let transforms: Vec<Node<'_, '_>> = child(reference, DS, "Transforms")
        .map(|found| {
            found
                .children()
                .filter(|node| is(*node, DS, "Transform"))
                .collect()
        })
        .unwrap_or_default();
    transformed(payload, &transforms, signature.id())
}

/// Sign a template whose `DigestValue` reads `DIGEST` and `SignatureValue` `SIGNATURE`: the digest
/// [`verify`] computes for its reference, and `sign` over the canonical `SignedInfo`.
#[cfg(test)]
pub(crate) fn sign_template(
    template: &str,
    location: Location,
    sign: impl Fn(&[u8]) -> Vec<u8>,
) -> String {
    use base64::Engine as _;
    let encode = |bytes: &[u8]| base64::engine::general_purpose::STANDARD.encode(bytes);
    let tree = parse(template).expect("the template parses");
    let signature = locate(&tree, location).expect("the template is signed");
    let signed_info = child(signature, DS, "SignedInfo").expect("signed info");
    let reference = child(signed_info, DS, "Reference").expect("a reference");
    let payload = dereference(&tree, reference.attribute("URI")).expect("the reference resolves");
    let transforms: Vec<Node<'_, '_>> = child(reference, DS, "Transforms")
        .map(|found| {
            found
                .children()
                .filter(|node| is(*node, DS, "Transform"))
                .collect()
        })
        .unwrap_or_default();
    let bytes = transformed(payload, &transforms, signature.id()).expect("the transforms apply");
    let method =
        child(reference, DS, "DigestMethod").and_then(|found| found.attribute("Algorithm"));
    let digest = digest::digest(
        digest_of(method.unwrap_or_default()).expect("a digest"),
        &bytes,
    );
    let template = template.replacen("DIGEST", &encode(digest.as_ref()), 1);
    let tree = parse(&template).expect("the template parses");
    let signature = locate(&tree, location).expect("the template is signed");
    let signed_info = child(signature, DS, "SignedInfo").expect("signed info");
    let method = child(signed_info, DS, "CanonicalizationMethod")
        .and_then(|found| found.attribute("Algorithm"));
    let (exclusive, comments) = method_of(method.unwrap_or_default()).expect("a canonicalization");
    let canonical = canonical(signed_info, exclusive, comments, &[], None);
    template.replacen("SIGNATURE", &encode(&sign(&canonical)), 1)
}
