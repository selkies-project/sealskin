// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A feed read as the Python server reads it, with lxml's recovering parser
//! (`XMLParser(recover=True, resolve_entities=False, load_dtd=False)`), rewritten as well-formed
//! XML that roxmltree reads into the same tree.
//!
//! The bytes are decoded as libxml2 decodes them ([`decoded`]): a byte order mark, else the
//! encoding the XML declaration names (Latin-1 by hand, US-ASCII up to its first byte past it,
//! any other label encoding_rs knows; a label neither knows is an error, read as UTF-8), else
//! UTF-8, each byte that is not UTF-8 a U+FFFD.
//!
//! The text is then walked once ([`recovered`]) as libxml2 2.14's parser walks it, with its
//! recoveries: the XML declaration and processing instructions read as `xmlParseXMLDecl` and
//! `xmlParsePI` read them; a stray `&` or `<` is dropped, and so is `&name` without its `;`, a
//! character reference to 0, a character XML does not allow in text, and everything after the root
//! element; `]]>` in text drops the ASCII run before it and its first `]` (a run after a character
//! past ASCII keeps it, and a run is cut where libxml2's reading of its input in blocks of 4,000
//! bytes left it); a comment over ASCII takes its hyphens two at a time, so that `--->` ends none;
//! a comment, section, or instruction that meets a character XML does not allow is dropped there
//! and the rest read on; an end tag closes the open element whatever it names; an attribute without
//! its value is dropped, and a start tag whose attributes then break off is an empty element and
//! the rest of it text; whatever is open at the end is closed, and the document ends where a 257th
//! element would open. The document type declaration is read as libxml2 reads it without loading a
//! DTD (`dtd`): what it declares decides whether an undeclared entity breaks the document, an
//! internal entity's text is parsed at its first reference, an attribute value reads an entity's
//! text in, an attribute list's namespace defaults and token types apply, and an expansion past
//! libxml2's amplification limit ends the document. A reference to an entity other than XML's own
//! five is kept as lxml keeps it, a node of its own: here an element of [`ENTITY`]'s namespace,
//! bound once on the root, holding the reference's text, which `.text` stops before and
//! `itertext()` reads. A character libxml2 keeps where XML does not allow it (a control character
//! an attribute holds is a U+FFFD, one a character reference names is itself, a surrogate included)
//! is written behind [`ESCAPE`], which [`unmasked`] reads back. The walk is linear in the text and
//! in what entities expand to, which libxml2 bounds (an element's attribute names are kept in a
//! set). Once the document has broken in any of these ways libxml2 drops every later reference to
//! one of the five in text, and to a declared entity (character references and attribute values
//! keep theirs), and so does this.

use std::borrow::Cow;
use std::collections::HashSet;
use std::fmt::Write as _;

mod dtd;

/// The namespace of the element that stands for an entity reference lxml keeps as a node.
pub const ENTITY: &str = "urn:sealskin:entity-reference";
/// The prefix the root element binds [`ENTITY`] to, so the elements standing for references
/// declare nothing of their own (roxmltree gives each element that declares a namespace a copy
/// of every binding in scope).
const PREFIX: &str = "sealskin-entity-reference";
/// The element, of [`PREFIX`], that stands for one named with an unbound prefix ([`INVALID`]).
const INVALID_ELEMENT: &str = "sealskin-entity-reference:invalid";
/// The target a processing instruction named `xml` in any case is written under, which XML
/// reserves and libxml2 keeps.
const RESERVED_TARGET: &str = "sealskin-reserved-xml";
/// The most elements libxml2 holds open without `XML_PARSE_HUGE`.
const DEPTH: usize = 256;
/// An attribute's value, written escaped, normalized as an attribute declared of a type other
/// than CDATA is (`xmlAttrNormalizeSpace`): spaces at either end dropped and runs of them made
/// one, but within the text of the entities at `expanded`, which lxml reads in afterwards.
fn normalized(value: &str, expanded: &[(usize, usize)]) -> String {
    let mut out = String::with_capacity(value.len());
    let (mut started, mut space) = (false, false);
    let mut entities = expanded.iter().peekable();
    let mut at = 0;
    while at <= value.len() {
        // A reference counts as text, however little its entity's text is.
        if let Some((start, end)) = entities.next_if(|(start, _)| *start == at) {
            out.push_str(&value[*start..*end]);
            (started, space) = (true, false);
            at = *end;
            continue;
        }
        let Some(ch) = value[at..].chars().next() else {
            break;
        };
        at += ch.len_utf8();
        if ch != ' ' {
            out.push(ch);
            (started, space) = (true, false);
        } else if started && !space {
            out.push(' ');
            space = true;
        }
    }
    if space {
        out.pop();
    }
    out
}

/// The character that opens an escape in the rewritten text: followed by a character of plane 16
/// it is that character, followed by U+F0000 plus a code point it is that code point, one XML
/// does not allow.
pub const ESCAPE: char = '\u{10fffd}';

/// The bytes libxml2 reads its input in at a time.
const BLOCK: usize = 4000;
/// How near the end of what it has read libxml2 lets the parser come before it reads the next
/// block (`INPUT_CHUNK`, which `GROW` checks).
const LOOKAHEAD: usize = 250;

/// A document as libxml2 decodes it.
pub struct Decoded {
    /// The text.
    pub text: String,
    /// Whether decoding raised an error.
    pub broken: bool,
    /// Where in the text each block of [`BLOCK`] bytes of the input ends but the last.
    pub blocks: Vec<usize>,
}

