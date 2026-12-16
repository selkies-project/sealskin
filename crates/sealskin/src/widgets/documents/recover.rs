// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A feed read as the Python server reads it, with lxml's recovering parser
//! (`XMLParser(recover=True, resolve_entities=False, load_dtd=False)`), rewritten as well-formed
//! XML that roxmltree reads into the same tree.
//!
//! The bytes are decoded as libxml2 decodes them ([`decoded`]): a byte order mark, else the XML
//! declaration's encoding (Latin-1 by hand, US-ASCII up to its first byte past it, any other
//! label encoding_rs knows), else UTF-8, each byte that is not UTF-8 a U+FFFD.
//!
//! The text is then walked once ([`recovered`]) with libxml2's recoveries: a stray `&` or `<` is
//! dropped, and so is `&name` without its `;`, an invalid character reference, a character XML
//! does not allow, and everything after the root element; an end tag closes the open element
//! whatever it names; a start tag whose attributes break off is an empty element and the rest of
//! it text; whatever is open at the end is closed. A reference to an entity other than XML's own
//! five, declared or not, is kept as lxml keeps it, a node of its own: here an element of
//! [`ENTITY`]'s namespace, bound once on the root, holding the reference's text, which `.text`
//! stops before and `itertext()` reads. The walk is linear in the text (an element's attribute
//! names are kept in a set). Once the document has broken in any of these ways libxml2 drops every
//! later reference to one of the five in text (character references and attribute values keep
//! theirs), and so does this.

use std::collections::HashSet;
use std::fmt::Write as _;

/// The namespace of the element that stands for an entity reference lxml keeps as a node.
pub const ENTITY: &str = "urn:sealskin:entity-reference";
/// The prefix the root element binds [`ENTITY`] to, so the elements standing for references
/// declare nothing of their own (roxmltree gives each element that declares a namespace a copy
/// of every binding in scope).
const PREFIX: &str = "sealskin-entity-reference";
/// The element, of [`PREFIX`], that stands for one named with an unbound prefix ([`INVALID`]).
const INVALID_ELEMENT: &str = "sealskin-entity-reference:invalid";

/// The text of `content` as libxml2 decodes it, and whether a byte did not decode.
pub fn decoded(content: &[u8]) -> (String, bool) {
    if let Some(rest) = content.strip_prefix(b"\xef\xbb\xbf") {
        return utf8(rest);
    }
    for (mark, encoding) in [
        (b"\xff\xfe", encoding_rs::UTF_16LE),
        (b"\xfe\xff", encoding_rs::UTF_16BE),
    ] {
        if let Some(rest) = content.strip_prefix(mark) {
            let (text, broken) = encoding.decode_without_bom_handling(rest);
            return (text.into_owned(), broken);
        }
    }
    let label = declared_encoding(content).map(str::to_ascii_lowercase);
    match label.as_deref() {
        None | Some("utf-8" | "utf8") => utf8(content),
        Some(
            "iso-8859-1" | "iso8859-1" | "iso_8859-1" | "latin1" | "latin-1" | "l1" | "cp819"
            | "ibm819" | "iso-ir-100" | "csisolatin1",
        ) => (
            content.iter().map(|byte| char::from(*byte)).collect(),
            false,
        ),
        Some("us-ascii" | "ascii" | "ansi_x3.4-1968" | "iso646-us" | "us") => {
            let end = content
                .iter()
                .position(|byte| !byte.is_ascii())
                .unwrap_or(content.len());
            let text = String::from_utf8_lossy(&content[..end]).into_owned();
            (text, end < content.len())
        }
        Some(label) => match encoding_rs::Encoding::for_label(label.as_bytes()) {
            Some(encoding) if encoding != encoding_rs::UTF_8 => {
                let (text, broken) = encoding.decode_without_bom_handling(content);
                (text.into_owned(), broken)
            }
            _ => utf8(content),
        },
    }
}

