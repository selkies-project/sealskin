// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Canonical XML 1.0 and Exclusive XML Canonicalization 1.0 of an element and its subtree, byte
//! for byte as libxml2 writes them when signxml canonicalizes through lxml.
//!
//! signxml serializes a referenced element and parses it again before canonicalizing it, so the
//! element is canonicalized as the root of a document of its own: every namespace in scope where
//! it stands is declared on it, and the `xml:*` attributes of its ancestors are not inherited
//! (Canonical XML would carry them onto the apex). Canonical XML 1.1 takes the same path in
//! signxml, so it is the inclusive method here too.
//!
//! - Inclusive: an element renders each namespace in scope whose binding differs from its
//!   parent's, the apex all of them, and `xmlns=""` where its parent had a default namespace and
//!   it has none.
//! - Exclusive: an element renders the namespaces it visibly uses (its own prefix, its attributes'
//!   prefixes, the default namespace for an unprefixed name) and those its InclusiveNamespaces
//!   PrefixList names, each where no rendered ancestor already bound the prefix to the same URI.
//!   `#default` and an empty token name nothing: lxml passes libxml2 only the tokens its parser's
//!   name dictionary holds, never `#default`, and the empty string only once some earlier
//!   document put it there, which a fresh process has not.
//!
//! Namespace declarations come first, sorted by prefix with the default first, then attributes
//! sorted by namespace URI and local name, comparing bytes as libxml2 does. Text escapes `&`,
//! `<`, `>` and carriage return; attribute values `&`, `<`, `"`, tab, line feed and carriage
//! return. An empty element is written as a start and an end tag. Element and attribute prefixes
//! are the ones written in the document, read from its source text. The walk keeps its own stack,
//! so depth costs heap, not the thread's stack. Its namespace scopes are indexed once they grow,
//! and an element below the apex reads only the declarations its own start tag writes, so a
//! signature under thousands of namespace declarations costs no more than their length.

use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};

use roxmltree::{Node, NodeId, NodeType};

const XML_NAMESPACE: &str = "http://www.w3.org/XML/1998/namespace";

/// How to canonicalize: the method's family, whether comments are kept, and the exclusive
/// method's InclusiveNamespaces PrefixList.
#[derive(Debug, Clone, Copy)]
pub struct Method<'a> {
    /// Exclusive XML Canonicalization rather than Canonical XML.
    pub exclusive: bool,
    /// Comments are written.
    pub comments: bool,
    /// The prefixes the exclusive method renders as the inclusive one would.
    pub prefixes: &'a [&'a str],
}

/// The written prefix of a qualified name: what precedes its colon.
fn prefix_of(qname: &str) -> Option<&str> {
    qname.split_once(':').map(|(prefix, _)| prefix)
}

/// The qualified name of `element` as its start tag writes it.
fn element_qname<'input>(element: Node<'_, 'input>) -> &'input str {
    let text = element.document().input_text();
    let start = element.range().start + 1;
    let rest = &text[start..];
    let end = rest
        .find(|ch: char| ch.is_ascii_whitespace() || ch == '/' || ch == '>')
        .unwrap_or(rest.len());
    &rest[..end]
}

fn push_escaped_text(out: &mut Vec<u8>, text: &str) {
    for ch in text.chars() {
        match ch {
            '&' => out.extend_from_slice(b"&amp;"),
            '<' => out.extend_from_slice(b"&lt;"),
            '>' => out.extend_from_slice(b"&gt;"),
            '\r' => out.extend_from_slice(b"&#xD;"),
            _ => {
                let mut buffer = [0; 4];
                out.extend_from_slice(ch.encode_utf8(&mut buffer).as_bytes());
            }
        }
    }
}

fn push_escaped_attribute(out: &mut Vec<u8>, value: &str) {
    for ch in value.chars() {
        match ch {
            '&' => out.extend_from_slice(b"&amp;"),
            '<' => out.extend_from_slice(b"&lt;"),
            '"' => out.extend_from_slice(b"&quot;"),
            '\t' => out.extend_from_slice(b"&#x9;"),
            '\n' => out.extend_from_slice(b"&#xA;"),
            '\r' => out.extend_from_slice(b"&#xD;"),
            _ => {
                let mut buffer = [0; 4];
                out.extend_from_slice(ch.encode_utf8(&mut buffer).as_bytes());
            }
        }
    }
}

