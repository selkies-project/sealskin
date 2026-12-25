// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A SAML 2.0 Response the provider posts to the assertion consumer, read as the Python server's
//! `_signed_assertion` and `_read_assertion` read it.
//!
//! The Response carries exactly one assertion, none encrypted. Its signature is the Response's
//! own where the root has one, else the assertion's, checked by [`xmldsig::verify`] against the
//! provider's certificates. Everything that names the user is read from the canonical bytes that
//! signature covers, parsed again: a signed Response yields its one assertion from those bytes,
//! a signed assertion is read from them while the Response around it (its status, destination,
//! and the request it answers) is read from the document. Then the assertion has to come from
//! the provider, hold now within [`CLOCK_SKEW_SECONDS`], name this server as its audience,
//! confirm a bearer at this server's consumer for the request the flow sent, and be new: its ID
//! is refused for as long as it is valid.

use serde_json::{Map, Value, json};

use super::oidc::Asserted;
use super::provider::{CLOCK_SKEW_SECONDS, Failure, Flows, Idp, parse_time, refused};
use super::xmldsig::{self, Location};
use crate::settings::Settings;

const SAMLP: &str = "urn:oasis:names:tc:SAML:2.0:protocol";
const SAML: &str = "urn:oasis:names:tc:SAML:2.0:assertion";
const DS: &str = xmldsig::DS;
const SUCCESS: &str = "urn:oasis:names:tc:SAML:2.0:status:Success";
const BEARER: &str = "urn:oasis:names:tc:SAML:2.0:cm:bearer";

type Element<'a> = roxmltree::Node<'a, 'a>;

fn is(node: Element<'_>, namespace: &str, name: &str) -> bool {
    node.is_element()
        && node.tag_name().namespace() == Some(namespace)
        && node.tag_name().name() == name
}

fn child<'a>(node: Element<'a>, namespace: &str, name: &str) -> Option<Element<'a>> {
    node.children().find(|found| is(*found, namespace, name))
}

fn children<'a>(
    node: Element<'a>,
    namespace: &'static str,
    name: &'static str,
) -> impl Iterator<Item = Element<'a>> {
    node.children()
        .filter(move |found| is(*found, namespace, name))
}

/// What lxml's `findtext` gives for a child: its leading text, empty where it has none.
fn child_text<'a>(node: Element<'a>, namespace: &str, name: &str) -> Option<&'a str> {
    child(node, namespace, name).map(|found| text(found).unwrap_or_default())
}

/// An element's leading text, as lxml's `.text`.
fn text<'a>(node: Element<'a>) -> Option<&'a str> {
    node.first_child()
        .filter(|first| first.is_text())
        .and_then(|first| first.text())
}

fn failed(why: impl Into<String>) -> Failure {
    refused("failed", why)
}

fn status(response: Element<'_>) -> Result<(), Failure> {
    let code = child(response, SAMLP, "Status").and_then(|found| child(found, SAMLP, "StatusCode"));
    let value = code.map(|found| found.attribute("Value"));
    if value.flatten() == Some(SUCCESS) {
        Ok(())
    } else {
        Err(refused(
            "refused",
            format!("the provider answered {:?}", value.flatten()),
        ))
    }
}

