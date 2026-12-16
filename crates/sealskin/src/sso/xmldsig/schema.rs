// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The XML Signature schema a signature has to satisfy before anything in it is read, as signxml
//! holds it to `xmldsig1-schema.xsd` (the core schema, XML Signature 1.1's, and the 2026 one that
//! declares `SignatureContext`) through libxml2.
//!
//! The content models are the schema's: element order and counts, required and undeclared
//! attributes (an `xsi:` attribute is allowed anywhere), character content only where a type is
//! mixed, `ID` values that are names and unique within the signature, `integer` and
//! `base64Binary` values as libxml2 checks them. A strict wildcard admits only elements the
//! loaded schemas declare, so an `ec:InclusiveNamespaces` under `CanonicalizationMethod` is
//! refused as it is there; a lax one checks a declared element and passes any other of a foreign
//! namespace. The Python server answers a signature this refuses with a 500 (signxml raises
//! `DocumentInvalid`, which it does not catch); here it is a refusal like any other.

use roxmltree::Node;

use super::{DS, DSIG11, MORE26};

const XSI: &str = "http://www.w3.org/2001/XMLSchema-instance";

type Checked = Result<(), String>;

fn is(node: Node<'_, '_>, namespace: &str, name: &str) -> bool {
    node.is_element()
        && node.tag_name().namespace() == Some(namespace)
        && node.tag_name().name() == name
}

fn label(node: Node<'_, '_>) -> String {
    format!(
        "{{{}}}{}",
        node.tag_name().namespace().unwrap_or_default(),
        node.tag_name().name()
    )
}

fn xml_space(ch: char) -> bool {
    matches!(ch, ' ' | '\t' | '\n' | '\r')
}

/// The ID values met so far: an `ID` has to be unique within the signature.
#[derive(Default)]
struct Ids(std::collections::HashSet<String>);

/// `base64Binary` as libxml2 validates it: characters outside the alphabet are passed over, no
/// data character may follow padding, and padding fits the data before it, its unused bits zero.
pub fn base64_valid(text: &str) -> bool {
    fn decoded(byte: u8) -> i16 {
        match byte {
            b'A'..=b'Z' => i16::from(byte - b'A'),
            b'a'..=b'z' => i16::from(byte - b'a') + 26,
            b'0'..=b'9' => i16::from(byte - b'0') + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' => 64,
            _ => -1,
        }
    }
    let bytes = text.as_bytes();
    let mut at = 0;
    let mut data = 0usize;
    while at < bytes.len() {
        let value = decoded(bytes[at]);
        if value == 64 {
            break;
        }
        if value >= 0 {
            data += 1;
        }
        at += 1;
    }
    let mut pad = 0;
    while at < bytes.len() {
        let value = decoded(bytes[at]);
        if (0..64).contains(&value) {
            return false;
        }
        if value == 64 {
            pad += 1;
        }
        at += 1;
    }
    let last = || {
        bytes
            .iter()
            .rev()
            .map(|byte| decoded(*byte))
            .find(|value| (0..64).contains(value))
            .unwrap_or(0)
    };
    match pad {
        0 => data.is_multiple_of(4),
        1 => data % 4 == 3 && last() & !0x3c == 0,
        2 => data % 4 == 2 && last() & !0x30 == 0,
        _ => false,
    }
}

fn integer_valid(text: &str) -> bool {
    let trimmed = text.trim_matches(xml_space);
    let digits = trimmed.strip_prefix(['+', '-']).unwrap_or(trimmed);
    !digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit())
}

fn name_valid(text: &str) -> bool {
    let trimmed = text.trim_matches(xml_space);
    let mut chars = trimmed.chars();
    chars
        .next()
        .is_some_and(|first| first.is_alphabetic() || first == '_')
        && chars.all(|ch| ch.is_alphanumeric() || matches!(ch, '_' | '-' | '.' | '\u{b7}'))
}

/// Check `node`'s attributes against those its type declares (`ID` typed ones in `ids`), each
/// `(name, required)`.
fn attributes(node: Node<'_, '_>, declared: &[(&str, bool)], ids: &mut Ids) -> Checked {
    for attribute in node.attributes() {
        if attribute.namespace() == Some(XSI) {
            continue;
        }
        let known = attribute.namespace().is_none()
            && declared.iter().any(|(name, _)| *name == attribute.name());
        if !known {
            return Err(format!(
                "{}: the attribute {:?} is not allowed",
                label(node),
                attribute.name()
            ));
        }
        if attribute.name() == "Id" {
            if !name_valid(attribute.value()) {
                return Err(format!(
                    "{}: {:?} is not a valid ID",
                    label(node),
                    attribute.value()
                ));
            }
            let value = attribute.value().trim_matches(xml_space).to_owned();
            if ids.0.contains(&value) {
                return Err(format!("{}: the ID {value:?} is not unique", label(node)));
            }
            ids.0.insert(value);
        }
    }
    for (name, required) in declared {
        if *required && node.attribute(*name).is_none() {
            return Err(format!(
                "{}: the attribute {name:?} is required",
                label(node)
            ));
        }
    }
    Ok(())
}

