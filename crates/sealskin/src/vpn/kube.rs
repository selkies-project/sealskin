// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! What a VPN hub on Kubernetes and its sessions' spokes are made of before the cluster's API is
//! asked, as the Python server's `vpn_kube` makes it: WireGuard key pairs and preshared keys, the
//! hub's name (the server's instance and the gateway's key, within a DNS label), and the addresses
//! the hub and the spokes take from `vpn_hub_subnet`, the hub at `.1` and each session's from a
//! hash of its id.

use base64::Engine as _;

/// Letters of the instance name a hub's name carries; longer names are cut and hashed to fit a DNS
/// label.
const INSTANCE_CHARS: usize = 24;

/// A new WireGuard key pair, `(private, public)`, base64 as `wg` writes them.
///
/// # Errors
///
/// The library could not make the key.
pub fn keypair() -> Result<(String, String), aws_lc_rs::error::Unspecified> {
    use aws_lc_rs::agreement::{PrivateKey, X25519};
    use aws_lc_rs::encoding::{AsBigEndian as _, Curve25519SeedBin};
    let private = PrivateKey::generate(&X25519)?;
    let raw: Curve25519SeedBin<'_> = private.as_be_bytes()?;
    let public = private.compute_public_key()?;
    let encode = |bytes: &[u8]| base64::engine::general_purpose::STANDARD.encode(bytes);
    Ok((encode(raw.as_ref()), encode(public.as_ref())))
}

/// A new WireGuard preshared key, base64 as `wg genpsk` writes it.
///
/// # Errors
///
/// The system's random source failed.
pub fn preshared_key() -> Result<String, aws_lc_rs::error::Unspecified> {
    let mut bytes = [0u8; 32];
    aws_lc_rs::rand::fill(&mut bytes)?;
    Ok(base64::engine::general_purpose::STANDARD.encode(bytes))
}

/// The server's instance name as part of a DNS label, shortened with a hash when it is long.
#[must_use]
pub fn instance_tag(instance_name: &str) -> String {
    let mut tag = String::new();
    let mut replaced = false;
    for ch in instance_name.to_lowercase().chars() {
        if ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '-' {
            tag.push(ch);
            replaced = false;
        } else if !replaced {
            // A run of other characters becomes one dash, as `re.sub(r"[^a-z0-9-]+", "-")` makes it.
            tag.push('-');
            replaced = true;
        }
    }
    let tag = tag.trim_matches('-');
    if tag.chars().count() <= INSTANCE_CHARS {
        return tag.to_owned();
    }
    let digest = aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, instance_name.as_bytes());
    let hash: String = digest.as_ref()[..3]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    let head: String = tag.chars().take(INSTANCE_CHARS - 7).collect();
    format!("{}-{hash}", head.trim_end_matches('-'))
}

/// The name of a hub's pod, Secret, and Service: the server's instance and the gateway's key.
#[must_use]
pub fn hub_name(instance_name: &str, key: &str) -> String {
    match instance_tag(instance_name).as_str() {
        "" => format!("sealskin-vpn-{key}"),
        tag => format!("sealskin-vpn-{tag}-{key}"),
    }
}

/// `vpn_hub_subnet` as Python's `ip_network(strict=False)` reads it: its first address and size.
fn hub_subnet(subnet: &str) -> Option<(u32, u64)> {
    let (address, prefix) = subnet
        .trim()
        .split_once('/')
        .unwrap_or((subnet.trim(), "32"));
    let address: std::net::Ipv4Addr = address.parse().ok()?;
    let prefix: u32 = prefix.parse().ok().filter(|prefix| *prefix <= 32)?;
    let mask = u32::MAX.checked_shl(32 - prefix).unwrap_or(0);
    Some((u32::from(address) & mask, 1u64 << (32 - prefix)))
}

fn nth(base: u32, index: u64) -> String {
    let offset = u32::try_from(index).unwrap_or(u32::MAX);
    std::net::Ipv4Addr::from(base.wrapping_add(offset)).to_string()
}