/// UTF-8 with each byte that does not decode a U+FFFD of its own, as libxml2 replaces them.
fn utf8(mut bytes: &[u8]) -> (String, bool) {
    let mut text = String::with_capacity(bytes.len());
    let mut broken = false;
    loop {
        match std::str::from_utf8(bytes) {
            Ok(valid) => {
                text.push_str(valid);
                return (text, broken);
            }
            Err(error) => {
                let (valid, rest) = bytes.split_at(error.valid_up_to());
                text.push_str(std::str::from_utf8(valid).unwrap_or_default());
                text.push('\u{fffd}');
                broken = true;
                bytes = rest.get(1..).unwrap_or_default();
            }
        }
    }
}

/// The `encoding` of an XML declaration at the very start.
fn declared_encoding(content: &[u8]) -> Option<&str> {
    let declaration = content.strip_prefix(b"<?xml")?;
    let end = declaration.windows(2).position(|pair| pair == b"?>")?;
    let declaration = std::str::from_utf8(&declaration[..end]).ok()?;
    let (_, after) = declaration.split_once("encoding")?;
    let after = after.trim_start().strip_prefix('=')?.trim_start();
    let quote = after
        .chars()
        .next()
        .filter(|quote| matches!(quote, '"' | '\''))?;
    let rest = &after[1..];
    rest.find(quote).map(|end| &rest[..end])
}

fn name_start(ch: char) -> bool {
    ch.is_alphabetic() || ch == '_' || ch == ':'
}

fn name_char(ch: char) -> bool {
    name_start(ch) || ch.is_alphanumeric() || matches!(ch, '-' | '.' | '\u{b7}')
}

/// Whether XML 1.0 allows `ch` in a document.
fn allowed(ch: char) -> bool {
    matches!(ch, '\t' | '\n' | '\r' | ' '..='\u{d7ff}' | '\u{e000}'..='\u{fffd}' | '\u{10000}'..)
}

/// `text` from byte `at` on, as long as `keep` holds.
fn take_while(text: &str, at: usize, keep: impl Fn(char) -> bool) -> &str {
    let rest = &text[at..];
    let end = rest.find(|ch: char| !keep(ch)).unwrap_or(rest.len());
    &rest[..end]
}

/// The names a document type declares general entities under.
fn declared_entities(doctype: &str) -> HashSet<&str> {
    doctype
        .split("<!ENTITY")
        .skip(1)
        .filter_map(|declaration| {
            let declaration = declaration.trim_start();
            (!declaration.starts_with('%'))
                .then(|| take_while(declaration, 0, name_char))
                .filter(|name| !name.is_empty())
        })
        .collect()
}

/// The walk over a document, writing what lxml's tree holds as well-formed XML.
struct Walk<'a> {
    text: &'a str,
    at: usize,
    out: String,
    open: Vec<Open<'a>>,
    well_formed: bool,
    entities: HashSet<&'a str>,
}

/// An element the walk has open.
struct Open<'a> {
    /// Its name in the document.
    name: &'a str,
    /// Its name as written: [`INVALID`] for a name lxml keeps and cannot name.
    written: &'a str,
    /// The prefixes it binds.
    prefixes: Vec<&'a str>,
}

/// The local name, in [`ENTITY`]'s namespace, of the element that stands for one whose name has
/// a prefix no namespace is bound to, or is no qualified name: lxml keeps it, and asking its
/// name raises `ValueError`.
pub const INVALID: &str = "invalid";

/// XML's own five entities and the characters they stand for.
fn predefined(name: &str) -> Option<&'static str> {
    match name {
        "amp" => Some("&amp;"),
        "lt" => Some("&lt;"),
        "gt" => Some("&gt;"),
        "apos" => Some("&apos;"),
        "quot" => Some("&quot;"),
        _ => None,
    }
}