/// The text of `content` as libxml2 decodes it.
#[must_use]
pub fn decoded(content: &[u8]) -> Decoded {
    if content.starts_with(b"\xef\xbb\xbf") {
        return utf8(content, 3);
    }
    for (mark, encoding) in [
        (b"\xff\xfe", encoding_rs::UTF_16LE),
        (b"\xfe\xff", encoding_rs::UTF_16BE),
    ] {
        if content.starts_with(mark) {
            return switched(streamed(encoding, content, 2), 0);
        }
    }
    let declared = declaration_at_start(content).and_then(|declaration| declaration.encoding);
    // libxml2 takes up the declared encoding just past the name's closing quote.
    let at = declared.map_or(0, |name| {
        name.as_ptr() as usize - content.as_ptr() as usize + name.len() + 1
    });
    let label = declared.map(|label| String::from_utf8_lossy(label).to_ascii_lowercase());
    let decoded = match label.as_deref() {
        None | Some("utf-8" | "utf8") => utf8(content, 0),
        Some(
            "iso-8859-1" | "iso8859-1" | "iso_8859-1" | "latin1" | "latin-1" | "l1" | "cp819"
            | "ibm819" | "iso-ir-100" | "csisolatin1",
        ) => {
            let mut text = String::with_capacity(content.len());
            let mut blocks = Vec::new();
            for (index, byte) in content.iter().enumerate() {
                if index > 0 && index.is_multiple_of(BLOCK) {
                    blocks.push(text.len());
                }
                text.push(char::from(*byte));
            }
            Decoded {
                text,
                broken: false,
                blocks,
            }
        }
        Some("us-ascii" | "ascii" | "ansi_x3.4-1968" | "iso646-us" | "us") => {
            let end = content
                .iter()
                .position(|byte| !byte.is_ascii())
                .unwrap_or(content.len());
            Decoded {
                text: String::from_utf8_lossy(&content[..end]).into_owned(),
                broken: end < content.len(),
                blocks: (BLOCK..end).step_by(BLOCK).collect(),
            }
        }
        Some(label) => match encoding_rs::Encoding::for_label(label.as_bytes()) {
            Some(encoding) if encoding != encoding_rs::UTF_8 => streamed(encoding, content, 0),
            Some(_) => return utf8(content, 0),
            None => {
                return Decoded {
                    broken: true,
                    ..utf8(content, 0)
                };
            }
        },
    };
    // The declaration is ASCII, so `at` is where it stands in the text too.
    switched(decoded, at)
}

/// `decoded` as libxml2 reads it once it takes up an encoding at `at` in the text: the first
/// block it converts then ends no more than [`BLOCK`] bytes of text on, at a whole character.
fn switched(mut decoded: Decoded, at: usize) -> Decoded {
    if let Some(first) = decoded.blocks.first_mut() {
        let mut end = (*first).min(at + BLOCK);
        while !decoded.text.is_char_boundary(end) {
            end -= 1;
        }
        *first = end;
    }
    decoded
}

/// UTF-8 from byte `skip` on, each byte that does not decode a U+FFFD of its own, as libxml2
/// replaces them.
fn utf8(content: &[u8], skip: usize) -> Decoded {
    let mut bytes = &content[skip..];
    let mut read = skip;
    let mut text = String::with_capacity(bytes.len());
    let mut blocks = Vec::new();
    let mut next = BLOCK;
    let mut broken = false;
    loop {
        let (valid, rest) = match std::str::from_utf8(bytes) {
            Ok(valid) => (valid, None),
            Err(error) => {
                let (valid, rest) = bytes.split_at(error.valid_up_to());
                (std::str::from_utf8(valid).unwrap_or_default(), Some(rest))
            }
        };
        while next <= read + valid.len() && next < content.len() {
            blocks.push(text.len() + next - read);
            next += BLOCK;
        }
        text.push_str(valid);
        read += valid.len();
        let Some(rest) = rest else {
            return Decoded {
                text,
                broken,
                blocks,
            };
        };
        text.push('\u{fffd}');
        broken = true;
        read += 1;
        if next == read && next < content.len() {
            blocks.push(text.len());
            next += BLOCK;
        }
        bytes = rest.get(1..).unwrap_or_default();
    }
}

/// `content` from byte `skip` on in `encoding`, decoded a block at a time.
fn streamed(encoding: &'static encoding_rs::Encoding, content: &[u8], skip: usize) -> Decoded {
    let mut decoder = encoding.new_decoder_without_bom_handling();
    let mut text = String::with_capacity(content.len() * 2);
    let mut blocks = Vec::new();
    let mut broken = false;
    let mut from = skip;
    while from < content.len() {
        let to = ((from / BLOCK + 1) * BLOCK).min(content.len());
        let last = to == content.len();
        let mut piece = &content[from..to];
        loop {
            let (result, read, replaced) = decoder.decode_to_string(piece, &mut text, last);
            broken |= replaced;
            piece = &piece[read..];
            if result == encoding_rs::CoderResult::InputEmpty {
                break;
            }
            text.reserve(
                decoder
                    .max_utf8_buffer_length(piece.len())
                    .unwrap_or(BLOCK)
                    .max(16),
            );
        }
        if !last {
            blocks.push(text.len());
        }
        from = to;
    }
    Decoded {
        text,
        broken,
        blocks,
    }
}

/// What `xmlParseXMLDecl` reads of the declaration at the start of a document.
struct Declaration<'a> {
    /// Where the parse ends.
    end: usize,
    /// Whether it raised no error.
    clean: bool,
    /// The encoding name it read, quoted as it should be.
    encoding: Option<&'a [u8]>,
    /// Whether it declared the document standalone.
    standalone: bool,
}

