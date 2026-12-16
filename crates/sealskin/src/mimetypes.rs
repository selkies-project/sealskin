// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A file's media type from its name, as Python's `mimetypes.guess_type` gives it with `strict`:
//! CPython's own table, then the system's `mime.types` files in `knownfiles`' order, a later
//! file's entry for an extension taking its place.

use std::collections::HashMap;
use std::sync::LazyLock;

/// The files `mimetypes.init` reads, in its order.
const KNOWN_FILES: [&str; 9] = [
    "/etc/mime.types",
    "/etc/httpd/mime.types",
    "/etc/httpd/conf/mime.types",
    "/etc/apache/mime.types",
    "/etc/apache2/mime.types",
    "/usr/local/etc/httpd/conf/mime.types",
    "/usr/local/lib/netscape/mime.types",
    "/usr/local/etc/httpd/conf/mime.types",
    "/usr/local/etc/mime.types",
];

/// `_suffix_map_default`: a suffix that stands for two.
const SUFFIXES: [(&str, &str); 6] = [
    (".svgz", ".svg.gz"),
    (".tgz", ".tar.gz"),
    (".taz", ".tar.gz"),
    (".tz", ".tar.gz"),
    (".tbz2", ".tar.bz2"),
    (".txz", ".tar.xz"),
];

/// `_encodings_map_default`, matched with its case.
const ENCODINGS: [&str; 5] = [".gz", ".Z", ".bz2", ".xz", ".br"];