/// The hub's own address on `vpn_hub_subnet`, none for no IPv4 network.
#[must_use]
pub fn hub_address(subnet: &str) -> Option<String> {
    hub_subnet(subnet).map(|(base, _)| nth(base, 1))
}

/// The address a session's spoke takes: from a hash of `who`, past the hub's and any in `taken`.
///
/// # Errors
///
/// Python's words where none is left, or the subnet is no IPv4 network with room for a spoke.
pub fn spoke_address(subnet: &str, who: &str, taken: &[String]) -> Result<String, String> {
    let left = || format!("No spoke address is left in vpn_hub_subnet ({subnet}).");
    let (base, addresses) = hub_subnet(subnet).ok_or_else(left)?;
    let size = addresses
        .checked_sub(3)
        .filter(|size| *size > 0)
        .ok_or_else(left)?;
    let digest = aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, who.as_bytes());
    let offset = digest.as_ref().iter().fold(0u64, |rest, byte| {
        u64::try_from((u128::from(rest) * 256 + u128::from(*byte)) % u128::from(size))
            .unwrap_or_default()
    });
    (0..size)
        .map(|step| nth(base, 2 + (offset + step) % size))
        .find(|candidate| !taken.contains(candidate))
        .ok_or_else(left)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_and_addresses() {
        let (private, public) = keypair().expect("a key pair");
        let decode = |text: &str| {
            base64::engine::general_purpose::STANDARD
                .decode(text)
                .expect("base64")
        };
        assert_eq!(decode(&private).len(), 32);
        assert_eq!(decode(&public).len(), 32);
        assert_ne!(private, public);
        assert_eq!(decode(&preshared_key().expect("a key")).len(), 32);
        assert_eq!(hub_address("10.231.0.0/16").as_deref(), Some("10.231.0.1"));
        let first = spoke_address("10.231.0.0/16", "session-a", &[]).expect("an address");
        assert!(first.starts_with("10.231.") && first != "10.231.0.0" && first != "10.231.0.1");
        assert_eq!(
            spoke_address("10.231.0.0/16", "session-a", &[]).as_deref(),
            Ok(first.as_str())
        );
        assert_ne!(
            spoke_address("10.231.0.0/16", "session-a", std::slice::from_ref(&first)),
            Ok(first.clone())
        );
        assert_eq!(
            spoke_address("10.0.0.0/30", "x", &["10.0.0.2".into()]),
            Err("No spoke address is left in vpn_hub_subnet (10.0.0.0/30).".into())
        );
    }

    #[test]
    fn a_spokes_address_is_the_one_python_picks() {
        // int(sha256(b"session-a").hexdigest(), 16) % 65533 == 5370 -> network[2 + 5370].
        assert_eq!(
            spoke_address("10.231.0.0/16", "session-a", &[]).as_deref(),
            Ok("10.231.20.252")
        );
    }

    #[test]
    fn hub_names_carry_the_server_instance_within_a_dns_label() {
        assert_eq!(
            hub_name("sealskin", "abc123"),
            "sealskin-vpn-sealskin-abc123"
        );
        assert_eq!(
            hub_name("Team_A.sealskin", "abc123"),
            "sealskin-vpn-team-a-sealskin-abc123"
        );
        let name = hub_name(
            "a-very-long-deployment-name-of-a-sealskin-server",
            "abc123def456",
        );
        assert!(
            name.starts_with("sealskin-vpn-a-very-long-deplo-"),
            "{name}"
        );
        assert!(
            name.ends_with("-abc123def456") && name.len() <= 63,
            "{name}"
        );
        assert_eq!(name, "sealskin-vpn-a-very-long-deplo-cc66e5-abc123def456");
        assert_eq!(hub_name("Team_A..x__y", "k"), "sealskin-vpn-team-a-x-y-k");
        assert_eq!(hub_name("--Ab--", "k"), "sealskin-vpn-ab-k");
        assert_eq!(hub_name("", "abc123"), "sealskin-vpn-abc123");
    }
}