/// XML's blanks.
fn blank(ch: char) -> bool {
    matches!(ch, ' ' | '\t' | '\n' | '\r')
}

/// The XML declaration at the start of `text` as `xmlParseXMLDecl` reads it, where `<?xml` and
/// a blank open the text.
fn declaration_at_start(text: &[u8]) -> Option<Declaration<'_>> {
    if !(text.starts_with(b"<?xml") && text.get(5).is_some_and(|byte| blank(char::from(*byte)))) {
        return None;
    }
    let byte = |at: usize| text.get(at).copied().unwrap_or(0);
    let skip_blanks = |at: &mut usize| {
        let start = *at;
        while blank(char::from(byte(*at))) {
            *at += 1;
        }
        *at - start
    };
    let rest = |at: usize| text.get(at..).unwrap_or_default();
    let mut at = 5;
    let mut clean = true;
    skip_blanks(&mut at);
    // `xmlParseVersionInfo` and `xmlParseVersionNum`: a digit, a dot, digits.
    let mut version = None;
    if rest(at).starts_with(b"version") {
        at += 7;
        skip_blanks(&mut at);
        if byte(at) == b'=' {
            at += 1;
            skip_blanks(&mut at);
            let quote = byte(at);
            if matches!(quote, b'"' | b'\'') {
                at += 1;
                let start = at;
                if byte(at).is_ascii_digit() {
                    at += 1;
                    if byte(at) == b'.' {
                        at += 1;
                        while byte(at).is_ascii_digit() {
                            at += 1;
                        }
                        version = Some(&text[start..at]);
                    }
                }
                if byte(at) == quote {
                    at += 1;
                } else {
                    clean = false;
                }
            } else {
                clean = false;
            }
        } else {
            clean = false;
        }
    }
    match version {
        Some(version) if version == b"1.0" || version.starts_with(b"1.") => {}
        _ => clean = false,
    }
    let mut standalone = false;
    let end = |at: usize, clean: bool, encoding, standalone| {
        Some(Declaration {
            end: at,
            clean,
            encoding,
            standalone,
        })
    };
    if !blank(char::from(byte(at))) {
        if rest(at).starts_with(b"?>") {
            return end(at + 2, clean, None, false);
        }
        clean = false;
    }
    // `xmlParseEncodingDecl` and `xmlParseEncName`: a letter, then letters, digits, `.`, `_`, `-`.
    skip_blanks(&mut at);
    let mut encoding = None;
    if rest(at).starts_with(b"encoding") {
        at += 8;
        skip_blanks(&mut at);
        if byte(at) == b'=' {
            at += 1;
            skip_blanks(&mut at);
            let quote = byte(at);
            if matches!(quote, b'"' | b'\'') {
                at += 1;
                let start = at;
                if byte(at).is_ascii_alphabetic() {
                    while byte(at).is_ascii_alphanumeric() || matches!(byte(at), b'.' | b'_' | b'-')
                    {
                        at += 1;
                    }
                } else {
                    clean = false;
                }
                if byte(at) == quote {
                    if at > start {
                        encoding = Some(&text[start..at]);
                    }
                    at += 1;
                } else {
                    clean = false;
                }
            } else {
                clean = false;
            }
        } else {
            clean = false;
        }
    }
    // An encoding libxml2 does not know is an error, after which it checks no blank.
    if encoding.is_some_and(known_encoding) {
        if !blank(char::from(byte(at))) {
            if rest(at).starts_with(b"?>") {
                return end(at + 2, clean, encoding, false);
            }
            clean = false;
        }
    } else if encoding.is_some() {
        clean = false;
    }
    // `xmlParseSDDecl`.
    skip_blanks(&mut at);
    if rest(at).starts_with(b"standalone") {
        at += 10;
        skip_blanks(&mut at);
        if byte(at) == b'=' {
            at += 1;
            skip_blanks(&mut at);
            let quote = byte(at);
            if matches!(quote, b'"' | b'\'') {
                at += 1;
                if rest(at).starts_with(b"no") {
                    at += 2;
                } else if rest(at).starts_with(b"yes") {
                    at += 3;
                    standalone = true;
                } else {
                    clean = false;
                }
                if byte(at) == quote {
                    at += 1;
                } else {
                    clean = false;
                }
            } else {
                clean = false;
            }
        } else {
            clean = false;
        }
    }
    skip_blanks(&mut at);
    if rest(at).starts_with(b"?>") {
        return end(at + 2, clean, encoding, standalone);
    }
    if byte(at) == b'>' {
        return end(at + 1, false, encoding, standalone);
    }
    let after = rest(at)
        .iter()
        .position(|byte| *byte == b'>')
        .map_or(text.len(), |found| at + found + 1);
    end(after, false, encoding, standalone)
}

/// Whether libxml2 decodes the encoding a declaration names.
fn known_encoding(label: &[u8]) -> bool {
    let label = String::from_utf8_lossy(label).to_ascii_lowercase();
    matches!(
        label.as_str(),
        "utf-8"
            | "utf8"
            | "iso-8859-1"
            | "iso8859-1"
            | "iso_8859-1"
            | "latin1"
            | "latin-1"
            | "l1"
            | "cp819"
            | "ibm819"
            | "iso-ir-100"
            | "csisolatin1"
            | "us-ascii"
            | "ascii"
            | "ansi_x3.4-1968"
            | "iso646-us"
            | "us"
    ) || encoding_rs::Encoding::for_label(label.as_bytes()).is_some()
}