/// CPython 3.14's own table (the docker-sealskin image's Python), `mimetypes._types_map_default`,
/// in its order.
const TYPES: &[(&str, &str)] = &[
    (".js", "text/javascript"),
    (".mjs", "text/javascript"),
    (".epub", "application/epub+zip"),
    (".gz", "application/gzip"),
    (".json", "application/json"),
    (".webmanifest", "application/manifest+json"),
    (".doc", "application/msword"),
    (".dot", "application/msword"),
    (".wiz", "application/msword"),
    (".nq", "application/n-quads"),
    (".nt", "application/n-triples"),
    (".bin", "application/octet-stream"),
    (".a", "application/octet-stream"),
    (".dll", "application/octet-stream"),
    (".exe", "application/octet-stream"),
    (".o", "application/octet-stream"),
    (".obj", "application/octet-stream"),
    (".so", "application/octet-stream"),
    (".oda", "application/oda"),
    (".ogx", "application/ogg"),
    (".pdf", "application/pdf"),
    (".p7c", "application/pkcs7-mime"),
    (".ps", "application/postscript"),
    (".ai", "application/postscript"),
    (".eps", "application/postscript"),
    (".trig", "application/trig"),
    (".m3u", "application/vnd.apple.mpegurl"),
    (".m3u8", "application/vnd.apple.mpegurl"),
    (".xls", "application/vnd.ms-excel"),
    (".xlb", "application/vnd.ms-excel"),
    (".eot", "application/vnd.ms-fontobject"),
    (".ppt", "application/vnd.ms-powerpoint"),
    (".pot", "application/vnd.ms-powerpoint"),
    (".ppa", "application/vnd.ms-powerpoint"),
    (".pps", "application/vnd.ms-powerpoint"),
    (".pwz", "application/vnd.ms-powerpoint"),
    (".odg", "application/vnd.oasis.opendocument.graphics"),
    (".odp", "application/vnd.oasis.opendocument.presentation"),
    (".ods", "application/vnd.oasis.opendocument.spreadsheet"),
    (".odt", "application/vnd.oasis.opendocument.text"),
    (
        ".pptx",
        "application/vnd.openxmlformats-officedocument.presentationml.presentation",
    ),
    (
        ".xlsx",
        "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
    ),
    (
        ".docx",
        "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
    ),
    (".rar", "application/vnd.rar"),
    (".wasm", "application/wasm"),
    (".7z", "application/x-7z-compressed"),
    (".bcpio", "application/x-bcpio"),
    (".cpio", "application/x-cpio"),
    (".csh", "application/x-csh"),
    (".deb", "application/x-debian-package"),
    (".dvi", "application/x-dvi"),
    (".gtar", "application/x-gtar"),
    (".hdf", "application/x-hdf"),
    (".h5", "application/x-hdf5"),
    (".latex", "application/x-latex"),
    (".mif", "application/x-mif"),
    (".cdf", "application/x-netcdf"),
    (".nc", "application/x-netcdf"),
    (".p12", "application/x-pkcs12"),
    (".php", "application/x-httpd-php"),
    (".pfx", "application/x-pkcs12"),
    (".ram", "application/x-pn-realaudio"),
    (".pyc", "application/x-python-code"),
    (".pyo", "application/x-python-code"),
    (".rpm", "application/x-rpm"),
    (".sh", "application/x-sh"),
    (".shar", "application/x-shar"),
    (".swf", "application/x-shockwave-flash"),
    (".sv4cpio", "application/x-sv4cpio"),
    (".sv4crc", "application/x-sv4crc"),
    (".tar", "application/x-tar"),
    (".tcl", "application/x-tcl"),
    (".tex", "application/x-tex"),
    (".texi", "application/x-texinfo"),
    (".texinfo", "application/x-texinfo"),
    (".roff", "application/x-troff"),
    (".t", "application/x-troff"),
    (".tr", "application/x-troff"),
    (".man", "application/x-troff-man"),
    (".me", "application/x-troff-me"),
    (".ms", "application/x-troff-ms"),
    (".ustar", "application/x-ustar"),
    (".src", "application/x-wais-source"),
    (".xsl", "application/xml"),
    (".rdf", "application/xml"),
    (".wsdl", "application/xml"),
    (".xpdl", "application/xml"),
    (".yaml", "application/yaml"),
    (".yml", "application/yaml"),
    (".zip", "application/zip"),
    (".3gp", "audio/3gpp"),
    (".3gpp", "audio/3gpp"),
    (".3g2", "audio/3gpp2"),
    (".3gpp2", "audio/3gpp2"),
    (".aac", "audio/aac"),
    (".adts", "audio/aac"),
    (".loas", "audio/aac"),
    (".ass", "audio/aac"),
    (".au", "audio/basic"),
    (".snd", "audio/basic"),
    (".flac", "audio/flac"),
    (".mka", "audio/matroska"),
    (".m4a", "audio/mp4"),
    (".mp3", "audio/mpeg"),
    (".mp2", "audio/mpeg"),
    (".ogg", "audio/ogg"),
    (".opus", "audio/opus"),
    (".aif", "audio/x-aiff"),
    (".aifc", "audio/x-aiff"),
    (".aiff", "audio/x-aiff"),
    (".ra", "audio/x-pn-realaudio"),
    (".wav", "audio/vnd.wave"),
    (".otf", "font/otf"),
    (".ttf", "font/ttf"),
    (".weba", "audio/webm"),
    (".woff", "font/woff"),
    (".woff2", "font/woff2"),
    (".avif", "image/avif"),
    (".bmp", "image/bmp"),
    (".emf", "image/emf"),
    (".fits", "image/fits"),
    (".g3", "image/g3fax"),
    (".gif", "image/gif"),
    (".ief", "image/ief"),
    (".jp2", "image/jp2"),
    (".jpg", "image/jpeg"),
    (".jpe", "image/jpeg"),
    (".jpeg", "image/jpeg"),
    (".jpm", "image/jpm"),
    (".jpx", "image/jpx"),
    (".heic", "image/heic"),
    (".heif", "image/heif"),
    (".png", "image/png"),
    (".svg", "image/svg+xml"),
    (".t38", "image/t38"),
    (".tiff", "image/tiff"),
    (".tif", "image/tiff"),
    (".tfx", "image/tiff-fx"),
    (".ico", "image/vnd.microsoft.icon"),
    (".webp", "image/webp"),
    (".wmf", "image/wmf"),
    (".ras", "image/x-cmu-raster"),
    (".pnm", "image/x-portable-anymap"),
    (".pbm", "image/x-portable-bitmap"),
    (".pgm", "image/x-portable-graymap"),
    (".ppm", "image/x-portable-pixmap"),
    (".rgb", "image/x-rgb"),
    (".xbm", "image/x-xbitmap"),
    (".xpm", "image/x-xpixmap"),
    (".xwd", "image/x-xwindowdump"),
    (".eml", "message/rfc822"),
    (".mht", "message/rfc822"),
    (".mhtml", "message/rfc822"),
    (".nws", "message/rfc822"),
    (".gltf", "model/gltf+json"),
    (".glb", "model/gltf-binary"),
    (".stl", "model/stl"),
    (".css", "text/css"),
    (".csv", "text/csv"),
    (".html", "text/html"),
    (".htm", "text/html"),
    (".md", "text/markdown"),
    (".markdown", "text/markdown"),
    (".n3", "text/n3"),
    (".txt", "text/plain"),
    (".bat", "text/plain"),
    (".c", "text/plain"),
    (".h", "text/plain"),
    (".ksh", "text/plain"),
    (".pl", "text/plain"),
    (".srt", "text/plain"),
    (".rtx", "text/richtext"),
    (".rtf", "text/rtf"),
    (".tsv", "text/tab-separated-values"),
    (".vtt", "text/vtt"),
    (".py", "text/x-python"),
    (".rst", "text/x-rst"),
    (".etx", "text/x-setext"),
    (".sgm", "text/x-sgml"),
    (".sgml", "text/x-sgml"),
    (".vcf", "text/x-vcard"),
    (".xml", "text/xml"),
    (".mkv", "video/matroska"),
    (".mk3d", "video/matroska-3d"),
    (".mp4", "video/mp4"),
    (".mpeg", "video/mpeg"),
    (".m1v", "video/mpeg"),
    (".mpa", "video/mpeg"),
    (".mpe", "video/mpeg"),
    (".mpg", "video/mpeg"),
    (".ogv", "video/ogg"),
    (".mov", "video/quicktime"),
    (".qt", "video/quicktime"),
    (".webm", "video/webm"),
    (".avi", "video/vnd.avi"),
    (".m4v", "video/x-m4v"),
    (".wmv", "video/x-ms-wmv"),
    (".movie", "video/x-sgi-movie"),
];