/// Element children in order, with a cursor a content model consumes them through.
struct Children<'a, 'input> {
    items: Vec<Node<'a, 'input>>,
    at: usize,
}

impl<'a, 'input> Children<'a, 'input> {
    /// The element children of `node`, refusing character content unless the type is `mixed`.
    fn of(node: Node<'a, 'input>, mixed: bool) -> Result<Self, String> {
        if !mixed
            && node.children().any(|child| {
                child.is_text() && !child.text().unwrap_or_default().chars().all(xml_space)
            })
        {
            return Err(format!("{}: character content is not allowed", label(node)));
        }
        Ok(Self {
            items: node.children().filter(Node::is_element).collect(),
            at: 0,
        })
    }

    fn peek(&self) -> Option<Node<'a, 'input>> {
        self.items.get(self.at).copied()
    }

    /// Take the next child if it is `ds:name`.
    fn take(&mut self, name: &str) -> Option<Node<'a, 'input>> {
        let next = self.peek().filter(|node| is(*node, DS, name))?;
        self.at += 1;
        Some(next)
    }

    fn need(&mut self, parent: Node<'_, '_>, name: &str) -> Result<Node<'a, 'input>, String> {
        self.take(name)
            .ok_or_else(|| format!("{}: a {name} is expected", label(parent)))
    }

    fn end(&self, parent: Node<'_, '_>) -> Checked {
        match self.peek() {
            None => Ok(()),
            Some(node) => Err(format!(
                "{}: {} is not expected",
                label(parent),
                label(node)
            )),
        }
    }
}

/// Text content of a simple type: no element children, the text nodes together.
fn simple(node: Node<'_, '_>) -> Result<String, String> {
    if node.children().any(|child| child.is_element()) {
        return Err(format!("{}: element content is not allowed", label(node)));
    }
    Ok(node
        .children()
        .filter(Node::is_text)
        .filter_map(|child| child.text())
        .collect())
}

fn base64_element(node: Node<'_, '_>, declared: &[(&str, bool)], ids: &mut Ids) -> Checked {
    attributes(node, declared, ids)?;
    let text = simple(node)?;
    if base64_valid(&text) {
        Ok(())
    } else {
        Err(format!("{}: not a valid base64Binary value", label(node)))
    }
}

fn string_element(node: Node<'_, '_>, ids: &mut Ids) -> Checked {
    attributes(node, &[], ids)?;
    simple(node).map(drop)
}

fn integer_element(node: Node<'_, '_>, ids: &mut Ids) -> Checked {
    attributes(node, &[], ids)?;
    if integer_valid(&simple(node)?) {
        Ok(())
    } else {
        Err(format!("{}: not a valid integer", label(node)))
    }
}

fn empty_element(node: Node<'_, '_>, declared: &[(&str, bool)], ids: &mut Ids) -> Checked {
    attributes(node, declared, ids)?;
    Children::of(node, false)?.end(node)
}

/// Check an element the loaded schemas declare globally; `None` for one they do not.
fn global(node: Node<'_, '_>, ids: &mut Ids) -> Option<Checked> {
    match node.tag_name().namespace() {
        Some(DS) => ds_global(node, ids),
        Some(DSIG11) => Some(match node.tag_name().name() {
            "ECKeyValue" => ec_key_value(node, ids),
            "DEREncodedKeyValue" => base64_element(node, &[("Id", false)], ids),
            "KeyInfoReference" => empty_element(node, &[("URI", true), ("Id", false)], ids),
            "X509Digest" => base64_element(node, &[("Algorithm", true)], ids),
            "Prime" | "GnB" | "TnB" | "PnB" => attributes(node, &[], ids),
            _ => return None,
        }),
        Some(MORE26) if node.tag_name().name() == "SignatureContext" => {
            Some(base64_element(node, &[], ids))
        }
        _ => None,
    }
}

