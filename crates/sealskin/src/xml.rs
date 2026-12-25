// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! How the server parses the XML it is given: identity provider metadata and messages, feeds a
//! widget fetches, an object store's listings.
//!
//! roxmltree (vendored with its namespace and attribute checks made O(n log n)) gives every element
//! that declares a namespace a copy of all the bindings in scope at it, so a document declaring
//! namespaces on many elements under many inherited ones takes memory that grows with their
//! product: 20,000 children each declaring one under 4,000 on the root, 400 KB of text, hold 80
//! million bindings, 160 MB. lxml's libxml2 keeps only an element's own declarations, so the Python
//! server parses such a document in linear memory. [`NAMESPACES_LIMIT`] bounds what one document
//! may hold, far above what a provider, a feed, or a store writes.

/// The namespace bindings all elements of one document may hold in all, 2 MB of them: a SAML
/// Response whose 2,000 group values each declare two namespaces holds about 14,000.
pub const NAMESPACES_LIMIT: u32 = 1_000_000;

/// The options every parse of the server takes, with a document type allowed or not.
#[must_use]
pub fn options<'input>(allow_dtd: bool) -> roxmltree::ParsingOptions<'input> {
    roxmltree::ParsingOptions {
        allow_dtd,
        namespaces_limit: NAMESPACES_LIMIT,
        ..roxmltree::ParsingOptions::default()
    }
}

#[cfg(test)]
mod tests {
    use std::fmt::Write as _;

    use super::options;

    fn under_root(root: usize, children: usize, child: &str) -> String {
        let mut text = String::from("<r");
        for index in 0..root {
            write!(text, " xmlns:p{index}=\"u{index}\"").expect("a string");
        }
        text.push('>');
        text.push_str(&child.repeat(children));
        text.push_str("</r>");
        text
    }

    #[test]
    fn a_document_holding_too_many_bindings_is_refused_and_a_large_ordinary_one_is_not() {
        let hostile = under_root(4_000, 20_000, "<e xmlns:q=\"v\"/>");
        let started = std::time::Instant::now();
        assert!(matches!(
            roxmltree::Document::parse_with_options(&hostile, options(false)),
            Err(roxmltree::Error::NamespacesLimitReached)
        ));
        assert!(started.elapsed() < std::time::Duration::from_secs(1));
        let groups = under_root(
            5,
            2_000,
            "<a:AttributeValue xmlns:a=\"urn:a\" xmlns:xs=\"urn:xs\">g</a:AttributeValue>",
        );
        assert!(roxmltree::Document::parse_with_options(&groups, options(false)).is_ok());
    }

    #[test]
    fn a_carriage_return_before_a_reference_is_a_line_feed() {
        for (text, read) in [
            ("<a>x\r&amp;</a>", "x\n&"),
            ("<a>x\r\n&amp;</a>", "x\n&"),
            ("<a>x\r&#13;</a>", "x\n\r"),
        ] {
            let tree = roxmltree::Document::parse_with_options(text, options(false)).expect("XML");
            assert_eq!(tree.root_element().text(), Some(read), "{text:?}");
        }
    }

    #[test]
    fn a_processing_instruction_without_a_space_is_refused_as_libxml2_refuses_it() {
        let parsed = |text| roxmltree::Document::parse_with_options(text, options(false)).is_ok();
        assert!(!parsed("<a><?pi\"x?></a>"));
        assert!(parsed("<a><?pi x?><?pi?></a>"));
    }
}