/// FNV-1a, the hash of the namespace scopes' index: a prefix is a few bytes, which SipHash costs
/// more to hash than the lookup saves, and the parser's budget on namespace declarations
/// (`xmldsig::parse`) leaves no flooding to resist.
struct Fnv(u64);

impl Default for Fnv {
    fn default() -> Self {
        Self(0xcbf2_9ce4_8422_2325)
    }
}

impl Hasher for Fnv {
    fn finish(&self) -> u64 {
        self.0
    }

    fn write(&mut self, bytes: &[u8]) {
        for byte in bytes {
            self.0 = (self.0 ^ u64::from(*byte)).wrapping_mul(0x0100_0000_01b3);
        }
    }
}

/// Bindings open before a scope is indexed: a SAML message has a handful, which a scan from the
/// innermost finds faster than a hash.
const SMALL: usize = 32;

/// Namespace bindings scoped to the elements being written, innermost last, and the mark of each
/// open element. Past [`SMALL`] bindings they are indexed by prefix, so a lookup under thousands
/// of namespaces costs a hash rather than a scan.
#[derive(Default)]
struct Scoped<'a> {
    pushed: Vec<(&'a str, &'a str)>,
    marks: Vec<usize>,
    index: Option<HashMap<&'a str, Vec<usize>, BuildHasherDefault<Fnv>>>,
}

impl<'a> Scoped<'a> {
    fn open(&mut self) {
        self.marks.push(self.pushed.len());
    }

    fn push(&mut self, prefix: &'a str, uri: &'a str) {
        self.pushed.push((prefix, uri));
        if let Some(index) = &mut self.index {
            index.entry(prefix).or_default().push(self.pushed.len() - 1);
        } else if self.pushed.len() > SMALL {
            let mut index: HashMap<&'a str, Vec<usize>, BuildHasherDefault<Fnv>> =
                HashMap::default();
            for (position, (bound, _)) in self.pushed.iter().enumerate() {
                index.entry(*bound).or_default().push(position);
            }
            self.index = Some(index);
        }
    }

    fn close(&mut self) {
        let mark = self.marks.pop().unwrap_or_default();
        if let Some(index) = &mut self.index {
            for (prefix, _) in &self.pushed[mark..] {
                if let Some(positions) = index.get_mut(prefix) {
                    positions.pop();
                }
            }
        }
        self.pushed.truncate(mark);
    }

    /// The innermost binding of `prefix`.
    fn lookup(&self, prefix: &str) -> Option<(&'a str, &'a str)> {
        match &self.index {
            Some(index) => index
                .get(prefix)
                .and_then(|positions| positions.last())
                .map(|position| self.pushed[*position]),
            None => self
                .pushed
                .iter()
                .rev()
                .find(|(bound, _)| *bound == prefix)
                .copied(),
        }
    }
}

/// The namespaces in scope at `element`, `xml` left out, the empty prefix for the default
/// namespace (an empty URI where `xmlns=""` undeclares it).
fn in_scope<'a>(element: Node<'a, '_>) -> impl Iterator<Item = (&'a str, &'a str)> {
    element
        .namespaces()
        .map(|namespace| (namespace.name().unwrap_or(""), namespace.uri()))
        .filter(|(prefix, uri)| *prefix != "xml" && *uri != XML_NAMESPACE)
}