/// What a reference at the walk's `&` comes to.
enum Reference<'a> {
    /// A character, written escaped.
    Char(char),
    /// One of the five, written as its reference.
    Predefined(&'static str),
    /// Another entity by name.
    Named(&'a str),
    /// Nothing: libxml2 drops it as an error.
    Dropped,
    /// A character reference to no character, dropped, which also ends an attribute's value.
    Unreadable,
}

impl<'a> Walk<'a> {
    fn rest(&self) -> &'a str {
        &self.text[self.at..]
    }

    fn broken(&mut self) {
        self.well_formed = false;
    }

    /// Read the reference at `&`, past it.
    fn reference(&mut self) -> Reference<'a> {
        let rest = &self.rest()[1..];
        if let Some(number) = rest.strip_prefix('#') {
            let (hex, body) = match number.strip_prefix('x') {
                Some(body) => (true, body),
                None => (false, number),
            };
            let digits = take_while(body, 0, |ch| {
                if hex {
                    ch.is_ascii_hexdigit()
                } else {
                    ch.is_ascii_digit()
                }
            });
            let closed = body[digits.len()..].starts_with(';');
            self.at += 2 + usize::from(hex) + digits.len() + usize::from(closed);
            if digits.is_empty() || !closed {
                self.broken();
                return Reference::Unreadable;
            }
            let value = u32::from_str_radix(digits, if hex { 16 } else { 10 }).unwrap_or(u32::MAX);
            if value > 0x10_ffff {
                self.broken();
                return Reference::Char('\u{fffd}');
            }
            return match char::from_u32(value).filter(|ch| allowed(*ch)) {
                Some(ch) => Reference::Char(ch),
                None => {
                    self.broken();
                    Reference::Unreadable
                }
            };
        }
        let name = take_while(rest, 0, name_char);
        if name.is_empty() || !name.starts_with(name_start) {
            self.at += 1;
            self.broken();
            return Reference::Dropped;
        }
        self.at += 1 + name.len();
        if !self.rest().starts_with(';') {
            self.broken();
            return Reference::Dropped;
        }
        self.at += 1;
        if let Some(written) = predefined(name) {
            return Reference::Predefined(written);
        }
        if !self.entities.contains(name) {
            self.broken();
        }
        Reference::Named(name)
    }

    /// Text up to the next `<` or `&`.
    /// Text up to the next `<` or `&`; libxml2 drops the run before a `]]>` in it and that
    /// sequence's first `]`.
    fn text_run(&mut self) {
        let mut run = take_while(self.text, self.at, |ch| ch != '<' && ch != '&');
        self.at += run.len();
        while let Some(at) = run.find("]]>") {
            self.broken();
            run = &run[at + 1..];
        }
        for ch in run.chars() {
            if !allowed(ch) {
                self.broken();
                continue;
            }
            match ch {
                '>' => self.out.push_str("&gt;"),
                _ => self.out.push(ch),
            }
        }
    }

    /// Whether `prefix` is bound in the open elements or by `own`.
    fn bound(&self, prefix: &str, own: &[&str]) -> bool {
        prefix == "xml"
            || own.contains(&prefix)
            || self.open.iter().any(|open| open.prefixes.contains(&prefix))
    }

    /// The reference at `&` in text, written as lxml keeps it.
    fn text_reference(&mut self) {
        match self.reference() {
            Reference::Char(ch) => escape_into(&mut self.out, ch),
            Reference::Predefined(written) if self.well_formed => self.out.push_str(written),
            Reference::Predefined(_) | Reference::Dropped | Reference::Unreadable => {}
            Reference::Named(name) => {
                let _ = write!(self.out, "<{PREFIX}:e>&amp;{name};</{PREFIX}:e>");
            }
        }
    }

    /// Skip past `end`, writing what came before it with `write`; the rest of the document where
    /// it never comes.
    fn until(&mut self, start: usize, end: &str) -> Option<&'a str> {
        let rest = &self.text[self.at + start..];
        let found = rest.find(end)?;
        self.at += start + found + end.len();
        Some(&rest[..found])
    }

    /// A start tag at `<` followed by a name.
    fn start_tag(&mut self) {
        self.at += 1;
        let name = take_while(self.text, self.at, name_char);
        self.at += name.len();
        let mut attributes: Vec<(&str, String)> = Vec::new();
        let mut named = HashSet::new();
        let ended = loop {
            let spaces = take_while(self.text, self.at, |ch| ch.is_ascii_whitespace());
            self.at += spaces.len();
            let rest = self.rest();
            if rest.starts_with("/>") {
                self.at += 2;
                break Some(true);
            }
            if rest.starts_with('>') {
                self.at += 1;
                break Some(false);
            }
            let attribute = take_while(self.text, self.at, name_char);
            if spaces.is_empty() || attribute.is_empty() || !attribute.starts_with(name_start) {
                break None;
            }
            self.at += attribute.len();
            let spaces = take_while(self.text, self.at, |ch| ch.is_ascii_whitespace());
            self.at += spaces.len();
            if !self.rest().starts_with('=') {
                break None;
            }
            self.at += 1;
            let spaces = take_while(self.text, self.at, |ch| ch.is_ascii_whitespace());
            self.at += spaces.len();
            let Some(quote) = self
                .rest()
                .chars()
                .next()
                .filter(|ch| matches!(ch, '"' | '\''))
            else {
                break None;
            };
            self.at += 1;
            let Some(value) = self.attribute_value(quote) else {
                break None;
            };
            if named.insert(attribute) {
                attributes.push((attribute, value));
            } else {
                self.broken();
            }
        };
        let prefixes: Vec<&'a str> = attributes
            .iter()
            .filter_map(|(attribute, value)| {
                attribute
                    .strip_prefix("xmlns:")
                    .filter(|_| !value.is_empty())
            })
            .collect();
        let qualified = |name: &str| match name.split_once(':') {
            None => true,
            Some((prefix, local)) => {
                !prefix.is_empty()
                    && !local.is_empty()
                    && !local.contains(':')
                    && (prefix == "xmlns" || self.bound(prefix, &prefixes))
            }
        };
        let name_kept = qualified(name) && !name.starts_with("xmlns:");
        attributes.retain(|(attribute, value)| {
            qualified(attribute) && !(attribute.starts_with("xmlns:") && value.is_empty())
        });
        let written = if name_kept { name } else { INVALID_ELEMENT };
        if !name_kept {
            self.broken();
        }
        self.out.push('<');
        self.out.push_str(written);
        if self.open.is_empty() {
            let _ = write!(self.out, " xmlns:{PREFIX}=\"{ENTITY}\"");
        }
        for (attribute, value) in &attributes {
            let _ = write!(self.out, " {attribute}=\"");
            for ch in value.chars() {
                escape_into(&mut self.out, ch);
            }
            self.out.push('"');
        }
        match ended {
            Some(false) => {
                self.out.push('>');
                self.open.push(Open {
                    name,
                    written,
                    prefixes,
                });
            }
            Some(true) => self.out.push_str("/>"),
            None => {
                self.broken();
                self.out.push_str("/>");
            }
        }
    }

    /// An attribute's value up to `quote`, its references resolved; none where it breaks off.
    fn attribute_value(&mut self, quote: char) -> Option<String> {
        let mut value = String::new();
        loop {
            let run = take_while(self.text, self.at, |ch| ch != quote && ch != '&');
            self.at += run.len();
            for ch in run.chars() {
                match ch {
                    '\t' | '\n' => value.push(' '),
                    '<' => {
                        self.broken();
                        value.push(ch);
                    }
                    _ if allowed(ch) => value.push(ch),
                    _ => self.broken(),
                }
            }
            let next = self.rest().chars().next()?;
            if next == quote {
                self.at += 1;
                return Some(value);
            }
            match self.reference() {
                Reference::Char(ch) => value.push(ch),
                Reference::Predefined(written) => value.push_str(match written {
                    "&amp;" => "&",
                    "&lt;" => "<",
                    "&gt;" => ">",
                    "&apos;" => "'",
                    _ => "\"",
                }),
                Reference::Named(_) | Reference::Dropped => {}
                Reference::Unreadable => return None,
            }
        }
    }
}

