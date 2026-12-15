// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A URL split as Python's `urllib.parse.urlsplit` splits it, and put back as `geturl` does: a
//! coordination plane's address is kept in the record as the Python server writes it.

/// The schemes `urlunsplit` writes `//` after even with no host.
const USES_NETLOC: [&str; 27] = [
    "",
    "ftp",
    "http",
    "gopher",
    "nntp",
    "telnet",
    "imap",
    "wais",
    "file",
    "mms",
    "https",
    "shttp",
    "snews",
    "prospero",
    "rtsp",
    "rtsps",
    "rtspu",
    "rsync",
    "svn",
    "svn+ssh",
    "sftp",
    "nfs",
    "git",
    "git+ssh",
    "ws",
    "wss",
    "itms-services",
];

/// The parts of a URL.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Split {
    /// The scheme, lowered.
    pub scheme: String,
    /// The network location.
    pub netloc: String,
    /// The path.
    pub path: String,
    /// The query, without its `?`.
    pub query: String,
    /// The fragment, without its `#`.
    pub fragment: String,
}

fn invalid_ipv6() -> String {
    "Invalid IPv6 URL".into()
}

/// A bracketed host as `_check_bracketed_host` takes it: an IPv6 address or an `IPvFuture` one.
fn check_bracketed_host(hostname: &str) -> Result<(), String> {
    if let Some(rest) = hostname.strip_prefix('v') {
        let valid = rest.split_once('.').is_some_and(|(version, after)| {
            !version.is_empty()
                && version.bytes().all(|byte| byte.is_ascii_hexdigit())
                && !after.is_empty()
                && !after.contains('\n')
        });
        return if valid {
            Ok(())
        } else {
            Err("IPvFuture address is invalid".into())
        };
    }
    match hostname.parse::<std::net::IpAddr>() {
        Ok(std::net::IpAddr::V6(_)) => Ok(()),
        Ok(std::net::IpAddr::V4(_)) => Err("An IPv4 address cannot be in brackets".into()),
        Err(_) => Err(format!(
            "'{hostname}' does not appear to be an IPv4 or IPv6 address"
        )),
    }
}

fn check_bracketed_netloc(netloc: &str) -> Result<(), String> {
    let host_and_port = netloc.rsplit_once('@').map_or(netloc, |(_, after)| after);
    let Some((before, bracketed)) = host_and_port.split_once('[') else {
        let hostname = host_and_port
            .split_once(':')
            .map_or(host_and_port, |(host, _)| host);
        return check_bracketed_host(hostname);
    };
    if !before.is_empty() {
        return Err(invalid_ipv6());
    }
    let (hostname, port) = bracketed.split_once(']').unwrap_or((bracketed, ""));
    if !port.is_empty() && !port.starts_with(':') {
        return Err(invalid_ipv6());
    }
    check_bracketed_host(hostname)
}

/// `urlsplit(url)`.
///
/// # Errors
///
/// What Python raises for a malformed bracketed host.
pub fn urlsplit(url: &str) -> Result<Split, String> {
    let url: String = url
        .trim_start_matches(|ch: char| ch <= ' ')
        .chars()
        .filter(|ch| !matches!(ch, '\t' | '\r' | '\n'))
        .collect();
    let mut split = Split::default();
    let mut rest = url.as_str();
    if let Some(colon) = rest.find(':')
        && colon > 0
        && rest.as_bytes()[0].is_ascii_alphabetic()
        && rest[..colon]
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"+-.".contains(&byte))
    {
        split.scheme = rest[..colon].to_ascii_lowercase();
        rest = &rest[colon + 1..];
    }
    if rest.starts_with("//") {
        let end = rest[2..]
            .find(['/', '?', '#'])
            .map_or(rest.len(), |at| at + 2);
        rest[2..end].clone_into(&mut split.netloc);
        rest = &rest[end..];
        let (open, close) = (split.netloc.contains('['), split.netloc.contains(']'));
        if open != close {
            return Err(invalid_ipv6());
        }
        if open {
            check_bracketed_netloc(&split.netloc)?;
        }
    }
    if let Some((before, fragment)) = rest.split_once('#') {
        fragment.clone_into(&mut split.fragment);
        rest = before;
    }
    if let Some((before, query)) = rest.split_once('?') {
        query.clone_into(&mut split.query);
        rest = before;
    }
    rest.clone_into(&mut split.path);
    Ok(split)
}