/// The namespace declarations `element`'s start tag writes, read from the source text so that an
/// element pays for its own declarations, not for every namespace in scope. A URI written with a
/// reference or a white space character, which the parser normalizes, is taken from the parser.
fn own_declarations<'a>(element: Node<'a, 'a>, qname: &str, found: &mut Vec<(&'a str, &'a str)>) {
    let text: &'a str = element.document().input_text();
    let mut at = element.range().start + 1 + qname.len();
    let bytes = text.as_bytes();
    loop {
        while bytes.get(at).is_some_and(u8::is_ascii_whitespace) {
            at += 1;
        }
        if matches!(bytes.get(at), None | Some(b'>' | b'/')) {
            return;
        }
        let name_start = at;
        while bytes
            .get(at)
            .is_some_and(|byte| *byte != b'=' && !byte.is_ascii_whitespace())
        {
            at += 1;
        }
        let name = &text[name_start..at];
        while bytes
            .get(at)
            .is_some_and(|byte| *byte == b'=' || byte.is_ascii_whitespace())
        {
            at += 1;
        }
        let Some(quote) = bytes.get(at).copied() else {
            return;
        };
        let value_start = at + 1;
        let Some(length) = text[value_start..].find(char::from(quote)) else {
            return;
        };
        at = value_start + length + 1;
        let prefix = match name.strip_prefix("xmlns") {
            Some("") => "",
            Some(rest) => match rest.strip_prefix(':') {
                Some(prefix) => prefix,
                None => continue,
            },
            None => continue,
        };
        let written = &text[value_start..value_start + length];
        let uri = if written.contains(['&', '\t', '\n']) {
            element
                .lookup_namespace_uri((!prefix.is_empty()).then_some(prefix))
                .unwrap_or_default()
        } else {
            written
        };
        if prefix != "xml" && uri != XML_NAMESPACE {
            found.push((prefix, uri));
        }
    }
}

/// The state of a walk: the namespaces in scope, those rendered, and buffers reused per element.
#[derive(Default)]
struct Walk<'a> {
    scope: Scoped<'a>,
    rendered: Scoped<'a>,
    own: Vec<(&'a str, &'a str)>,
    declare: Vec<(&'a str, &'a str)>,
    /// The prefixes an exclusive start tag has considered, each once: its own and its
    /// attributes' few, and a PrefixList, which only a signed SignedInfo carries.
    seen: Vec<&'a str>,
}

impl<'a> Walk<'a> {
    /// Add `prefix` bound to `uri` to the declarations an element renders, where its nearest
    /// rendered ancestor bound it otherwise.
    fn consider(&mut self, prefix: &'a str, uri: &'a str) {
        let rendered = self.rendered.lookup(prefix).map(|(_, uri)| uri);
        if prefix.is_empty() {
            if rendered.unwrap_or("") != uri {
                self.declare.push(("", uri));
            }
        } else if !uri.is_empty() && rendered != Some(uri) {
            self.declare.push((prefix, uri));
        }
    }

    /// Consider `prefix` as it is bound in scope (the default namespace unbound is empty).
    fn consider_in_scope(&mut self, prefix: &str) {
        let (key, uri) = match self.scope.lookup(prefix) {
            Some(bound) => bound,
            None if prefix.is_empty() => ("", ""),
            None => return,
        };
        if !self.seen.contains(&key) {
            self.seen.push(key);
            self.consider(key, uri);
        }
    }
}