/// `ch` written into text or an attribute value, so that reading it back gives `ch` itself.
fn escape_into(out: &mut String, ch: char) {
    match ch {
        '&' => out.push_str("&amp;"),
        '<' => out.push_str("&lt;"),
        '>' => out.push_str("&gt;"),
        '"' => out.push_str("&quot;"),
        '\t' => out.push_str("&#9;"),
        '\n' => out.push_str("&#10;"),
        '\r' => out.push_str("&#13;"),
        _ => out.push(ch),
    }
}

/// `text` as the well-formed XML of the tree lxml's recovering parser reads from it; none where
/// libxml2 gives no document (no element, or text or an end tag before the first one).
pub fn recovered(text: &str, broken: bool) -> Option<String> {
    let text = &text.replace("\r\n", "\n").replace('\r', "\n");
    let mut walk = Walk {
        text,
        at: 0,
        out: String::with_capacity(text.len() + 64),
        open: Vec::new(),
        well_formed: !broken,
        entities: HashSet::new(),
    };
    if let Some(after) = text.strip_prefix("<?xml") {
        let (length, clean) = declaration(after);
        walk.at = if length == 0 { 0 } else { 5 + length };
        if !clean {
            walk.broken();
        }
    }
    let mut rooted = false;
    while walk.at < text.len() {
        let rest = walk.rest();
        if rest.starts_with("<?") {
            let Some(body) = walk.until(2, "?>") else {
                walk.broken();
                break;
            };
            // A target that is no name, or is `xml` (a declaration past the start), or runs into
            // its text is an error libxml2 recovers from; such an instruction is left out.
            let target = take_while(body, 0, name_char);
            let rest = &body[target.len()..];
            if target.is_empty()
                || !target.starts_with(name_start)
                || target.eq_ignore_ascii_case("xml")
                || !(rest.is_empty() || rest.starts_with(blank))
            {
                if !rooted && !target.starts_with(name_start) {
                    return None;
                }
                walk.broken();
            } else {
                let _ = write!(walk.out, "<?{body}?>");
            }
        } else if rest.starts_with("<!--") {
            let Some(body) = walk.until(4, "-->") else {
                walk.broken();
                break;
            };
            let body = body.replace("--", "- -");
            let end = if body.ends_with('-') { " " } else { "" };
            let _ = write!(walk.out, "<!--{body}{end}-->");
        } else if rooted && rest.starts_with("<![CDATA[") {
            let Some(body) = walk.until(9, "]]>") else {
                walk.broken();
                break;
            };
            for ch in body.chars().filter(|ch| allowed(*ch)) {
                escape_into(&mut walk.out, ch);
            }
        } else if !rooted && rest.starts_with("<!DOCTYPE") {
            let doctype = doctype_of(rest);
            walk.entities = declared_entities(doctype);
            walk.at += doctype.len();
        } else if rest.starts_with("</") {
            if !rooted {
                return None;
            }
            walk.at += 2;
            let name = take_while(text, walk.at, name_char);
            walk.at += name.len();
            let spaces = take_while(text, walk.at, |ch| ch.is_ascii_whitespace());
            walk.at += spaces.len();
            if walk.rest().starts_with('>') {
                walk.at += 1;
            } else {
                walk.broken();
            }
            let Some(top) = walk.open.pop() else {
                break;
            };
            if top.name != name {
                walk.broken();
            }
            let _ = write!(walk.out, "</{}>", top.written);
            if walk.open.is_empty() {
                break;
            }
        } else if rest.starts_with('<') && rest[1..].starts_with(name_start) {
            rooted = true;
            walk.start_tag();
            if walk.open.is_empty() {
                break;
            }
        } else if !rooted {
            let spaces = take_while(text, walk.at, |ch| ch.is_ascii_whitespace());
            if spaces.is_empty() {
                return None;
            }
            walk.at += spaces.len();
        } else if rest.starts_with('<') {
            walk.broken();
            walk.at += 1;
        } else if rest.starts_with('&') {
            walk.text_reference();
        } else {
            walk.text_run();
        }
    }
    if !rooted {
        return None;
    }
    while let Some(open) = walk.open.pop() {
        let _ = write!(walk.out, "</{}>", open.written);
    }
    Some(walk.out)
}

