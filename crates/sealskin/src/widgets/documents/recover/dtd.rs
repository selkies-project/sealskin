// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The document type declaration, as libxml2 2.14 reads it without loading a DTD: its name and
//! external identifier (`xmlParseDocTypeDecl`), then the internal subset
//! (`xmlParseInternalSubset`, `xmlParseMarkupDecl`) with its entity, element, attribute list, and
//! notation declarations, comments, processing instructions, and references to parameter
//! entities, each read up to where libxml2 stops reading it. What the rest of the walk keeps of
//! it: the entities declared and their replacement text; whether the document names an external
//! subset or references a parameter entity, after which an undeclared entity is a warning, not
//! an error; the namespace declarations an attribute list gives an element by default and the
//! attributes it normalizes as tokens; and whether a declaration halted the parser.

use std::collections::HashMap;

use super::{Walk, allowed, name_char, name_start};

/// How deep libxml2 expands entities in entities without `XML_PARSE_HUGE`.
const NESTING: usize = 20;
/// How many inputs libxml2 stacks without `XML_PARSE_HUGE`, the document's own among them.
const CONTENT_NESTING: usize = 39;
/// The expansion past which libxml2 measures amplification (`XML_PARSER_ALLOWED_EXPANSION`).
const ALLOWED_EXPANSION: u64 = 1_000_000;
/// What each expansion costs on top of its size (`XML_ENT_FIXED_COST`).
const FIXED_COST: u64 = 20;
/// The amplification libxml2 allows over the bytes read (`XML_MAX_AMPLIFICATION_DEFAULT`).
const AMPLIFICATION: u64 = 5;

/// A general entity a document type declares.
#[derive(Clone, Default)]
pub(super) struct Entity {
    /// An internal entity's replacement text; none for an external one or a value that never
    /// ended.
    pub(super) value: Option<String>,
    /// Whether it is external.
    pub(super) external: bool,
    /// Whether it is unparsed (`NDATA`).
    pub(super) unparsed: bool,
    /// Whether its text has been parsed as content (`XML_ENT_PARSED`).
    pub(super) parsed: bool,
    /// What its text expands to, in bytes (`expandedSize`), once known.
    expanded: Option<u64>,
}

/// What the document type declaration said, which the rest of the walk reads by.
#[derive(Clone, Default)]
pub(super) struct Declared {
    /// The general entities.
    pub(super) entities: HashMap<String, Entity>,
    /// The parameter entities, with an internal one's replacement text.
    pub(super) parameters: HashMap<String, Option<String>>,
    /// The namespace declarations an attribute list gives each element by default.
    pub(super) namespaces: HashMap<String, Vec<(String, String)>>,
    /// The attributes, by element and name, declared of a type other than CDATA, whose values
    /// libxml2 normalizes.
    pub(super) tokens: HashMap<String, Vec<String>>,
    /// Whether the document names an external subset.
    pub(super) external: bool,
    /// Whether it references a parameter entity.
    pub(super) parameter_referenced: bool,
    /// Whether the XML declaration declares it standalone.
    pub(super) standalone: bool,
    /// What expanding entities has cost (`sizeentcopy`).
    pub(super) amplified: u64,
}

/// How a run of declarations ended.
#[derive(PartialEq, Eq)]
pub(super) enum Subset {
    /// At its `]`, or at the end of a parameter entity's text.
    Done,
    /// At something no declaration starts with, an error that ends the internal subset.
    Stopped,
    /// The parser halted.
    Halted,
}

/// Whether `ch` may stand in a public identifier (`IS_PUBIDCHAR_CH`).
fn pubid(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || " \r\n-'()+,./:=?;!*#@$_%".contains(ch)
}

/// The length of a name at the start of `text` (`xmlParseStringName`), 0 where none starts.
pub(super) fn name_length(text: &str) -> usize {
    if !text.starts_with(name_start) {
        return 0;
    }
    text.find(|ch: char| !name_char(ch)).unwrap_or(text.len())
}

/// The character a reference after `&#` names and the bytes it takes, its `;` included
/// (`xmlParseStringCharRef`); none where it is none or names a character XML does not allow.
pub(super) fn char_reference(text: &str) -> Option<(char, usize)> {
    let (hex, digits) = match text.strip_prefix('x') {
        Some(digits) => (true, digits),
        None => (false, text),
    };
    let count = digits
        .find(|ch: char| {
            !if hex {
                ch.is_ascii_hexdigit()
            } else {
                ch.is_ascii_digit()
            }
        })
        .unwrap_or(digits.len());
    if count == 0 || !digits[count..].starts_with(';') {
        return None;
    }
    let code = u32::from_str_radix(&digits[..count], if hex { 16 } else { 10 }).ok()?;
    let ch = char::from_u32(code).filter(|ch| allowed(*ch))?;
    Some((ch, usize::from(hex) + count + 1))
}

