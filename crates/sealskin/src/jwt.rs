// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The RS256 tokens a key-file client signs with its private key, read as the Python server's
//! PyJWT reads them; the signature is checked by aws-lc.
//!
//! A token is three base64url segments, header, claims, and signature, read leniently as Python's
//! `urlsafe_b64decode` reads them (padding added, characters outside the alphabet skipped). Its
//! header and claims are JSON objects, a key id in the header text, its `crit` the `b64` of RFC 7797
//! alone, and its claims encoded (no `b64: false`, which PyJWT reads only beside a payload given
//! apart); or it is no token ([`Refusal::Format`]). A token that is
//! one is taken when its header names `RS256`, its signature checks against the user's key, and
//! its claims hold: `exp` is required and, like `iat` and `nbf`, an integer in Python's `int()`
//! sense, within [`LEEWAY_SECONDS`] of now; `aud`, which nobody is asked for here, is absent or
//! empty; `sub` and `jti` are text where present ([`Refusal::Claims`] otherwise).

use aws_lc_rs::signature::{RSA_PKCS1_2048_8192_SHA256, UnparsedPublicKey};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde_json::{Map, Value};

/// Seconds a token's times may be off the server's clock.
pub const LEEWAY_SECONDS: f64 = 60.0;

/// Why a token is refused.
#[derive(Debug, PartialEq, Eq)]
pub enum Refusal {
    /// It is not three segments of base64url, or its header or claims are no JSON object.
    Format,
    /// Its algorithm, signature, or claims do not hold.
    Claims,
}

/// A segment's bytes, as Python's `urlsafe_b64decode` reads it after PyJWT pads it.
fn segment(text: &str) -> Option<Vec<u8>> {
    let mut kept: String = text
        .chars()
        .map(|ch| match ch {
            '-' => '+',
            '_' => '/',
            other => other,
        })
        .filter(|ch| ch.is_ascii_alphanumeric() || *ch == '+' || *ch == '/')
        .collect();
    if kept.len() % 4 == 1 {
        return None;
    }
    while !kept.len().is_multiple_of(4) {
        kept.push('=');
    }
    STANDARD.decode(kept).ok()
}

/// The parts of a token: its header, its claims, the bytes it signs, and its signature.
struct Parts<'a> {
    header: Map<String, Value>,
    claims: Map<String, Value>,
    signed: &'a str,
    signature: Vec<u8>,
}

fn parts(token: &str) -> Result<Parts<'_>, Refusal> {
    let (signed, signature) = token.rsplit_once('.').ok_or(Refusal::Format)?;
    let (header, claims) = signed.split_once('.').ok_or(Refusal::Format)?;
    let object = |data: Vec<u8>| match serde_json::from_slice(&data) {
        Ok(Value::Object(map)) => Ok(map),
        _ => Err(Refusal::Format),
    };
    let header = object(segment(header).ok_or(Refusal::Format)?)?;
    if header.get("kid").is_some_and(|kid| !kid.is_string()) {
        return Err(Refusal::Format);
    }
    // `crit` lists `b64` alone, which the header then holds; `b64: false` asks for it.
    if let Some(crit) = header.get("crit") {
        let Some(extensions) = crit.as_array().filter(|extensions| !extensions.is_empty()) else {
            return Err(Refusal::Format);
        };
        if !extensions.iter().all(|extension| extension == "b64") || !header.contains_key("b64") {
            return Err(Refusal::Format);
        }
    }
    // PyJWT reads an unencoded payload (`b64: false`) only beside one given apart, which no client gives.
    if header.get("b64") == Some(&Value::Bool(false)) {
        return Err(Refusal::Format);
    }
    let claims = segment(claims).ok_or(Refusal::Format)?;
    Ok(Parts {
        header,
        claims: object(claims)?,
        signed,
        signature: segment(signature).ok_or(Refusal::Format)?,
    })
}

/// A token's claims, its signature unchecked, as PyJWT decodes with `verify_signature` off.
///
/// # Errors
///
/// [`Refusal::Format`] for what is no token.
pub fn unverified_claims(token: &str) -> Result<Map<String, Value>, Refusal> {
    parts(token).map(|parts| parts.claims)
}

/// Why an RS256 token's signature is refused, in PyJWT's words.
#[derive(Debug, PartialEq, Eq)]
pub enum Unsigned {
    /// It is no token.
    Format,
    /// Its header names another algorithm.
    Algorithm,
    /// Its signature does not check.
    Signature,
}