/// Write the start tag of `element`: its rendered namespace declarations, then its attributes.
fn start_tag<'a>(
    out: &mut Vec<u8>,
    element: Node<'a, 'a>,
    apex: bool,
    method: Method<'_>,
    walk: &mut Walk<'a>,
    qname: &'a str,
) {
    walk.own.clear();
    walk.declare.clear();
    walk.seen.clear();
    if apex {
        walk.own.extend(in_scope(element));
    } else {
        own_declarations(element, qname, &mut walk.own);
    }
    walk.scope.open();
    for index in 0..walk.own.len() {
        let (prefix, uri) = walk.own[index];
        walk.scope.push(prefix, uri);
    }
    if method.exclusive {
        walk.consider_in_scope(prefix_of(qname).unwrap_or(""));
        let text = element.document().input_text();
        for attribute in element.attributes() {
            if let Some(prefix) = prefix_of(&text[attribute.range_qname()])
                && prefix != "xml"
            {
                walk.consider_in_scope(prefix);
            }
        }
        for listed in method.prefixes {
            // lxml hands libxml2 only the prefixes its name dictionary holds, which neither
            // `#default` nor an empty token is, so the default namespace is never listed.
            if !listed.is_empty() {
                walk.consider_in_scope(listed);
            }
        }
    } else {
        // An element's binding differs from its parent's only where it declares one itself, and
        // a start tag declares a prefix once, so each is considered once.
        for index in 0..walk.own.len() {
            let (prefix, uri) = walk.own[index];
            walk.consider(prefix, uri);
        }
    }
    walk.declare
        .sort_unstable_by(|left, right| left.0.as_bytes().cmp(right.0.as_bytes()));
    out.push(b'<');
    out.extend_from_slice(qname.as_bytes());
    walk.rendered.open();
    for index in 0..walk.declare.len() {
        let (prefix, uri) = walk.declare[index];
        if prefix.is_empty() {
            out.extend_from_slice(b" xmlns=\"");
        } else {
            out.extend_from_slice(b" xmlns:");
            out.extend_from_slice(prefix.as_bytes());
            out.extend_from_slice(b"=\"");
        }
        push_escaped_attribute(out, uri);
        out.push(b'"');
        walk.rendered.push(prefix, uri);
    }
    let text = element.document().input_text();
    let mut attributes: Vec<(&str, &str, &str, &str)> = element
        .attributes()
        .map(|attribute| {
            (
                attribute.namespace().unwrap_or(""),
                attribute.name(),
                &text[attribute.range_qname()],
                attribute.value(),
            )
        })
        .collect();
    attributes.sort_unstable_by(|left, right| {
        (left.0.as_bytes(), left.1.as_bytes()).cmp(&(right.0.as_bytes(), right.1.as_bytes()))
    });
    for (_, _, qualified, value) in attributes {
        out.push(b' ');
        out.extend_from_slice(qualified.as_bytes());
        out.extend_from_slice(b"=\"");
        push_escaped_attribute(out, value);
        out.push(b'"');
    }
    out.push(b'>');
}

/// Canonicalize `apex` and its subtree into `out`, leaving out `excluded` and its subtree (the
/// enveloped signature).
pub fn canonicalize<'a>(
    apex: Node<'a, 'a>,
    method: Method<'_>,
    excluded: Option<NodeId>,
    out: &mut Vec<u8>,
) {
    let mut walk = Walk::default();
    // (node, entering): an element is visited once to open it and once to close it.
    let mut stack: Vec<(Node<'a, 'a>, bool)> = vec![(apex, true)];
    while let Some((node, entering)) = stack.pop() {
        if Some(node.id()) == excluded {
            continue;
        }
        match node.node_type() {
            NodeType::Element if entering => {
                let qname = element_qname(node);
                start_tag(out, node, node == apex, method, &mut walk, qname);
                stack.push((node, false));
                let mut children: Vec<Node<'a, 'a>> = node.children().collect();
                children.reverse();
                stack.extend(children.into_iter().map(|child| (child, true)));
            }
            NodeType::Element => {
                out.extend_from_slice(b"</");
                out.extend_from_slice(element_qname(node).as_bytes());
                out.push(b'>');
                walk.scope.close();
                walk.rendered.close();
            }
            NodeType::Text => push_escaped_text(out, node.text().unwrap_or_default()),
            NodeType::Comment if method.comments => {
                out.extend_from_slice(b"<!--");
                out.extend_from_slice(node.text().unwrap_or_default().as_bytes());
                out.extend_from_slice(b"-->");
            }
            NodeType::PI => {
                if let Some(pi) = node.pi() {
                    out.extend_from_slice(b"<?");
                    out.extend_from_slice(pi.target.as_bytes());
                    if let Some(value) = pi.value.filter(|value| !value.is_empty()) {
                        out.push(b' ');
                        out.extend_from_slice(value.as_bytes());
                    }
                    out.extend_from_slice(b"?>");
                }
            }
            NodeType::Comment | NodeType::Root => {}
        }
    }
}
