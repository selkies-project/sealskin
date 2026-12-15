// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The pictures of applications and links, served by this node so that no page loads one from
//! elsewhere, as the Python server's `logos` serves them.
//!
//! A web address a store, a PRoot Apps remote, or an administrator gives for a picture never
//! reaches a client: wherever the server hands one out, [`local`] turns it into
//! `/api/logos/<name>`, `<name>` being the hash of the address, and remembers the address under
//! that name, marking the ones an administrator wrote as trusted.

use std::collections::{HashMap, HashSet};
use std::sync::{LazyLock, Mutex, PoisonError};

/// Where a client finds a picture, followed by its name.
pub const ROUTE: &str = "/api/logos/";

/// The addresses handed out since the server started, by name, and the names an administrator
/// gave.
#[derive(Default)]
struct Known {
    addresses: HashMap<String, String>,
    trusted: HashSet<String>,
}

static KNOWN: LazyLock<Mutex<Known>> = LazyLock::new(Mutex::default);

/// The name a picture at `address` is served under: the first 32 hex digits of its hash.
#[must_use]
pub fn name_of(address: &str) -> String {
    aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, address.as_bytes())
        .as_ref()
        .iter()
        .take(16)
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// The address a client loads a picture from: a web address under its name, remembered;
/// anything else as it is. `trusted` marks one an administrator wrote.
#[must_use]
pub fn local(address: &str, trusted: bool) -> String {
    if !address.starts_with("http://") && !address.starts_with("https://") {
        return address.to_owned();
    }
    let name = name_of(address);
    let mut known = KNOWN.lock().unwrap_or_else(PoisonError::into_inner);
    known.addresses.insert(name.clone(), address.to_owned());
    if trusted {
        known.trusted.insert(name.clone());
    }
    format!("{ROUTE}{name}")
}

/// The address behind a name handed out, and whether an administrator gave it.
#[must_use]
pub fn address_of(name: &str) -> Option<(String, bool)> {
    let known = KNOWN.lock().unwrap_or_else(PoisonError::into_inner);
    known
        .addresses
        .get(name)
        .map(|address| (address.clone(), known.trusted.contains(name)))
}