fn blank(ch: char) -> bool {
    matches!(ch, ' ' | '\t' | '\n' | '\r')
}

/// The XML declaration after its `<?xml`: how much of `after` it takes, up to its `?>` or, where
/// it breaks off, the next `>` from there as libxml2 skips to (none where no blank follows
/// `<?xml`, which makes it a processing instruction), and whether it was well formed.
fn declaration(after: &str) -> (usize, bool) {
    if !after.starts_with(blank) {
        return (0, true);
    }
    let skip = |from: usize| {
        let end = after[from..]
            .find('>')
            .map_or(after.len(), |end| from + end + 1);
        (end, false)
    };
    // One `name="value"` from `at`, its value of the characters `keep` takes: where it ends, or
    // where it breaks off.
    let pair = |at: usize, name: &str, keep: fn(char) -> bool| -> Result<usize, usize> {
        let spaced = after[at..].trim_start_matches(blank);
        let mut cursor = after.len() - spaced.len();
        if cursor == at {
            return Err(at);
        }
        let named = spaced.strip_prefix(name).ok_or(cursor)?;
        let equals = named.trim_start_matches(blank);
        cursor = after.len() - equals.len();
        let value = equals
            .strip_prefix('=')
            .ok_or(cursor)?
            .trim_start_matches(blank);
        cursor = after.len() - value.len();
        let quote = value
            .chars()
            .next()
            .filter(|ch| matches!(ch, '"' | '\''))
            .ok_or(cursor)?;
        cursor += 1;
        let body = take_while(after, cursor, keep);
        cursor += body.len();
        if body.is_empty() || !after[cursor..].starts_with(quote) {
            return Err(cursor);
        }
        Ok(cursor + 1)
    };
    let version: fn(char) -> bool =
        |ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '.' | ':' | '-');
    let label: fn(char) -> bool = |ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '.' | '-');
    let mut at = match pair(0, "version", version) {
        Ok(at) => at,
        Err(at) => return skip(at),
    };
    for name in ["encoding", "standalone"] {
        if after[at..].trim_start_matches(blank).starts_with(name) {
            at = match pair(at, name, label) {
                Ok(at) => at,
                Err(at) => return skip(at),
            };
        }
    }
    let end = after.len() - after[at..].trim_start_matches(blank).len();
    if after[end..].starts_with("?>") {
        (end + 2, true)
    } else {
        skip(end)
    }
}

/// The document type declaration at the start of `rest`, its internal subset included.
fn doctype_of(rest: &str) -> &str {
    let mut depth = 0_u32;
    let mut quote = None;
    for (index, ch) in rest.char_indices() {
        match (quote, ch) {
            (Some(open), _) if ch == open => quote = None,
            (Some(_), _) => {}
            (None, '"' | '\'') => quote = Some(ch),
            (None, '[') => depth += 1,
            (None, ']') => depth = depth.saturating_sub(1),
            (None, '>') if depth == 0 => return &rest[..=index],
            _ => {}
        }
    }
    rest
}