/// Hand `read` the Response and the assertion its signature vouches for, as
/// `_signed_assertion` picks them.
///
/// # Errors
///
/// `failed` for a document that is no Response of one plain assertion or whose signature does
/// not verify against `certs`; `refused` for a signed Response whose status is not success; and
/// what `read` answers.
pub fn signed_assertion<T>(
    document: &[u8],
    certs: &[Vec<u8>],
    now: f64,
    read: impl FnOnce(Element<'_>, Element<'_>) -> Result<T, Failure>,
) -> Result<T, Failure> {
    let text = xmldsig::text_of(document).map_err(|_| failed("the response is not XML"))?;
    let tree = xmldsig::parse(&text).map_err(|_| failed("the response is not XML"))?;
    let root = tree.root_element();
    if !is(root, SAMLP, "Response") {
        return Err(failed(format!(
            "expected a Response, got '{{{}}}{}'",
            root.tag_name().namespace().unwrap_or_default(),
            root.tag_name().name()
        )));
    }
    if child(root, SAML, "EncryptedAssertion").is_some() {
        return Err(failed("encrypted assertions are not supported"));
    }
    if children(root, SAML, "Assertion").count() != 1 {
        return Err(failed("the response carries other than one assertion"));
    }
    let location = if child(root, DS, "Signature").is_some() {
        Location::Root
    } else {
        Location::Assertion
    };
    let signed = xmldsig::verify(&tree, location, certs, now).map_err(|refusal| {
        Failure::Unverified(format!("the signature does not verify: {refusal}"))
    })?;
    let signed_tree = xmldsig::parse(&signed)
        .map_err(|refusal| failed(format!("the signed part is not XML: {refusal}")))?;
    let signed_root = signed_tree.root_element();
    if is(signed_root, SAMLP, "Response") {
        status(signed_root)?;
        let assertions: Vec<Element<'_>> = children(signed_root, SAML, "Assertion").collect();
        let [assertion] = assertions.as_slice() else {
            return Err(failed(format!(
                "the response carries {} assertions",
                assertions.len()
            )));
        };
        return read(signed_root, *assertion);
    }
    if is(signed_root, SAML, "Assertion") {
        return read(root, signed_root);
    }
    Err(failed(format!(
        "the signature covers a '{{{}}}{}'",
        signed_root.tag_name().namespace().unwrap_or_default(),
        signed_root.tag_name().name()
    )))
}

/// What a flow this server started expects of the Response that answers it.
pub struct Expected<'a> {
    /// The assertion consumer the provider was asked to post to.
    pub acs: &'a str,
    /// The ID of the AuthnRequest.
    pub request_id: &'a str,
    /// This server's entity ID, the audience.
    pub entity_id: &'a str,
}

impl<'a> Expected<'a> {
    /// Read a SAML flow's record.
    #[must_use]
    pub fn of(flow: &'a Map<String, Value>) -> Self {
        let field = |name: &str| flow.get(name).and_then(Value::as_str).unwrap_or_default();
        Self {
            acs: field("acs"),
            request_id: field("request_id"),
            entity_id: field("entity_id"),
        }
    }
}