/// A strict wildcard: a declared element, valid.
fn strict(node: Node<'_, '_>, ids: &mut Ids) -> Checked {
    global(node, ids).unwrap_or_else(|| {
        Err(format!(
            "{}: no declaration is available for it",
            label(node)
        ))
    })
}

/// A lax wildcard: a declared element is checked, another passes.
fn lax(node: Node<'_, '_>, ids: &mut Ids) -> Checked {
    global(node, ids).unwrap_or(Ok(()))
}

/// A wildcard of `##other`: an element of a namespace other than the signature's.
fn other(node: Node<'_, '_>) -> bool {
    node.tag_name()
        .namespace()
        .is_some_and(|namespace| namespace != DS)
}

fn ec_key_value(node: Node<'_, '_>, ids: &mut Ids) -> Checked {
    attributes(node, &[("Id", false)], ids)?;
    let mut children = Children::of(node, false)?;
    match children.peek() {
        Some(curve) if is(curve, DSIG11, "NamedCurve") => {
            empty_element(curve, &[("URI", true)], ids)?;
        }
        Some(parameters) if is(parameters, DSIG11, "ECParameters") => {
            attributes(parameters, &[], ids)?;
        }
        _ => return Err(format!("{}: a NamedCurve is expected", label(node))),
    }
    children.at += 1;
    match children.peek() {
        Some(key) if is(key, DSIG11, "PublicKey") => base64_element(key, &[], ids)?,
        _ => return Err(format!("{}: a PublicKey is expected", label(node))),
    }
    children.at += 1;
    children.end(node)
}

fn ds_global(node: Node<'_, '_>, ids: &mut Ids) -> Option<Checked> {
    Some(match node.tag_name().name() {
        "Signature" => signature(node, ids),
        "SignatureValue" => base64_element(node, &[("Id", false)], ids),
        "SignedInfo" => signed_info(node, ids),
        "CanonicalizationMethod" => canonicalization_method(node, ids),
        "SignatureMethod" => signature_method(node, ids),
        "Reference" => reference(node, ids),
        "Transforms" => transforms(node, ids),
        "Transform" => transform(node, ids),
        "DigestMethod" => digest_method(node, ids),
        "DigestValue" => base64_element(node, &[], ids),
        "KeyInfo" => key_info(node, ids),
        "KeyName" | "MgmtData" => string_element(node, ids),
        "KeyValue" => key_value(node, ids),
        "RetrievalMethod" => retrieval_method(node, ids),
        "X509Data" => x509_data(node, ids),
        "PGPData" => pgp_data(node, ids),
        "SPKIData" => spki_data(node, ids),
        "Object" => object(node, ids),
        "Manifest" => manifest(node, ids),
        "SignatureProperties" => signature_properties(node, ids),
        "SignatureProperty" => signature_property(node, ids),
        "DSAKeyValue" => dsa_key_value(node, ids),
        "RSAKeyValue" => rsa_key_value(node, ids),
        _ => return None,
    })
}

fn signature(node: Node<'_, '_>, ids: &mut Ids) -> Checked {
    attributes(node, &[("Id", false)], ids)?;
    let mut children = Children::of(node, false)?;
    signed_info(children.need(node, "SignedInfo")?, ids)?;
    base64_element(
        children.need(node, "SignatureValue")?,
        &[("Id", false)],
        ids,
    )?;
    if let Some(info) = children.take("KeyInfo") {
        key_info(info, ids)?;
    }
    while let Some(found) = children.take("Object") {
        object(found, ids)?;
    }
    children.end(node)
}

fn signed_info(node: Node<'_, '_>, ids: &mut Ids) -> Checked {
    attributes(node, &[("Id", false)], ids)?;
    let mut children = Children::of(node, false)?;
    canonicalization_method(children.need(node, "CanonicalizationMethod")?, ids)?;
    signature_method(children.need(node, "SignatureMethod")?, ids)?;
    reference(children.need(node, "Reference")?, ids)?;
    while let Some(found) = children.take("Reference") {
        reference(found, ids)?;
    }
    children.end(node)
}

fn canonicalization_method(node: Node<'_, '_>, ids: &mut Ids) -> Checked {
    attributes(node, &[("Algorithm", true)], ids)?;
    for child in Children::of(node, true)?.items {
        strict(child, ids)?;
    }
    Ok(())
}

fn signature_method(node: Node<'_, '_>, ids: &mut Ids) -> Checked {
    attributes(node, &[("Algorithm", true)], ids)?;
    let mut children = Children::of(node, true)?;
    if let Some(length) = children.take("HMACOutputLength") {
        integer_element(length, ids)?;
    }
    while let Some(next) = children.peek() {
        if !other(next) {
            return children.end(node);
        }
        strict(next, ids)?;
        children.at += 1;
    }
    Ok(())
}

