// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A request's form, as Starlette's `request.form()` and FastAPI's `Form` read it: an urlencoded
//! body (bytes taken as Latin-1, then percent-decoded as UTF-8) or a `multipart/form-data` one
//! (each field's text in its part's charset, UTF-8 by default, else Latin-1); any other body has
//! no fields. A file's part is no text field, a part cut short none at all. The last of a repeated
//! name wins.

use std::collections::HashMap;

use axum::http::{HeaderMap, header};

/// The text fields of a request's form.
///
/// # Errors
///
/// A multipart body that is none, in `python-multipart`'s words, which the routes answer 400.
pub(super) fn fields(headers: &HeaderMap, body: &[u8]) -> Result<HashMap<String, String>, String> {
    let content_type = headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default();
    let (media, params) = media_type(content_type);
    match media.as_str() {
        "application/x-www-form-urlencoded" => Ok(urlencoded(body)),
        "multipart/form-data" => params.get("boundary").map_or_else(
            || Err("Missing boundary in multipart.".to_owned()),
            |boundary| multipart(body, boundary.as_bytes()),
        ),
        _ => Ok(HashMap::new()),
    }
}

/// A header's value and its `;` parameters, names in lower case, quotes taken off.
fn media_type(value: &str) -> (String, HashMap<String, String>) {
    let mut pieces = value.split(';');
    let media = pieces
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    let params = pieces
        .filter_map(|piece| piece.split_once('='))
        .map(|(name, value)| {
            let value = value.trim();
            let value = value
                .strip_prefix('"')
                .and_then(|value| value.strip_suffix('"'))
                .map_or_else(|| value.to_owned(), |value| value.replace("\\\"", "\""));
            (name.trim().to_ascii_lowercase(), value)
        })
        .collect();
    (media, params)
}

fn latin1(bytes: &[u8]) -> String {
    bytes.iter().map(|&byte| char::from(byte)).collect()
}

/// Python's `unquote_plus`: `+` a space, `%XX` bytes decoded as UTF-8 with replacement.
fn unquote_plus(text: &str) -> String {
    let spaced = text.replace('+', " ");
    percent_encoding::percent_decode_str(&spaced)
        .decode_utf8_lossy()
        .into_owned()
}

/// Starlette's `FormParser`: `&`-separated pairs, each name and value Latin-1 then unquoted.
fn urlencoded(body: &[u8]) -> HashMap<String, String> {
    body.split(|&byte| byte == b'&')
        .filter(|pair| !pair.is_empty())
        .map(|pair| {
            let (name, value) = match pair.iter().position(|&byte| byte == b'=') {
                Some(at) => (&pair[..at], &pair[at + 1..]),
                None => (pair, &b""[..]),
            };
            (unquote_plus(&latin1(name)), unquote_plus(&latin1(value)))
        })
        .collect()
}

/// The text of a part in its charset, Latin-1 where it does not decode.
fn decoded(data: &[u8], charset: Option<&str>) -> String {
    match charset.map(str::to_ascii_lowercase).as_deref() {
        None | Some("utf-8" | "utf8") => {
            String::from_utf8(data.to_vec()).unwrap_or_else(|_| latin1(data))
        }
        _ => latin1(data),
    }
}