impl Split {
    fn host_info(&self) -> (&str, Option<&str>) {
        let info = self
            .netloc
            .rsplit_once('@')
            .map_or(self.netloc.as_str(), |(_, after)| after);
        let (hostname, port) = match info.split_once('[') {
            Some((_, bracketed)) => {
                let (hostname, after) = bracketed.split_once(']').unwrap_or((bracketed, ""));
                (hostname, after.split_once(':').map_or("", |(_, port)| port))
            }
            None => info.split_once(':').unwrap_or((info, "")),
        };
        (hostname, (!port.is_empty()).then_some(port))
    }

    /// The host, lowered, empty for none.
    #[must_use]
    pub fn hostname(&self) -> String {
        let (hostname, _) = self.host_info();
        match hostname.split_once('%') {
            Some((host, zone)) => format!("{}%{zone}", host.to_lowercase()),
            None => hostname.to_lowercase(),
        }
    }

    /// The port, none for none.
    ///
    /// # Errors
    ///
    /// What Python raises for a port that is no number from 0 to 65535.
    pub fn port(&self) -> Result<Option<u16>, String> {
        let Some(port) = self.host_info().1 else {
            return Ok(None);
        };
        if !port.bytes().all(|byte| byte.is_ascii_digit()) {
            return Err(format!(
                "Port could not be cast to integer value as '{port}'"
            ));
        }
        port.trim_start_matches('0')
            .parse::<u16>()
            .or_else(|_| {
                if port.trim_start_matches('0').is_empty() {
                    Ok(0)
                } else {
                    Err(())
                }
            })
            .map(Some)
            .map_err(|()| "Port out of range 0-65535".into())
    }

    /// The URL put back together, as `geturl()`.
    #[must_use]
    pub fn geturl(&self) -> String {
        let mut url = self.path.clone();
        if !self.netloc.is_empty() {
            if !url.is_empty() && !url.starts_with('/') {
                url.insert(0, '/');
            }
            url = format!("//{}{url}", self.netloc);
        } else if url.starts_with("//")
            || (!self.scheme.is_empty()
                && USES_NETLOC.contains(&self.scheme.as_str())
                && (url.is_empty() || url.starts_with('/')))
        {
            url = format!("//{url}");
        }
        if !self.scheme.is_empty() {
            url = format!("{}:{url}", self.scheme);
        }
        if !self.query.is_empty() {
            url = format!("{url}?{}", self.query);
        }
        if !self.fragment.is_empty() {
            url = format!("{url}#{}", self.fragment);
        }
        url
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_split_and_come_back_as_python_has_them() {
        // (url, scheme, hostname, port or its error, geturl), as Python 3.12 answers.
        type Case<'a> = (
            &'a str,
            &'a str,
            &'a str,
            Result<Option<u16>, &'a str>,
            &'a str,
        );
        let cases: [Case<'_>; 9] = [
            (
                "https://headscale.invalid:8443/base",
                "https",
                "headscale.invalid",
                Ok(Some(8443)),
                "https://headscale.invalid:8443/base",
            ),
            (
                "HTTPS://Plane.Invalid:0/x?",
                "https",
                "plane.invalid",
                Ok(Some(0)),
                "https://Plane.Invalid:0/x",
            ),
            (
                "http://plane.invalid",
                "http",
                "plane.invalid",
                Ok(None),
                "http://plane.invalid",
            ),
            (
                "https://[::1]:80/",
                "https",
                "::1",
                Ok(Some(80)),
                "https://[::1]:80/",
            ),
            (
                "https://a@b:c@host:1/p#f",
                "https",
                "host",
                Ok(Some(1)),
                "https://a@b:c@host:1/p#f",
            ),
            (
                "https://host:/x",
                "https",
                "host",
                Ok(None),
                "https://host:/x",
            ),
            ("http://h?q#", "http", "h", Ok(None), "http://h?q"),
            (
                "https://host:+5",
                "https",
                "host",
                Err("Port could not be cast to integer value as '+5'"),
                "https://host:+5",
            ),
            (
                "https://plane.invalid:99999",
                "https",
                "plane.invalid",
                Err("Port out of range 0-65535"),
                "https://plane.invalid:99999",
            ),
        ];
        for (url, scheme, hostname, port, back) in cases {
            let split = urlsplit(url).expect("split");
            assert_eq!(split.scheme, scheme, "{url}");
            assert_eq!(split.hostname(), hostname, "{url}");
            assert_eq!(split.port(), port.map_err(str::to_owned), "{url}");
            assert_eq!(split.geturl(), back, "{url}");
        }
        assert_eq!(urlsplit("plane.invalid").expect("split").hostname(), "");
        assert_eq!(
            urlsplit("https://[::1/").expect_err("refused"),
            "Invalid IPv6 URL"
        );
        assert_eq!(
            urlsplit("https://[1.2.3.4]/").expect_err("refused"),
            "An IPv4 address cannot be in brackets"
        );
    }
}