fn reference(node: Node<'_, '_>, ids: &mut Ids) -> Checked {
    attributes(node, &[("Id", false), ("URI", false), ("Type", false)], ids)?;
    let mut children = Children::of(node, false)?;
    if let Some(found) = children.take("Transforms") {
        transforms(found, ids)?;
    }
    digest_method(children.need(node, "DigestMethod")?, ids)?;
    base64_element(children.need(node, "DigestValue")?, &[], ids)?;
    children.end(node)
}

fn transforms(node: Node<'_, '_>, ids: &mut Ids) -> Checked {
    attributes(node, &[], ids)?;
    let mut children = Children::of(node, false)?;
    transform(children.need(node, "Transform")?, ids)?;
    while let Some(found) = children.take("Transform") {
        transform(found, ids)?;
    }
    children.end(node)
}

fn transform(node: Node<'_, '_>, ids: &mut Ids) -> Checked {
    attributes(node, &[("Algorithm", true)], ids)?;
    for child in Children::of(node, true)?.items {
        if is(child, DS, "XPath") {
            string_element(child, ids)?;
        } else if other(child) {
            lax(child, ids)?;
        } else {
            return Err(format!("{}: {} is not expected", label(node), label(child)));
        }
    }
    Ok(())
}

/// Content of only foreign elements, each checked laxly.
fn foreign_only(node: Node<'_, '_>, mixed: bool, ids: &mut Ids) -> Checked {
    for child in Children::of(node, mixed)?.items {
        if !other(child) {
            return Err(format!("{}: {} is not expected", label(node), label(child)));
        }
        lax(child, ids)?;
    }
    Ok(())
}

fn digest_method(node: Node<'_, '_>, ids: &mut Ids) -> Checked {
    attributes(node, &[("Algorithm", true)], ids)?;
    foreign_only(node, true, ids)
}

fn key_info(node: Node<'_, '_>, ids: &mut Ids) -> Checked {
    attributes(node, &[("Id", false)], ids)?;
    let children = Children::of(node, true)?;
    if children.items.is_empty() {
        return Err(format!("{}: missing child elements", label(node)));
    }
    for child in children.items {
        let known = [
            "KeyName",
            "KeyValue",
            "RetrievalMethod",
            "X509Data",
            "PGPData",
            "SPKIData",
            "MgmtData",
        ]
        .iter()
        .any(|name| is(child, DS, name));
        if known {
            ds_global(child, ids).unwrap_or(Ok(()))?;
        } else if other(child) {
            lax(child, ids)?;
        } else {
            return Err(format!("{}: {} is not expected", label(node), label(child)));
        }
    }
    Ok(())
}

fn key_value(node: Node<'_, '_>, ids: &mut Ids) -> Checked {
    attributes(node, &[], ids)?;
    let children = Children::of(node, true)?;
    let [child] = children.items.as_slice() else {
        return Err(format!("{}: exactly one key is expected", label(node)));
    };
    if is(*child, DS, "DSAKeyValue") || is(*child, DS, "RSAKeyValue") {
        ds_global(*child, ids).unwrap_or(Ok(()))
    } else if other(*child) {
        lax(*child, ids)
    } else {
        Err(format!(
            "{}: {} is not expected",
            label(node),
            label(*child)
        ))
    }
}

fn retrieval_method(node: Node<'_, '_>, ids: &mut Ids) -> Checked {
    attributes(node, &[("URI", false), ("Type", false)], ids)?;
    let mut children = Children::of(node, false)?;
    if let Some(found) = children.take("Transforms") {
        transforms(found, ids)?;
    }
    children.end(node)
}

fn x509_data(node: Node<'_, '_>, ids: &mut Ids) -> Checked {
    attributes(node, &[], ids)?;
    let children = Children::of(node, false)?;
    if children.items.is_empty() {
        return Err(format!("{}: missing child elements", label(node)));
    }
    for child in children.items {
        let name = child.tag_name().name();
        if child.tag_name().namespace() == Some(DS) {
            match name {
                "X509IssuerSerial" => {
                    attributes(child, &[], ids)?;
                    let mut parts = Children::of(child, false)?;
                    string_element(parts.need(child, "X509IssuerName")?, ids)?;
                    integer_element(parts.need(child, "X509SerialNumber")?, ids)?;
                    parts.end(child)?;
                }
                "X509SKI" | "X509Certificate" | "X509CRL" => base64_element(child, &[], ids)?,
                "X509SubjectName" => string_element(child, ids)?,
                _ => return Err(format!("{}: {} is not expected", label(node), label(child))),
            }
        } else if other(child) {
            lax(child, ids)?;
        } else {
            return Err(format!("{}: {} is not expected", label(node), label(child)));
        }
    }
    Ok(())
}