/// Starlette's `MultiPartParser`: the text fields between the boundaries, the body opening with
/// the first.
fn multipart(body: &[u8], boundary: &[u8]) -> Result<HashMap<String, String>, String> {
    let mut delimiter = b"--".to_vec();
    delimiter.extend_from_slice(boundary);
    let mut fields = HashMap::new();
    let Some(mut rest) = body.strip_prefix(delimiter.as_slice()) else {
        return Err("Invalid multipart data.".into());
    };
    loop {
        if rest.starts_with(b"--") {
            break;
        }
        let Some(part) = rest.strip_prefix(b"\r\n") else {
            break;
        };
        let mut closing = b"\r\n".to_vec();
        closing.extend_from_slice(&delimiter);
        let Some(end) = find(part, &closing) else {
            break;
        };
        let (whole, next) = (&part[..end], &part[end + closing.len()..]);
        // A part ends where its boundary is followed by a line break or the closing dashes.
        if !next.starts_with(b"\r\n") && !next.starts_with(b"--") {
            break;
        }
        rest = next;
        let Some(split) = find(whole, b"\r\n\r\n") else {
            continue;
        };
        let (head, data) = (&whole[..split], &whole[split + 4..]);
        let mut name = None;
        let mut file = false;
        let mut charset = None;
        for line in latin1(head).split("\r\n") {
            let Some((header, value)) = line.split_once(':') else {
                continue;
            };
            let (_, params) = media_type(value);
            match header.trim().to_ascii_lowercase().as_str() {
                "content-disposition" => {
                    name = params.get("name").cloned();
                    file = params.contains_key("filename");
                }
                "content-type" => charset = params.get("charset").cloned(),
                _ => {}
            }
        }
        let Some(name) = name else {
            return Err("The Content-Disposition header field \"name\" must be provided.".into());
        };
        if !file {
            fields.insert(name, decoded(data, charset.as_deref()));
        }
    }
    Ok(fields)
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headers(content_type: &str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(
            header::CONTENT_TYPE,
            content_type.parse().expect("a header"),
        );
        headers
    }

    #[test]
    fn a_form_is_read_as_starlette_reads_it() {
        let read = |content_type: &str, body: &[u8]| fields(&headers(content_type), body);
        let urlencoded = fields(
            &headers("application/x-www-form-urlencoded; charset=utf-8"),
            b"password=p%C3%A4ss+word&x&password=last&=v",
        )
        .expect("a form");
        assert_eq!(urlencoded["password"], "last");
        assert_eq!(urlencoded["x"], "");
        assert_eq!(urlencoded[""], "v");
        assert_eq!(
            read("application/x-www-form-urlencoded", b"a=%C3%A4").expect("a form")["a"],
            "\u{e4}"
        );
        let body = b"--XyZ\r\nContent-Disposition: form-data; name=\"password\"\r\n\r\npa\xc3\xa4ss\r\n--XyZ\r\nContent-Disposition: form-data; name=\"latin\"\r\nContent-Type: text/plain; charset=latin-1\r\n\r\n\xe4\r\n--XyZ\r\nContent-Disposition: form-data; name=\"upload\"; filename=\"a.txt\"\r\nContent-Type: text/plain\r\n\r\nfile\r\n--XyZ\r\nContent-Disposition: form-data; name=\"RelayState\"\r\n\r\nline one\r\nline two\r\n--XyZ--\r\n";
        let multipart = read("multipart/form-data; boundary=\"XyZ\"", body).expect("a form");
        assert_eq!(multipart["password"], "pa\u{e4}ss");
        assert_eq!(multipart["latin"], "\u{e4}");
        assert_eq!(multipart["RelayState"], "line one\r\nline two");
        assert!(!multipart.contains_key("upload"));
        assert_eq!(read("text/plain", b"password=p"), Ok(HashMap::new()));
        assert_eq!(fields(&HeaderMap::new(), b"password=p"), Ok(HashMap::new()));
        // Starlette's answers to bodies that are no multipart, or cut short.
        let part = |name: &str| format!("--XyZ\r\nContent-Disposition: form-data{name}\r\n\r\nv");
        let multipart = |body: String| read("multipart/form-data; boundary=XyZ", body.as_bytes());
        let invalid = Err("Invalid multipart data.".to_owned());
        assert_eq!(
            multipart(format!("pre\r\n{}\r\n--XyZ--\r\n", part("; name=\"a\""))),
            invalid
        );
        assert_eq!(
            multipart(format!("{}\r\n--XyZ", part("; name=\"a\""))),
            Ok(HashMap::new())
        );
        assert_eq!(multipart(part("; name=\"a\"")), Ok(HashMap::new()));
        assert_eq!(
            multipart(format!("{}\r\n--XyZ--", part(""))),
            Err("The Content-Disposition header field \"name\" must be provided.".to_owned())
        );
        assert_eq!(
            multipart(format!("{}\r\n--XyZ--", part("; name=a"))),
            Ok(HashMap::from([("a".to_owned(), "v".to_owned())]))
        );
        assert_eq!(
            read("multipart/form-data", b"--XyZ\r\n"),
            Err("Missing boundary in multipart.".to_owned())
        );
    }
}