static TABLE: LazyLock<HashMap<String, String>> = LazyLock::new(|| {
    let mut table: HashMap<String, String> = TYPES
        .iter()
        .map(|(extension, media)| ((*extension).to_owned(), (*media).to_owned()))
        .collect();
    for file in KNOWN_FILES {
        if let Ok(text) = std::fs::read_to_string(file) {
            read_into(&mut table, &text);
        }
    }
    table
});

/// A `mime.types` file's entries, as `MimeTypes.readfp` takes them: a type and its extensions a
/// line, up to a word that starts with `#`.
fn read_into(table: &mut HashMap<String, String>, text: &str) {
    for line in text.lines() {
        let mut words = line
            .split_whitespace()
            .take_while(|word| !word.starts_with('#'));
        let Some(media) = words.next() else {
            continue;
        };
        for extension in words {
            table.insert(format!(".{extension}"), media.to_owned());
        }
    }
}

/// `posixpath.splitext`: the last `.` of the last segment, where something but dots comes before it.
fn splitext(path: &str) -> (&str, &str) {
    let name_start = path.rfind('/').map_or(0, |slash| slash + 1);
    let name = &path[name_start..];
    match name.rfind('.') {
        Some(dot) if name[..dot].chars().any(|ch| ch != '.') => path.split_at(name_start + dot),
        _ => (path, ""),
    }
}

/// The media type of a path, none where its extension has none.
#[must_use]
pub fn guess_type(path: &str) -> Option<String> {
    let (base, extension) = splitext(path);
    let (mut base, mut extension) = (base.to_owned(), extension.to_owned());
    while let Some((_, both)) = SUFFIXES
        .iter()
        .find(|(suffix, _)| *suffix == extension.to_lowercase())
    {
        let joined = format!("{base}{both}");
        let (next_base, next_extension) = splitext(&joined);
        (base, extension) = (next_base.to_owned(), next_extension.to_owned());
    }
    if ENCODINGS.contains(&extension.as_str()) {
        splitext(&base).1.clone_into(&mut extension);
    }
    TABLE.get(&extension.to_lowercase()).cloned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_split_as_posixpath_splits_them() {
        assert_eq!(splitext("/a/b.c/d"), ("/a/b.c/d", ""));
        assert_eq!(splitext(".bashrc"), (".bashrc", ""));
        assert_eq!(splitext("..a.b"), ("..a", ".b"));
        assert_eq!(splitext("a."), ("a", "."));
        assert_eq!(splitext("x.tar.gz"), ("x.tar", ".gz"));
    }

    /// The types this server gives every extension of CPython's table and of the system's files
    /// are the ones the Python the tests run (`SEALSKIN_TEST_PYTHON`, else `python3`) guesses,
    /// where its own table is the one this module carries.
    #[test]
    fn types_are_those_python_guesses() {
        let mut names: Vec<String> = TABLE
            .keys()
            .map(|extension| format!("f{extension}"))
            .collect();
        names.extend(
            [
                "A.JS",
                "x.tgz",
                "x.svgz",
                "y.tar.gz",
                "z.Z",
                "none",
                "w.unknownext",
                "v.HTML.gz",
            ]
            .map(str::to_owned),
        );
        names.sort();
        let script = "import json, mimetypes, sys\nprint(json.dumps(list(mimetypes._types_map_default.items())))\nfor name in sys.stdin.read().split():\n    print(mimetypes.guess_type(name)[0] or '-')";
        let python = std::env::var("SEALSKIN_TEST_PYTHON").unwrap_or_else(|_| "python3".into());
        let Ok(mut child) = std::process::Command::new(python)
            .args(["-c", script])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()
        else {
            return;
        };
        if let Some(mut stdin) = child.stdin.take() {
            use std::io::Write as _;
            stdin
                .write_all(names.join("\n").as_bytes())
                .expect("names written");
        }
        let output = child.wait_with_output().expect("python3 ran");
        let expected = String::from_utf8_lossy(&output.stdout);
        let mut lines = expected.lines();
        let table: Vec<(String, String)> =
            serde_json::from_str(lines.next().unwrap_or("[]")).unwrap_or_default();
        let ours: Vec<(String, String)> = TYPES
            .iter()
            .map(|(extension, media)| ((*extension).to_owned(), (*media).to_owned()))
            .collect();
        if table != ours {
            eprintln!(
                "This Python's own media type table is not CPython 3.14's; nothing compared."
            );
            return;
        }
        for (name, python) in names.iter().zip(lines) {
            let ours = guess_type(name).unwrap_or_else(|| "-".into());
            assert_eq!(ours, python, "{name}");
        }
    }
}