fn pgp_data(node: Node<'_, '_>, ids: &mut Ids) -> Checked {
    attributes(node, &[], ids)?;
    let mut children = Children::of(node, false)?;
    if let Some(id) = children.take("PGPKeyID") {
        base64_element(id, &[], ids)?;
        if let Some(packet) = children.take("PGPKeyPacket") {
            base64_element(packet, &[], ids)?;
        }
    } else {
        base64_element(children.need(node, "PGPKeyPacket")?, &[], ids)?;
    }
    while let Some(next) = children.peek() {
        if !other(next) {
            break;
        }
        lax(next, ids)?;
        children.at += 1;
    }
    children.end(node)
}

fn spki_data(node: Node<'_, '_>, ids: &mut Ids) -> Checked {
    attributes(node, &[], ids)?;
    let mut children = Children::of(node, false)?;
    base64_element(children.need(node, "SPKISexp")?, &[], ids)?;
    loop {
        if let Some(next) = children.peek().filter(|next| other(*next)) {
            lax(next, ids)?;
            children.at += 1;
        }
        match children.take("SPKISexp") {
            Some(sexp) => base64_element(sexp, &[], ids)?,
            None => break,
        }
    }
    children.end(node)
}

fn object(node: Node<'_, '_>, ids: &mut Ids) -> Checked {
    attributes(
        node,
        &[("Id", false), ("MimeType", false), ("Encoding", false)],
        ids,
    )?;
    for child in Children::of(node, true)?.items {
        lax(child, ids)?;
    }
    Ok(())
}

fn manifest(node: Node<'_, '_>, ids: &mut Ids) -> Checked {
    attributes(node, &[("Id", false)], ids)?;
    let mut children = Children::of(node, false)?;
    reference(children.need(node, "Reference")?, ids)?;
    while let Some(found) = children.take("Reference") {
        reference(found, ids)?;
    }
    children.end(node)
}

fn signature_properties(node: Node<'_, '_>, ids: &mut Ids) -> Checked {
    attributes(node, &[("Id", false)], ids)?;
    let mut children = Children::of(node, false)?;
    signature_property(children.need(node, "SignatureProperty")?, ids)?;
    while let Some(found) = children.take("SignatureProperty") {
        signature_property(found, ids)?;
    }
    children.end(node)
}

fn signature_property(node: Node<'_, '_>, ids: &mut Ids) -> Checked {
    attributes(node, &[("Target", true), ("Id", false)], ids)?;
    let children = Children::of(node, true)?;
    if children.items.is_empty() {
        return Err(format!("{}: missing child elements", label(node)));
    }
    foreign_only(node, true, ids)
}

fn dsa_key_value(node: Node<'_, '_>, ids: &mut Ids) -> Checked {
    attributes(node, &[], ids)?;
    let mut children = Children::of(node, false)?;
    let binary =
        |children: &mut Children<'_, '_>, name: &str, ids: &mut Ids| match children.take(name) {
            Some(found) => base64_element(found, &[], ids).map(|()| true),
            None => Ok(false),
        };
    if binary(&mut children, "P", ids)? {
        base64_element(children.need(node, "Q")?, &[], ids)?;
    }
    binary(&mut children, "G", ids)?;
    base64_element(children.need(node, "Y")?, &[], ids)?;
    binary(&mut children, "J", ids)?;
    if binary(&mut children, "Seed", ids)? {
        base64_element(children.need(node, "PgenCounter")?, &[], ids)?;
    }
    children.end(node)
}

fn rsa_key_value(node: Node<'_, '_>, ids: &mut Ids) -> Checked {
    attributes(node, &[], ids)?;
    let mut children = Children::of(node, false)?;
    base64_element(children.need(node, "Modulus")?, &[], ids)?;
    base64_element(children.need(node, "Exponent")?, &[], ids)?;
    children.end(node)
}

/// Hold a `ds:Signature` element to the schema.
///
/// # Errors
///
/// What the schema refuses, worded after libxml2's report.
pub fn validate(node: Node<'_, '_>) -> Checked {
    signature(node, &mut Ids::default())
}