/// What each ASCII character may be in a name: 1 its start, 2 within it.
const ASCII_NAME: [u8; 128] = {
    let mut table = [0; 128];
    let mut ch = 0;
    while ch < 128 {
        let byte = ch as u8;
        table[ch] = if byte.is_ascii_alphabetic() || byte == b'_' || byte == b':' {
            3
        } else if byte.is_ascii_digit() || byte == b'-' || byte == b'.' {
            2
        } else {
            0
        };
        ch += 1;
    }
    table
};

/// Whether `ch` may start a name (XML 1.0 fifth edition, as libxml2 reads it).
#[inline]
fn name_start(ch: char) -> bool {
    match ASCII_NAME.get(ch as usize) {
        Some(kind) => kind & 1 != 0,
        None => wide_name_start(ch),
    }
}

/// [`name_start`] past ASCII.
#[inline(never)]
fn wide_name_start(ch: char) -> bool {
    matches!(ch,
        '\u{c0}'..='\u{d6}' | '\u{d8}'..='\u{f6}' | '\u{f8}'..='\u{2ff}' | '\u{370}'..='\u{37d}'
        | '\u{37f}'..='\u{1fff}' | '\u{200c}'..='\u{200d}' | '\u{2070}'..='\u{218f}'
        | '\u{2c00}'..='\u{2fef}' | '\u{3001}'..='\u{d7ff}' | '\u{f900}'..='\u{fdcf}'
        | '\u{fdf0}'..='\u{fffd}' | '\u{10000}'..='\u{effff}')
}

/// Whether `ch` may stand in a name.
#[inline]
fn name_char(ch: char) -> bool {
    match ASCII_NAME.get(ch as usize) {
        Some(kind) => *kind != 0,
        None => {
            wide_name_start(ch)
                || matches!(ch, '\u{b7}' | '\u{300}'..='\u{36f}' | '\u{203f}'..='\u{2040}')
        }
    }
}

/// Whether `name` is a name without a colon, as `xmlParseNCName` reads one; a qualified name
/// whose parts are not is read whole, without a prefix (`Failed to parse QName`).
fn ncname(name: &str) -> bool {
    name.starts_with(|ch: char| name_start(ch) && ch != ':') && !name.contains(':')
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

/// Where in `text` from `at` the first character XML does not allow stands, if before `end`.
fn first_disallowed(text: &str, end: usize) -> Option<usize> {
    text[..end].find(|ch: char| !allowed(ch))
}

/// `text` with what [`ESCAPE`] stands for read back; none where it stands for a surrogate,
/// which lxml cannot make a string of (`UnicodeDecodeError`).
#[must_use]
pub fn unmasked(text: &str) -> Option<Cow<'_, str>> {
    if !text.contains(ESCAPE) {
        return Some(Cow::Borrowed(text));
    }
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(ch) = chars.next() {
        if ch != ESCAPE {
            out.push(ch);
            continue;
        }
        let escaped = chars.next()?;
        if escaped >= '\u{100000}' {
            out.push(escaped);
        } else {
            out.push(char::from_u32(u32::from(escaped).checked_sub(0xf_0000)?)?);
        }
    }
    Some(Cow::Owned(out))
}

/// Whether lxml takes `text` for a name's part: no character [`ESCAPE`] stands for, which
/// `etree.QName` refuses (`ValueError`, or `UnicodeDecodeError` for a surrogate).
#[must_use]
pub fn compatible(text: &str) -> bool {
    let mut chars = text.chars();
    while let Some(ch) = chars.next() {
        if ch == ESCAPE && chars.next().is_none_or(|escaped| escaped < '\u{100000}') {
            return false;
        }
    }
    true
}

/// The walk over a document, writing what lxml's tree holds as well-formed XML.
struct Walk<'a> {
    text: &'a str,
    at: usize,
    out: String,
    open: Vec<Open<'a>>,
    well_formed: bool,
    /// What the document type declaration declared.
    declared: dtd::Declared,
    /// The entities whose text the walk is reading, outermost first; none for the document.
    expanding: Vec<String>,
    /// Whether libxml2 halted.
    halted: bool,
    /// Whether no entity is declared, and whether a reference to an undeclared one is an
    /// error: what [`dtd::Declared`] says, kept at hand for every reference.
    plain: bool,
    undeclared_fatal: bool,
    /// How many bytes of the document were read before this text, where it is an entity's.
    base: usize,
    /// [`Decoded::blocks`].
    blocks: &'a [usize],
}

/// An element the walk has open.
struct Open<'a> {
    /// Its name in the document.
    name: &'a str,
    /// Its name as written: [`INVALID`] for a name lxml keeps and cannot name.
    written: &'a str,
    /// The prefixes it binds.
    prefixes: Vec<Cow<'a, str>>,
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
    /// A code point, as `xmlParseCharRef` returns it: XML may not allow it.
    Char(u32),
    /// One of the five, written as its reference.
    Predefined(&'static str),
    /// Another entity by name.
    Named(&'a str),
    /// Nothing: libxml2 drops it as an error.
    Dropped,
    /// A character reference to 0, dropped, which also ends an attribute's value.
    Unreadable,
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
        _ if ch >= '\u{100000}' => {
            out.push(ESCAPE);
            out.push(ch);
        }
        _ => out.push(ch),
    }
}