/// Validate a Response against the request it answers and return what it asserts.
///
/// # Errors
///
/// `failed` for a Response not signed by the provider, for another request, outside its
/// validity, for another audience, confirming no bearer here, or already used; `refused` where
/// the provider answered other than success.
pub fn read_assertion(
    document: &[u8],
    expected: &Expected<'_>,
    idp: &Idp,
    settings: &Settings,
    flows: &Flows,
    now: f64,
) -> Result<Asserted, Failure> {
    signed_assertion(document, &idp.certs, now, |response, assertion| {
        status(response)?;
        let destination = response.attribute("Destination");
        if destination.is_some_and(|destination| destination != expected.acs) {
            return Err(failed(format!(
                "the response is addressed to {destination:?}"
            )));
        }
        if response
            .attribute("InResponseTo")
            .is_some_and(|answered| answered != expected.request_id)
        {
            return Err(failed("the response answers another request"));
        }
        let issuer = child_text(assertion, SAML, "Issuer");
        if issuer != idp.entity_id.as_deref() {
            return Err(failed(format!("the assertion was issued by {issuer:?}")));
        }
        let conditions = child(assertion, SAML, "Conditions")
            .ok_or_else(|| failed("the assertion states no conditions"))?;
        let not_before = parse_time(conditions.attribute("NotBefore"))?;
        let not_after = parse_time(conditions.attribute("NotOnOrAfter"))?;
        let outside = not_before
            .is_some_and(|start| start != 0.0 && start > now + CLOCK_SKEW_SECONDS)
            || not_after.is_none_or(|end| end == 0.0 || end <= now - CLOCK_SKEW_SECONDS);
        let Some(not_after) = not_after.filter(|_| !outside) else {
            return Err(failed("the assertion is outside its validity"));
        };
        let audiences: Vec<Option<&str>> = conditions
            .descendants()
            .filter(|node| is(*node, SAML, "Audience"))
            .map(text)
            .collect();
        if !audiences.contains(&Some(expected.entity_id)) {
            return Err(failed(format!("the assertion is for {audiences:?}")));
        }
        let subject = child(assertion, SAML, "Subject");
        let name_id = subject.and_then(|found| child_text(found, SAML, "NameID"));
        let mut confirmed = false;
        for confirmation in subject
            .into_iter()
            .flat_map(|found| children(found, SAML, "SubjectConfirmation"))
        {
            let Some(data) = child(confirmation, SAML, "SubjectConfirmationData") else {
                continue;
            };
            if confirmation.attribute("Method") != Some(BEARER) {
                continue;
            }
            let until = parse_time(data.attribute("NotOnOrAfter"))?;
            if data.attribute("Recipient") == Some(expected.acs)
                && data.attribute("InResponseTo") == Some(expected.request_id)
                && until.is_some_and(|until| until != 0.0 && until > now - CLOCK_SKEW_SECONDS)
            {
                confirmed = true;
            }
        }
        let Some(name_id) = name_id.filter(|name| !name.is_empty() && confirmed) else {
            return Err(failed("the assertion confirms no bearer for this request"));
        };
        let assertion_id = assertion.attribute("ID").unwrap_or_default();
        if assertion_id.is_empty()
            || flows.replayed(assertion_id.to_owned(), not_after + CLOCK_SKEW_SECONDS)
        {
            return Err(failed("the assertion was already used"));
        }
        let mut attributes: Vec<(&str, Vec<&str>)> = Vec::new();
        let mut friendly: Vec<(&str, Vec<&str>)> = Vec::new();
        for attribute in assertion
            .descendants()
            .filter(|node| is(*node, SAML, "Attribute"))
        {
            let values: Vec<&str> = children(attribute, SAML, "AttributeValue")
                .map(|value| text(value).unwrap_or_default())
                .collect();
            let name = attribute.attribute("Name").unwrap_or_default();
            match attributes.iter_mut().find(|(known, _)| *known == name) {
                Some((_, known)) => known.extend(&values),
                None => attributes.push((name, values.clone())),
            }
            if let Some(friendly_name) = attribute
                .attribute("FriendlyName")
                .filter(|name| !name.is_empty())
                && !friendly.iter().any(|(known, _)| *known == friendly_name)
            {
                friendly.push((friendly_name, values));
            }
        }
        // An attribute answers to its FriendlyName too, where no attribute has that Name.
        let lookup = |name: &str| {
            attributes
                .iter()
                .chain(&friendly)
                .find(|(known, _)| *known == name)
                .map(|(_, values)| values.as_slice())
        };
        let statement = child(assertion, SAML, "AuthnStatement");
        let session_until = match statement {
            Some(found) => parse_time(found.attribute("SessionNotOnOrAfter"))?,
            None => None,
        };
        let claim = if settings.saml_username_attribute.is_empty() {
            settings.sso_username_claim.as_str()
        } else {
            settings.saml_username_attribute.as_str()
        };
        let groups_claim = if settings.saml_groups_attribute.is_empty() {
            settings.sso_groups_claim.as_str()
        } else {
            settings.saml_groups_attribute.as_str()
        };
        let username = if claim.is_empty() {
            json!(
                lookup("username")
                    .and_then(|values| values.first().copied())
                    .unwrap_or(name_id)
            )
        } else {
            lookup(claim)
                .and_then(|values| values.first())
                .map_or(Value::Null, |value| json!(value))
        };
        let groups: Vec<Value> = if groups_claim.is_empty() {
            Vec::new()
        } else {
            lookup(groups_claim)
                .unwrap_or_default()
                .iter()
                .map(|value| json!(value))
                .collect()
        };
        #[expect(clippy::cast_precision_loss, reason = "seconds")]
        let expires = session_until
            .filter(|until| *until != 0.0)
            .unwrap_or(now + settings.sso_max_age_seconds as f64);
        Ok(Asserted {
            username: Some(username),
            groups: Some(Value::Array(groups)),
            subject: format!(
                "saml {} {name_id}",
                idp.entity_id.as_deref().unwrap_or("None")
            ),
            via: "saml",
            expires,
            extra: vec![
                ("name_id", json!(name_id)),
                (
                    "session_index",
                    statement
                        .and_then(|found| found.attribute("SessionIndex"))
                        .map_or(Value::Null, |index| json!(index)),
                ),
            ],
        })
    })
}

#[cfg(test)]
mod tests;