impl<'a> Walk<'a> {
    /// A name at the walk (`xmlParseName`), the walk past it.
    pub(super) fn name(&mut self) -> Option<&'a str> {
        let length = name_length(&self.text[self.at..]);
        let name = &self.text[self.at..self.at + length];
        self.at += length;
        (length > 0).then_some(name)
    }

    /// A name token at the walk (`xmlParseNmtoken`), the walk past it.
    fn nmtoken(&mut self) -> Option<&'a str> {
        let rest = &self.text[self.at..];
        let length = rest.find(|ch: char| !name_char(ch)).unwrap_or(rest.len());
        self.at += length;
        (length > 0).then_some(&rest[..length])
    }

    /// A quoted literal (`xmlParseSystemLiteral`, or `xmlParsePubidLiteral` where `public`):
    /// none where no quote opens it; one that breaks off at a character it may not hold, the
    /// walk left there, is an error but read.
    fn literal(&mut self, public: bool) -> Option<&'a str> {
        let quote = self
            .rest()
            .chars()
            .next()
            .filter(|ch| matches!(ch, '"' | '\''))?;
        self.at += 1;
        let rest = &self.text[self.at..];
        let end = rest
            .find(|ch: char| ch == quote || !if public { pubid(ch) } else { allowed(ch) })
            .unwrap_or(rest.len());
        self.at += end;
        if rest[end..].starts_with(quote) {
            self.at += 1;
        } else {
            self.broken();
        }
        Some(&rest[..end])
    }

    /// An external identifier (`xmlParseExternalID`): whether it gave a public identifier, and
    /// its system literal. Not `strict` (a notation's), a public identifier needs no system
    /// literal after it.
    fn external_id(&mut self, strict: bool) -> (bool, Option<&'a str>) {
        let rest = self.rest();
        let system = rest.starts_with("SYSTEM");
        if !system && !rest.starts_with("PUBLIC") {
            return (false, None);
        }
        self.at += 6;
        if self.skip_blanks() == 0 {
            self.broken();
        }
        let mut public = false;
        if !system {
            public = self.literal(true).is_some();
            if !public {
                self.broken();
            }
            if strict {
                if self.skip_blanks() == 0 {
                    self.broken();
                }
            } else if self.skip_blanks() == 0 || !self.rest().starts_with(['"', '\'']) {
                return (public, None);
            }
        }
        let uri = self.literal(false);
        if uri.is_none() {
            self.broken();
        }
        (public, uri)
    }

    /// The document type declaration at `<!DOCTYPE`, with its internal subset, and the walk
    /// past what libxml2 reads of it; false where the parser halted.
    #[inline(never)]
    pub(super) fn doctype(&mut self) -> bool {
        self.at += 9;
        if self.skip_blanks() == 0 {
            self.broken();
        }
        if self.name().is_none() {
            self.broken();
        }
        self.skip_blanks();
        let (public, uri) = self.external_id(true);
        self.declared.external |= public || uri.is_some();
        self.skip_blanks();
        match self.rest().chars().next() {
            Some('[') => {}
            Some('>') => {
                self.at += 1;
                return true;
            }
            _ => {
                self.broken();
                return true;
            }
        }
        self.at += 1;
        if self.subset(0) == Subset::Halted {
            return false;
        }
        if self.rest().starts_with(']') {
            self.at += 1;
            self.skip_blanks();
        }
        if self.well_formed && !self.rest().starts_with('>') {
            self.broken();
            return true;
        }
        if let Some(ch) = self.rest().chars().next() {
            self.at += ch.len_utf8();
        }
        true
    }

    /// Declarations, references to parameter entities, and blanks, up to the internal subset's
    /// `]`, or the end of a parameter entity's text `depth` deep in them.
    fn subset(&mut self, depth: usize) -> Subset {
        loop {
            self.skip_blanks();
            let rest = self.rest();
            if depth > 0 && rest.is_empty() || depth == 0 && rest.starts_with(']') {
                return Subset::Done;
            }
            if rest.starts_with("<!") || rest.starts_with("<?") {
                if !self.markup_decl() {
                    return Subset::Halted;
                }
            } else if rest.starts_with('%') {
                let ended = self.parameter_reference(depth);
                if ended != Subset::Done {
                    return ended;
                }
            } else {
                self.broken();
                return Subset::Stopped;
            }
        }
    }

    /// A declaration, comment, or processing instruction at `<!` or `<?`
    /// (`xmlParseMarkupDecl`); false where the parser halted.
    fn markup_decl(&mut self) -> bool {
        let bytes = self.rest().as_bytes();
        if bytes.starts_with(b"<?") {
            let mark = self.out.len();
            self.instruction();
            self.out.truncate(mark);
            return true;
        }
        match (bytes.get(2), bytes.get(3)) {
            (Some(b'E'), Some(b'N')) => return self.entity_decl(),
            (Some(b'E'), Some(b'L')) => self.element_decl(),
            (Some(b'A'), _) => self.attlist_decl(),
            (Some(b'N'), _) => self.notation_decl(),
            (Some(b'E'), _) => self.at += 2,
            (Some(b'-'), _) => {
                if bytes.get(3) == Some(&b'-') {
                    self.comment();
                } else {
                    self.at += 2;
                }
            }
            _ => {
                self.broken();
                self.at += 2;
            }
        }
        true
    }

    /// Past `<!` and `keyword` where it follows; false where it does not.
    fn keyword(&mut self, keyword: &str) -> bool {
        self.at += 2;
        if !self.rest().starts_with(keyword) {
            return false;
        }
        self.at += keyword.len();
        true
    }

    /// An entity declaration at `<!EN` (`xmlParseEntityDecl`); false where it never ends,
    /// which halts the parser.
    fn entity_decl(&mut self) -> bool {
        if !self.keyword("ENTITY") {
            return true;
        }
        if self.skip_blanks() == 0 {
            self.broken();
        }
        let parameter = self.rest().starts_with('%');
        if parameter {
            self.at += 1;
            if self.skip_blanks() == 0 {
                self.broken();
            }
        }
        let Some(name) = self.name() else {
            self.broken();
            return true;
        };
        if self.skip_blanks() == 0 {
            self.broken();
        }
        if self.rest().starts_with(['"', '\'']) {
            let value = self.entity_value();
            if parameter {
                if let Some(value) = value {
                    self.declared
                        .parameters
                        .entry(name.to_owned())
                        .or_insert(Some(value));
                }
            } else {
                self.declared
                    .entities
                    .entry(name.to_owned())
                    .or_insert(Entity {
                        value,
                        ..Entity::default()
                    });
            }
        } else {
            let (public, uri) = self.external_id(true);
            if !public && uri.is_none() {
                self.broken();
            }
            let fragment = uri.is_some_and(|uri| uri.contains('#'));
            if fragment {
                self.broken();
            }
            if parameter {
                if uri.is_some() && !fragment {
                    self.declared
                        .parameters
                        .entry(name.to_owned())
                        .or_insert(None);
                }
            } else {
                if !self.rest().starts_with('>') && self.skip_blanks() == 0 {
                    self.broken();
                }
                let unparsed = self.rest().starts_with("NDATA");
                if unparsed {
                    self.at += 5;
                    if self.skip_blanks() == 0 {
                        self.broken();
                    }
                    self.name();
                }
                self.declared
                    .entities
                    .entry(name.to_owned())
                    .or_insert(Entity {
                        external: true,
                        unparsed,
                        ..Entity::default()
                    });
            }
        }
        self.skip_blanks();
        if !self.rest().starts_with('>') {
            self.broken();
            return false;
        }
        self.at += 1;
        true
    }

    /// A quoted entity value (`xmlParseEntityValue`): its replacement text as
    /// `xmlExpandPEsInEntityValue` builds it, character references replaced; none where the
    /// document ends first. A control character is an error and U+FFFD; a character reference
    /// that is none, a `&` that opens no reference, or a reference to a parameter entity ends
    /// the text with an error at the last piece it had added (an undeclared parameter entity is
    /// an error only in a standalone document).
    fn entity_value(&mut self) -> Option<String> {
        let quote = self.rest().chars().next()?;
        self.at += 1;
        let rest = &self.text[self.at..];
        let Some(end) = rest.find([quote, '\0']) else {
            self.broken();
            self.at = self.text.len();
            return None;
        };
        if !rest[end..].starts_with(quote) {
            self.broken();
            self.at += end;
            return None;
        }
        self.at += end + 1;
        let raw = &rest[..end];
        let mut text = String::new();
        let (mut piece, mut at) = (0, 0);
        while let Some(ch) = raw[at..].chars().next() {
            let after = &raw[at + ch.len_utf8()..];
            match ch {
                '&' if after.starts_with('#') => {
                    text.push_str(&raw[piece..at]);
                    let Some((referenced, length)) = char_reference(&after[1..]) else {
                        self.broken();
                        return Some(text);
                    };
                    text.push(referenced);
                    at += 2 + length;
                    piece = at;
                }
                '&' => {
                    let length = name_length(after);
                    if length == 0 || !after[length..].starts_with(';') {
                        self.broken();
                        return Some(text);
                    }
                    at += 2 + length;
                }
                '%' => {
                    text.push_str(&raw[piece..at]);
                    let length = name_length(after);
                    if length == 0 || !after[length..].starts_with(';') {
                        self.broken();
                        return Some(text);
                    }
                    self.declared.parameter_referenced = true;
                    if self.declared.standalone
                        || self.declared.parameters.contains_key(&after[..length])
                    {
                        self.broken();
                    }
                    return Some(text);
                }
                _ if ch.is_ascii() && !allowed(ch) => {
                    self.broken();
                    text.push_str(&raw[piece..at]);
                    text.push('\u{fffd}');
                    at += 1;
                    piece = at;
                }
                _ => at += ch.len_utf8(),
            }
        }
        text.push_str(&raw[piece..]);
        Some(text)
    }

    /// An element declaration at `<!EL` (`xmlParseElementDecl`), read up to where libxml2
    /// stops reading it.
    fn element_decl(&mut self) {
        if !self.keyword("ELEMENT") {
            return;
        }
        if self.skip_blanks() == 0 || self.name().is_none() {
            self.broken();
            return;
        }
        if self.skip_blanks() == 0 {
            self.broken();
        }
        let rest = self.rest();
        if rest.starts_with("EMPTY") {
            self.at += 5;
        } else if rest.starts_with("ANY") {
            self.at += 3;
        } else if rest.starts_with('(') {
            // `xmlParseElementContentDecl`.
            self.at += 1;
            self.skip_blanks();
            if self.rest().starts_with("#PCDATA") {
                self.mixed_content();
            } else {
                self.children_content(1);
            }
            self.skip_blanks();
        } else {
            self.broken();
            return;
        }
        self.skip_blanks();
        if self.rest().starts_with('>') {
            self.at += 1;
        } else {
            self.broken();
        }
    }

    /// Mixed content at `#PCDATA` (`xmlParseElementMixedContentDecl`).
    fn mixed_content(&mut self) {
        self.at += 7;
        self.skip_blanks();
        if self.rest().starts_with(')') {
            self.at += 1;
            if self.rest().starts_with('*') {
                self.at += 1;
            }
            return;
        }
        while self.rest().starts_with('|') {
            self.at += 1;
            self.skip_blanks();
            if self.name().is_none() {
                self.broken();
                return;
            }
            self.skip_blanks();
        }
        if self.rest().starts_with(")*") {
            self.at += 2;
        } else {
            self.broken();
        }
    }

    /// Element content after its `(` (`xmlParseElementChildrenContentDeclPriv`), `depth` deep;
    /// false at an error, which ends every level.
    fn children_content(&mut self, depth: usize) -> bool {
        if depth > super::DEPTH {
            self.broken();
            return false;
        }
        let mut separator = None;
        let mut first = true;
        loop {
            self.skip_blanks();
            if !first {
                match self.rest().chars().next() {
                    Some(')') => break,
                    Some(ch @ (',' | '|')) => {
                        if separator.is_some_and(|known| known != ch) {
                            self.broken();
                            return false;
                        }
                        separator = Some(ch);
                        self.at += 1;
                        self.skip_blanks();
                    }
                    _ => {
                        self.broken();
                        return false;
                    }
                }
            }
            first = false;
            if self.rest().starts_with('(') {
                self.at += 1;
                self.skip_blanks();
                if !self.children_content(depth + 1) {
                    return false;
                }
            } else {
                if self.name().is_none() {
                    self.broken();
                    return false;
                }
                if self.rest().starts_with(['?', '*', '+']) {
                    self.at += 1;
                }
            }
        }
        self.at += 1;
        if self.rest().starts_with(['?', '*', '+']) {
            self.at += 1;
        }
        true
    }

    /// An attribute list declaration at `<!A` (`xmlParseAttributeListDecl`): the namespace
    /// declarations it gives by default and the attributes it types other than CDATA kept. An
    /// error ends the list, past its `>` where it stands there.
    fn attlist_decl(&mut self) {
        if !self.keyword("ATTLIST") {
            return;
        }
        if self.skip_blanks() == 0 {
            self.broken();
        }
        let Some(element) = self.name() else {
            self.broken();
            return;
        };
        self.skip_blanks();
        while !self.rest().is_empty() && !self.rest().starts_with('>') {
            let Some(attribute) = self.name() else {
                self.broken();
                break;
            };
            if self.skip_blanks() == 0 {
                self.broken();
                break;
            }
            let Some(cdata) = self.attribute_type() else {
                break;
            };
            if self.skip_blanks() == 0 {
                self.broken();
                break;
            }
            let Some(value) = self.default_decl() else {
                break;
            };
            if !self.rest().starts_with('>') && self.skip_blanks() == 0 {
                self.broken();
                break;
            }
            if !cdata {
                let tokens = self.declared.tokens.entry(element.to_owned()).or_default();
                if !tokens.iter().any(|known| known == attribute) {
                    tokens.push(attribute.to_owned());
                }
            }
            if let Some(value) = value
                && (attribute == "xmlns" || attribute.starts_with("xmlns:"))
            {
                let namespaces = self
                    .declared
                    .namespaces
                    .entry(element.to_owned())
                    .or_default();
                if !namespaces.iter().any(|(known, _)| known == attribute) {
                    namespaces.push((attribute.to_owned(), value));
                }
            }
        }
        if self.rest().starts_with('>') {
            self.at += 1;
        }
    }

    /// An attribute type (`xmlParseAttributeType`): whether it is CDATA; none at an error.
    fn attribute_type(&mut self) -> Option<bool> {
        for (keyword, cdata) in [
            ("CDATA", true),
            ("IDREFS", false),
            ("IDREF", false),
            ("ID", false),
            ("ENTITY", false),
            ("ENTITIES", false),
            ("NMTOKENS", false),
            ("NMTOKEN", false),
        ] {
            if self.rest().starts_with(keyword) {
                // `ENTITIES` is read past `ENTITY` only as libxml2 orders its checks.
                if keyword == "ENTITY" && self.rest().starts_with("ENTITIES") {
                    continue;
                }
                self.at += keyword.len();
                return Some(cdata);
            }
        }
        let notation = self.rest().starts_with("NOTATION");
        if notation {
            self.at += 8;
            if self.skip_blanks() == 0 {
                self.broken();
                return None;
            }
        }
        // `xmlParseNotationType`, `xmlParseEnumerationType`.
        if !self.rest().starts_with('(') {
            self.broken();
            return None;
        }
        loop {
            self.at += 1;
            self.skip_blanks();
            let token = if notation {
                self.name()
            } else {
                self.nmtoken()
            };
            if token.is_none() {
                self.broken();
                return None;
            }
            self.skip_blanks();
            if !self.rest().starts_with('|') {
                break;
            }
        }
        if !self.rest().starts_with(')') {
            self.broken();
            return None;
        }
        self.at += 1;
        Some(false)
    }

    /// A default declaration (`xmlParseDefaultDecl`): the default value where it gives one;
    /// none at an error.
    fn default_decl(&mut self) -> Option<Option<String>> {
        self.refresh();
        let rest = self.rest();
        if rest.starts_with("#REQUIRED") {
            self.at += 9;
            return Some(None);
        }
        if rest.starts_with("#IMPLIED") {
            self.at += 8;
            return Some(None);
        }
        if rest.starts_with("#FIXED") {
            self.at += 6;
            if self.skip_blanks() == 0 {
                self.broken();
            }
        }
        let quote = self
            .rest()
            .chars()
            .next()
            .filter(|ch| matches!(ch, '"' | '\''));
        let Some(quote) = quote else {
            self.broken();
            return None;
        };
        self.at += 1;
        let value = self.attribute_value(quote, false);
        if value.is_none() {
            self.broken();
        }
        value.map(Some)
    }

    /// A notation declaration at `<!N` (`xmlParseNotationDecl`).
    fn notation_decl(&mut self) {
        if !self.keyword("NOTATION") {
            return;
        }
        if self.skip_blanks() == 0 || self.name().is_none() || self.skip_blanks() == 0 {
            self.broken();
            return;
        }
        self.external_id(false);
        self.skip_blanks();
        if self.rest().starts_with('>') {
            self.at += 1;
        } else {
            self.broken();
        }
    }

    /// A reference to a parameter entity at `%` (`xmlParsePEReference`): an internal one's
    /// text read as declarations in turn.
    fn parameter_reference(&mut self, depth: usize) -> Subset {
        self.at += 1;
        let Some(name) = self.name() else {
            self.broken();
            return Subset::Done;
        };
        if !self.rest().starts_with(';') {
            self.broken();
            return Subset::Done;
        }
        self.at += 1;
        self.declared.parameter_referenced = true;
        let value = match self.declared.parameters.get(name) {
            None => {
                if self.declared.standalone {
                    self.broken();
                }
                return Subset::Done;
            }
            Some(None) => return Subset::Done,
            Some(Some(value)) => value.clone(),
        };
        if depth >= NESTING || self.expanding.iter().any(|known| known == name) {
            self.broken();
            return Subset::Halted;
        }
        let mut inner = Walk::nested(self, &value);
        inner.expanding.push(name.to_owned());
        let ended = inner.subset(depth + 1);
        self.well_formed = inner.well_formed;
        self.halted |= inner.halted;
        self.declared = std::mem::take(&mut inner.declared);
        if ended == Subset::Halted || !self.afford_size(value.len()) {
            return Subset::Halted;
        }
        ended
    }

    /// What a reference to the entity `name` costs (`xmlParserEntityCheck`): false where it takes
    /// the expansion past five times the bytes read and over a million, which halts the parser.
    /// Within an entity's own text, where its cost is counted, always true.
    #[inline(never)]
    pub(super) fn afford(&mut self, name: &str) -> bool {
        if !self.expanding.is_empty() {
            return true;
        }
        let size = self.expanded_size(name, 0);
        self.afford_size(size)
    }

    /// [`Walk::afford`] for an expansion of `size` bytes.
    fn afford_size(&mut self, size: usize) -> bool {
        let size = u64::try_from(size).unwrap_or(u64::MAX);
        self.declared.amplified = self
            .declared
            .amplified
            .saturating_add(size)
            .saturating_add(FIXED_COST);
        let read = u64::try_from(self.base + self.at).unwrap_or(u64::MAX);
        if self.declared.amplified > ALLOWED_EXPANSION
            && self.declared.amplified / AMPLIFICATION > read
        {
            self.broken();
            self.halted = true;
            return false;
        }
        true
    }

    /// What the text of `name` expands to, in bytes, the entities it references in turn
    /// expanded, each at a fixed cost.
    fn expanded_size(&mut self, name: &str, depth: usize) -> usize {
        let Some(entity) = self.declared.entities.get(name) else {
            return 0;
        };
        if let Some(known) = entity.expanded {
            return usize::try_from(known).unwrap_or(usize::MAX);
        }
        let Some(value) = entity.value.clone() else {
            return 0;
        };
        let mut size = value.len();
        if depth < NESTING {
            let mut rest = value.as_str();
            while let Some(at) = rest.find('&') {
                rest = &rest[at + 1..];
                let length = name_length(rest);
                if length > 0 && rest[length..].starts_with(';') {
                    let inner = self.expanded_size(&rest[..length], depth + 1);
                    size = size.saturating_add(inner).saturating_add(20);
                }
            }
        }
        if let Some(entity) = self.declared.entities.get_mut(name) {
            entity.expanded = Some(u64::try_from(size).unwrap_or(u64::MAX));
        }
        size
    }

    /// The text of the internal entity `name`, at its first reference, parsed as content
    /// (`xmlCtxtParseEntity`): markup in it that does not balance or is broken breaks the
    /// document, and a loop or nesting past libxml2's limit halts the parser.
    #[inline(never)]
    pub(super) fn entity_content(&mut self, name: &str) {
        let Some(value) = self
            .declared
            .entities
            .get_mut(name)
            .filter(|entity| !entity.parsed)
            .and_then(|entity| {
                entity.parsed = true;
                entity.value.clone()
            })
        else {
            return;
        };
        if self.expanding.len() >= CONTENT_NESTING
            || self.expanding.iter().any(|known| known == name)
        {
            self.broken();
            self.halted = true;
            return;
        }
        let mut inner = Walk::nested(self, &value);
        inner.expanding.push(name.to_owned());
        inner.well_formed = true;
        inner.content();
        if !inner.well_formed {
            self.broken();
        }
        self.halted |= inner.halted;
        self.declared = std::mem::take(&mut inner.declared);
    }
}