/// A code point a character reference names, written into text or an attribute value: itself
/// where XML allows it, else behind [`ESCAPE`].
fn code_point_into(out: &mut String, value: u32) {
    match char::from_u32(value).filter(|ch| allowed(*ch)) {
        Some(ch) => escape_into(out, ch),
        None => {
            out.push(ESCAPE);
            out.push(char::from_u32(0xf_0000 + value).unwrap_or('\u{fffd}'));
        }
    }
}

impl<'a> Walk<'a> {
    fn rest(&self) -> &'a str {
        &self.text[self.at..]
    }

    fn broken(&mut self) {
        self.well_formed = false;
    }

    /// Where the text libxml2 has read ends once `GROW` has checked it at `at`: the first block
    /// end at least [`LOOKAHEAD`] bytes on; none where the input ends first.
    fn read_to(&self, at: usize) -> Option<usize> {
        let index = self.blocks.partition_point(|end| *end < at + LOOKAHEAD);
        self.blocks.get(index).copied()
    }

    /// Skip XML blanks; how many.
    fn skip_blanks(&mut self) -> usize {
        let blanks = take_while(self.text, self.at, blank).len();
        self.at += blanks;
        blanks
    }

    /// Read the reference at `&`, past it, as `xmlParseCharRef` and `xmlParseEntityRef` read it.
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
                return Reference::Char(0xfffd);
            }
            if value == 0 {
                self.broken();
                return Reference::Unreadable;
            }
            if !char::from_u32(value).is_some_and(allowed) {
                self.broken();
            }
            return Reference::Char(value);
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
        // `xmlHandleUndeclaredEntity`: an error in a standalone document or one without an
        // external subset or references to parameter entities, else a warning; a reference to
        // an unparsed entity is an error.
        if self.plain {
            if self.undeclared_fatal {
                self.broken();
            }
        } else {
            self.check_declared(name);
        }
        Reference::Named(name)
    }

    /// [`Walk::plain`] and [`Walk::undeclared_fatal`] from what is declared now.
    fn refresh(&mut self) {
        self.plain = self.declared.entities.is_empty();
        self.undeclared_fatal = self.declared.standalone
            || !self.declared.external && !self.declared.parameter_referenced;
    }

    /// [`Walk::reference`]'s check of `name` against the entities declared.
    #[inline(never)]
    fn check_declared(&mut self, name: &str) {
        match self.declared.entities.get(name) {
            None if self.declared.standalone
                || !self.declared.external && !self.declared.parameter_referenced =>
            {
                self.broken();
            }
            Some(entity) if entity.unparsed => self.broken(),
            _ => {}
        }
    }

    /// Text up to the next `<` or `&`, as `xmlParseCharDataInternal` reads it: an ASCII run
    /// first, where `]]>` drops what the run gathered since it began, met a carriage return, or
    /// reached the end of what libxml2 had read, and the first `]`, and a new run begins (a `]]>`
    /// that runs past that end goes unseen); past a character beyond ASCII or a lone carriage
    /// return, the rest kept whole (`xmlParseCharDataComplex`). A character XML does not allow is
    /// dropped and a new run begins after it; a carriage return before a line feed is dropped and
    /// another one is a line feed.
    #[inline(always)]
    fn text_run(&mut self) {
        let mut pending = self.out.len();
        let mut complex = false;
        let mut read_to = self.read_to(self.at);
        while let Some(ch) = self.rest().chars().next() {
            if !complex && read_to == Some(self.at) {
                pending = self.out.len();
                read_to = self.read_to(self.at);
            }
            // ASCII that needs nothing done, up to the end of what libxml2 has read, at once.
            let rest = self.rest().as_bytes();
            let limit = match read_to {
                Some(end) if !complex => (end - self.at).min(rest.len()),
                _ => rest.len(),
            };
            let plain = rest[..limit]
                .iter()
                .position(|byte| {
                    !matches!(byte, b'\t' | b'\n' | 0x20..=0x7f)
                        || matches!(byte, b'<' | b'&' | b']' | b'>')
                })
                .unwrap_or(limit);
            if plain > 0 {
                self.out.push_str(&self.text[self.at..self.at + plain]);
                self.at += plain;
                continue;
            }
            match ch {
                '<' | '&' => return,
                ']' if self.rest().starts_with("]]>")
                    && (complex || read_to.is_none_or(|end| end >= self.at + 3)) =>
                {
                    self.broken();
                    self.at += 1;
                    if complex {
                        self.out.push(']');
                    } else {
                        self.out.truncate(pending);
                        pending = self.out.len();
                        read_to = self.read_to(self.at);
                    }
                }
                '\r' => {
                    self.at += 1;
                    if !complex {
                        pending = self.out.len();
                    }
                    if !self.rest().starts_with('\n') {
                        complex = true;
                        self.out.push('\n');
                    }
                }
                _ if !allowed(ch) => {
                    self.broken();
                    self.at += ch.len_utf8();
                    pending = self.out.len();
                    complex = false;
                    read_to = self.read_to(self.at);
                }
                _ => {
                    complex |= !ch.is_ascii();
                    match ch {
                        '>' => self.out.push_str("&gt;"),
                        _ if ch >= '\u{100000}' => {
                            self.out.push(ESCAPE);
                            self.out.push(ch);
                        }
                        _ => self.out.push(ch),
                    }
                    self.at += ch.len_utf8();
                }
            }
        }
    }

    /// Whether `prefix` is bound in the open elements or by `own`.
    fn bound(&self, prefix: &str, own: &[Cow<'_, str>]) -> bool {
        prefix == "xml"
            || own.iter().any(|known| known == prefix)
            || self
                .open
                .iter()
                .any(|open| open.prefixes.iter().any(|known| known == prefix))
    }

    /// The reference at `&` in text, written as lxml keeps it.
    fn text_reference(&mut self) {
        match self.reference() {
            Reference::Char(value) => code_point_into(&mut self.out, value),
            Reference::Predefined(written) if self.well_formed => self.out.push_str(written),
            Reference::Predefined(_) | Reference::Dropped | Reference::Unreadable => {}
            Reference::Named(name) => {
                // `xmlParseReference`: a declared entity is dropped once the document is
                // broken; an internal one's text is parsed at its first reference; what it
                // expands to counts against libxml2's amplification limit.
                if !self.plain && !self.declared_reference(name) {
                    return;
                }
                let _ = write!(self.out, "<{PREFIX}:e>&amp;{name};</{PREFIX}:e>");
            }
        }
    }

    /// What [`Walk::text_reference`] does first with a reference to `name` where entities are
    /// declared: false where it is dropped.
    #[inline(never)]
    fn declared_reference(&mut self, name: &str) -> bool {
        if self
            .declared
            .entities
            .get(name)
            .is_some_and(|entity| !entity.unparsed)
        {
            if !self.well_formed {
                return false;
            }
            self.entity_content(name);
            if self.halted || !self.afford(name) {
                return false;
            }
        }
        true
    }

    /// A comment, a CDATA section, or the body of a processing instruction from `start` bytes on:
    /// what comes before `end`, the walk past it; none where the document ends first or a
    /// character XML does not allow comes first, the walk left at that character.
    fn until(&mut self, start: usize, end: &str) -> Option<&'a str> {
        let rest = &self.text[self.at + start..];
        let found = rest.find(end).unwrap_or(rest.len());
        if let Some(bad) = first_disallowed(rest, found) {
            self.broken();
            self.at += start + bad;
            return None;
        }
        if found == rest.len() {
            self.broken();
            self.at = self.text.len();
            return None;
        }
        self.at += start + found + end.len();
        Some(&rest[..found])
    }

    /// A comment at `<!--`, as `xmlParseComment` reads it: false where it is dropped. Over
    /// ASCII it takes hyphens two at a time, so that only an even run of them ends it before
    /// `>`; from the first character past ASCII, a lone carriage return, or a control
    /// character on, the first `-->` ends it, and a character XML does not allow drops it there.
    fn comment(&mut self) -> bool {
        let bytes = self.text.as_bytes();
        let mut at = self.at + 4;
        loop {
            match bytes.get(at) {
                Some(b'-') if bytes.get(at + 1) == Some(&b'-') => {
                    if bytes.get(at + 2) == Some(&b'>') {
                        self.at = at + 3;
                        return true;
                    }
                    self.broken();
                    at += 2;
                }
                Some(b'\r') if bytes.get(at + 1) == Some(&b'\n') => at += 2,
                Some(b'\t' | b'\n' | 0x20..=0x7f) => at += 1,
                _ => break,
            }
        }
        self.at = at;
        match self.until(0, "-->") {
            Some(body) => {
                if body.contains("--") || body.ends_with('-') {
                    self.broken();
                }
                true
            }
            None => false,
        }
    }

    /// A processing instruction at `<?`, as `xmlParsePI` reads it: where it names no target,
    /// only the `<?` is passed.
    fn instruction(&mut self) {
        self.at += 2;
        let target = take_while(self.text, self.at, name_char);
        if target.is_empty() || !target.starts_with(name_start) {
            self.broken();
            return;
        }
        self.at += target.len();
        // `xml` itself, or in another case, is an error; a longer name starting so is a warning.
        if target.len() == 3 && target.eq_ignore_ascii_case("xml") {
            self.broken();
        }
        let written = if target.eq_ignore_ascii_case("xml") {
            RESERVED_TARGET
        } else {
            target
        };
        if self.rest().starts_with("?>") {
            self.at += 2;
            let _ = write!(self.out, "<?{written}?>");
            return;
        }
        if self.skip_blanks() == 0 {
            self.broken();
        }
        if let Some(body) = self.until(0, "?>") {
            let body = body.replace("\r\n", "\n").replace('\r', "\n");
            let _ = write!(self.out, "<?{written} {body}?>");
        }
    }

    /// A start tag at `<` followed by a name, as `xmlParseStartTag2` reads it.
    fn start_tag(&mut self) {
        self.at += 1;
        let name = take_while(self.text, self.at, name_char);
        self.at += name.len();
        let mut attributes: Vec<(Cow<'a, str>, String)> = Vec::new();
        let mut named = HashSet::new();
        self.skip_blanks();
        let ended = loop {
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
            if attribute.is_empty() || !attribute.starts_with(name_start) {
                break None;
            }
            self.at += attribute.len();
            self.skip_blanks();
            // An attribute without a value, or whose value is not quoted or breaks off, is an
            // error and left out; the tag goes on where it stands.
            let value = if self.rest().starts_with('=') {
                self.at += 1;
                self.skip_blanks();
                match self.rest().chars().next() {
                    Some(quote @ ('"' | '\'')) => {
                        self.at += 1;
                        let tokens = !self.declared.tokens.is_empty()
                            && self.declared.tokens.get(name).is_some_and(|tokens| {
                                tokens.iter().any(|token| token == attribute)
                            });
                        self.attribute_value(quote, tokens)
                    }
                    _ => {
                        self.broken();
                        None
                    }
                }
            } else {
                self.broken();
                None
            };
            if let Some(value) = value {
                if named.insert(attribute) {
                    attributes.push((Cow::Borrowed(attribute), value));
                } else {
                    self.broken();
                }
            }
            let rest = self.rest();
            if rest.starts_with('>') || rest.starts_with("/>") {
                continue;
            }
            if self.skip_blanks() == 0 {
                break None;
            }
        };
        // `xmlParseStartTag2`: the namespace declarations an attribute list gives by default.
        if let Some(defaults) = self.declared.namespaces.get(name) {
            for (attribute, value) in defaults {
                if !named.contains(attribute.as_str()) {
                    attributes.push((Cow::Owned(attribute.clone()), value.clone()));
                }
            }
        }
        let prefixes: Vec<Cow<'a, str>> = attributes
            .iter()
            .filter_map(|(attribute, value)| {
                let prefix = attribute
                    .strip_prefix("xmlns:")
                    .filter(|prefix| !value.is_empty() && ncname(prefix))?;
                Some(match attribute {
                    Cow::Borrowed(attribute) => Cow::Borrowed(&attribute[6..]),
                    Cow::Owned(_) => Cow::Owned(prefix.to_owned()),
                })
            })
            .collect();
        let qualified = |name: &str| match name.split_once(':') {
            None => true,
            Some((prefix, local)) => {
                ncname(prefix)
                    && ncname(local)
                    && (prefix == "xmlns" || self.bound(prefix, &prefixes))
            }
        };
        let name_kept = qualified(name) && !name.starts_with("xmlns:");
        attributes.retain(|(attribute, value)| {
            qualified(attribute) && !(attribute.starts_with("xmlns:") && value.is_empty())
        });
        let written = if name_kept { name } else { INVALID_ELEMENT };
        self.out.push('<');
        self.out.push_str(written);
        if self.open.is_empty() {
            let _ = write!(self.out, " xmlns:{PREFIX}=\"{ENTITY}\"");
        }
        for (attribute, value) in &attributes {
            let _ = write!(self.out, " {attribute}=\"");
            self.out.push_str(value);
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

    /// A run of an attribute's value without references, written escaped into `value`: a
    /// blank is a space, a carriage return before a line feed nothing, and a character XML does
    /// not allow U+FFFD (but U+FFFE and U+FFFF, which libxml2 keeps).
    fn value_run(&mut self, run: &str, value: &mut String) {
        let mut chars = run.chars().peekable();
        while let Some(ch) = chars.next() {
            match ch {
                '\r' if chars.peek() == Some(&'\n') => {}
                '\t' | '\n' | '\r' => value.push(' '),
                '<' => {
                    self.broken();
                    escape_into(value, ch);
                }
                '\u{fffe}' | '\u{ffff}' => {
                    self.broken();
                    code_point_into(value, u32::from(ch));
                }
                _ if allowed(ch) => escape_into(value, ch),
                _ => {
                    self.broken();
                    value.push('\u{fffd}');
                }
            }
        }
    }

    /// What a reference to the entity `name` in an attribute's value comes to, written into
    /// `value` as lxml reads the value back (`xmlNodeParseAttValue`): an internal entity's text
    /// as it stands, its own references read in turn, a `<` in it an error but kept; nothing,
    /// with an error, for an external or unparsed one, or one whose text holds a `&` that opens
    /// no reference. What it expands to counts against the amplification limit.
    #[inline(never)]
    fn entity_in_attribute(&mut self, name: &str, value: &mut String, depth: usize) {
        let Some(entity) = self.declared.entities.get(name) else {
            return;
        };
        if entity.external {
            self.broken();
            return;
        }
        let Some(text) = entity.value.clone() else {
            return;
        };
        if depth == 0 && !self.afford(name) {
            return;
        }
        if depth >= 20 || self.expanding.iter().any(|known| known == name) {
            self.broken();
            return;
        }
        let readable = text
            .split('&')
            .skip(1)
            .all(|after| match after.strip_prefix('#') {
                Some(number) => dtd::char_reference(number).is_some(),
                None => {
                    let length = dtd::name_length(after);
                    length > 0 && after[length..].starts_with(';')
                }
            });
        if !readable {
            self.broken();
            return;
        }
        let mut rest = text.as_str();
        while let Some(ch) = rest.chars().next() {
            rest = &rest[ch.len_utf8()..];
            if ch != '&' {
                if ch == '<' {
                    self.broken();
                }
                escape_into(value, ch);
                continue;
            }
            let end = rest.find(';').unwrap_or(rest.len());
            let reference = &rest[..end];
            rest = rest.get(end + 1..).unwrap_or_default();
            if let Some(number) = reference.strip_prefix('#') {
                if let Some((ch, _)) = dtd::char_reference(&format!("{number};")) {
                    escape_into(value, ch);
                }
            } else if let Some(written) = predefined(reference) {
                value.push_str(written);
            } else {
                match self.declared.entities.get(reference) {
                    None if self.declared.standalone
                        || !self.declared.external && !self.declared.parameter_referenced =>
                    {
                        self.broken();
                    }
                    Some(entity) if entity.unparsed => self.broken(),
                    _ => {}
                }
                self.expanding.push(name.to_owned());
                self.entity_in_attribute(reference, value, depth + 1);
                self.expanding.pop();
            }
        }
    }

    /// An entity's text read as content (`xmlParseContentInternal`): an end tag that closes
    /// nothing opened in it, or an element left open, is an error.
    #[inline(never)]
    fn content(&mut self) {
        while self.at < self.text.len() && !self.halted {
            let rest = self.rest();
            if rest.starts_with("<?") {
                self.instruction();
            } else if rest.starts_with("<!--") {
                self.comment();
            } else if rest.starts_with("<![CDATA[") {
                self.until(9, "]]>");
            } else if rest.starts_with("</") {
                let Some(top) = self.open.pop() else {
                    self.broken();
                    return;
                };
                self.at += 2;
                let name = take_while(self.text, self.at, name_char);
                self.at += name.len();
                self.skip_blanks();
                if self.rest().starts_with('>') {
                    self.at += 1;
                } else {
                    self.broken();
                }
                if top.name != name {
                    self.broken();
                }
            } else if rest.starts_with('<') && rest[1..].starts_with(name_start) {
                self.start_tag();
            } else if rest.starts_with('<') {
                self.broken();
                self.at += 1;
            } else if rest.starts_with('&') {
                self.text_reference();
            } else {
                self.text_run();
            }
        }
        if !self.open.is_empty() {
            self.broken();
        }
    }

    /// A walk over `text`, an entity's, with what `parent` has declared, which it takes until
    /// the walk gives it back.
    #[inline(never)]
    fn nested<'b>(parent: &mut Walk<'_>, text: &'b str) -> Walk<'b> {
        let mut walk = Walk {
            text,
            at: 0,
            out: String::new(),
            open: Vec::new(),
            well_formed: parent.well_formed,
            declared: std::mem::take(&mut parent.declared),
            expanding: parent.expanding.clone(),
            halted: false,
            plain: true,
            undeclared_fatal: true,
            base: parent.base + parent.at,
            blocks: &[],
        };
        walk.refresh();
        walk
    }

    /// An attribute's value up to `quote`, its references resolved, as `xmlParseAttValueInternal`
    /// reads it, written escaped; none where it breaks off.
    fn attribute_value(&mut self, quote: char, tokens: bool) -> Option<String> {
        let mut value = String::new();
        // Where entities' text stands in the value, which normalizing leaves as it is.
        let mut expanded: Vec<(usize, usize)> = Vec::new();
        loop {
            let run = take_while(self.text, self.at, |ch| ch != quote && ch != '&');
            self.at += run.len();
            // Printable ASCII but for what is escaped is written as it stands.
            if run
                .bytes()
                .all(|byte| (b' '..=b'~').contains(&byte) && !matches!(byte, b'<' | b'>' | b'"'))
            {
                value.push_str(run);
            } else {
                self.value_run(run, &mut value);
            }
            let next = self.rest().chars().next();
            let Some(next) = next else {
                self.broken();
                return None;
            };
            if next == quote {
                self.at += 1;
                if tokens {
                    value = normalized(&value, &expanded);
                }
                return Some(value);
            }
            match self.reference() {
                Reference::Char(value_of) => code_point_into(&mut value, value_of),
                Reference::Predefined(written) => value.push_str(written),
                Reference::Named(name) => {
                    let start = value.len();
                    self.entity_in_attribute(name, &mut value, 0);
                    if self.halted {
                        return None;
                    }
                    expanded.push((start, value.len()));
                }
                Reference::Dropped => {}
                Reference::Unreadable => return None,
            }
        }
    }
}

/// The text of `decoded` as the well-formed XML of the tree lxml's recovering parser reads from
/// it; none where libxml2 gives no document (no element, or text or an end tag before the first
/// one).
#[must_use]
pub fn recovered(decoded: &Decoded) -> Option<String> {
    let text = decoded.text.as_str();
    let mut walk = Walk {
        text,
        at: 0,
        out: String::with_capacity(text.len() + 64),
        open: Vec::new(),
        well_formed: !decoded.broken,
        declared: dtd::Declared::default(),
        expanding: Vec::new(),
        halted: false,
        plain: true,
        undeclared_fatal: true,
        base: 0,
        blocks: &decoded.blocks,
    };
    if let Some(declaration) = declaration_at_start(text.as_bytes()) {
        walk.at = declaration.end;
        walk.declared.standalone = declaration.standalone;
        walk.refresh();
        if !declaration.clean {
            walk.broken();
        }
    }
    let mut rooted = false;
    let mut doctype = false;
    while walk.at < text.len() && !walk.halted {
        let rest = walk.rest();
        if rest.starts_with("<?") {
            walk.instruction();
        } else if rest.starts_with("<!--") {
            // What a comment says is not read, only where it stands.
            if walk.comment() {
                walk.out.push_str("<!---->");
            }
        } else if rooted && rest.starts_with("<![CDATA[") {
            if let Some(body) = walk.until(9, "]]>") {
                let body = body.replace("\r\n", "\n").replace('\r', "\n");
                for ch in body.chars() {
                    escape_into(&mut walk.out, ch);
                }
            }
        } else if !rooted && rest.starts_with("<!DOCTYPE") {
            // libxml2 reads one document type declaration; a second is no root element.
            if doctype || !walk.doctype() {
                return None;
            }
            walk.refresh();
            doctype = true;
        } else if rest.starts_with("</") {
            if !rooted {
                return None;
            }
            walk.at += 2;
            let name = take_while(text, walk.at, name_char);
            walk.at += name.len();
            walk.skip_blanks();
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
            // libxml2 halts at an element past its node stack's limit (`nodePush`), the
            // element left out.
            if walk.open.len() >= DEPTH {
                break;
            }
            rooted = true;
            walk.start_tag();
            if walk.open.is_empty() {
                break;
            }
        } else if !rooted {
            if walk.skip_blanks() == 0 {
                return None;
            }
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