impl std::fmt::Display for Unsigned {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::Format => "Not enough segments",
            Self::Algorithm => "The specified alg value is not allowed",
            Self::Signature => "Signature verification failed",
        })
    }
}

/// A token's claims once its RS256 signature checks with `public_key_der`, its claims unchecked.
///
/// # Errors
///
/// What is no token, names another algorithm, or does not check.
pub fn signed_claims(token: &str, public_key_der: &[u8]) -> Result<Map<String, Value>, Unsigned> {
    let parts = parts(token).map_err(|_| Unsigned::Format)?;
    if parts.header.get("alg").and_then(Value::as_str) != Some("RS256") {
        return Err(Unsigned::Algorithm);
    }
    UnparsedPublicKey::new(&RSA_PKCS1_2048_8192_SHA256, public_key_der)
        .verify(parts.signed.as_bytes(), &parts.signature)
        .map_err(|_| Unsigned::Signature)?;
    Ok(parts.claims)
}

/// An RS256 token of `claims`, its header PyJWT's, signed by `sign`.
///
/// # Errors
///
/// What `sign` fails with.
pub fn encode<E>(
    claims: &Map<String, Value>,
    sign: impl FnOnce(&[u8]) -> Result<Vec<u8>, E>,
) -> Result<String, E> {
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    let header = URL_SAFE_NO_PAD.encode(br#"{"alg":"RS256","typ":"JWT"}"#);
    let body = URL_SAFE_NO_PAD.encode(serde_json::to_vec(claims).unwrap_or_default());
    let signed = format!("{header}.{body}");
    let signature = sign(signed.as_bytes())?;
    Ok(format!("{signed}.{}", URL_SAFE_NO_PAD.encode(signature)))
}

/// A claim as Python's `int()` takes it: an integer, a float truncated, a flag, or integer text.
pub(crate) fn integer(value: &Value) -> Option<f64> {
    match value {
        Value::Number(number) => number.as_f64().map(f64::trunc),
        Value::Bool(flag) => Some(f64::from(u8::from(*flag))),
        Value::String(text) => {
            crate::settings::parse_int(text)?;
            text.trim().replace('_', "").parse().ok()
        }
        _ => None,
    }
}

/// A token's claims, its signature checked with `public_key_der` (`SubjectPublicKeyInfo` or
/// `RSAPublicKey` DER) and its claims at `now`, seconds since the epoch.
///
/// # Errors
///
/// [`Refusal::Format`] for what is no token, [`Refusal::Claims`] for one that does not hold.
pub fn verify(token: &str, public_key_der: &[u8], now: f64) -> Result<Map<String, Value>, Refusal> {
    let parts = parts(token)?;
    if parts.header.get("alg").and_then(Value::as_str) != Some("RS256") {
        return Err(Refusal::Claims);
    }
    UnparsedPublicKey::new(&RSA_PKCS1_2048_8192_SHA256, public_key_der)
        .verify(parts.signed.as_bytes(), &parts.signature)
        .map_err(|_| Refusal::Claims)?;
    let claims = parts.claims;
    let time = |name: &str| {
        claims
            .get(name)
            .map(|value| integer(value).ok_or(Refusal::Claims))
            .transpose()
    };
    let expires = time("exp")?.ok_or(Refusal::Claims)?;
    if expires <= now - LEEWAY_SECONDS {
        return Err(Refusal::Claims);
    }
    if time("iat")?.is_some_and(|issued| issued > now + LEEWAY_SECONDS)
        || time("nbf")?.is_some_and(|start| start > now + LEEWAY_SECONDS)
    {
        return Err(Refusal::Claims);
    }
    if crate::users::truthy(claims.get("aud"))
        || claims.get("sub").is_some_and(|sub| !sub.is_string())
        || claims.get("jti").is_some_and(|jti| !jti.is_string())
    {
        return Err(Refusal::Claims);
    }
    Ok(claims)
}

/// A token's header, claims, the text its signature covers, and its signature.
pub type Split<'a> = (Map<String, Value>, Map<String, Value>, &'a str, Vec<u8>);

/// A token's header, claims, the text its signature covers, and the signature, unchecked.
///
/// # Errors
///
/// [`Refusal::Format`] for what is no token.
pub fn split(token: &str) -> Result<Split<'_>, Refusal> {
    parts(token).map(|parts| (parts.header, parts.claims, parts.signed, parts.signature))
}

#[cfg(test)]
mod tests;
