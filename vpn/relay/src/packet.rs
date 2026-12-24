// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! What the relay reads and writes: IPv4 UDP datagrams, the groups IGMP reports join, and whether
//! a datagram names an address of the sessions' range.

use std::net::Ipv4Addr;

/// The groups every interface is joined to, so a bridge that snoops IGMP hands their traffic to
/// the relay: mDNS, LLMNR, SSDP and WS-Discovery, and SLP; and the one `IGMPv3` hosts report to.
pub const WELL_KNOWN: [Ipv4Addr; 5] = [
    Ipv4Addr::new(224, 0, 0, 22),
    Ipv4Addr::new(224, 0, 0, 251),
    Ipv4Addr::new(224, 0, 0, 252),
    Ipv4Addr::new(239, 255, 255, 250),
    Ipv4Addr::new(239, 255, 255, 253),
];
/// The DSCP of what a session sends to the server's network, as the router's rules mark it
/// (`FROM_SESSION` in the gateway image's entry point): the router of another server there carries
/// none of it into its own sessions.
pub const FROM_SESSION: u8 = 3;
/// The ports whose datagrams are DNS messages (mDNS, LLMNR), read record by record.
const DNS_PORTS: [u16; 2] = [5353, 5355];
/// mDNS's port, which its queriers send from and its responders answer to.
pub const MDNS_PORT: u16 = 5353;

/// An IPv4 range.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Range {
    base: u32,
    mask: u32,
}

impl Range {
    /// A range written `a.b.c.d/n`, host bits allowed.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        let (address, prefix) = text.trim().split_once('/')?;
        let address: Ipv4Addr = address.parse().ok()?;
        let prefix: u32 = prefix.parse().ok().filter(|prefix| *prefix <= 32)?;
        let mask = u32::MAX.checked_shl(32 - prefix).unwrap_or(0);
        Some(Self {
            base: u32::from(address) & mask,
            mask,
        })
    }

    /// Whether the range holds `address`.
    #[must_use]
    pub fn contains(self, address: Ipv4Addr) -> bool {
        u32::from(address) & self.mask == self.base
    }
}

/// A UDP datagram over IPv4.
#[derive(Debug, PartialEq, Eq)]
pub struct Udp<'a> {
    pub src: Ipv4Addr,
    pub dst: Ipv4Addr,
    pub ttl: u8,
    pub sport: u16,
    pub dport: u16,
    pub payload: &'a [u8],
}

fn word(bytes: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_be_bytes([*bytes.get(at)?, *bytes.get(at + 1)?]))
}

fn address(bytes: &[u8], at: usize) -> Option<Ipv4Addr> {
    let found: [u8; 4] = bytes.get(at..at + 4)?.try_into().ok()?;
    Some(Ipv4Addr::from(found))
}

/// An IPv4 packet's protocol, header length and body, a fragment none.
fn ipv4(packet: &[u8]) -> Option<(u8, usize, &[u8])> {
    let first = *packet.first()?;
    let header = usize::from(first & 0x0f) * 4;
    if first >> 4 != 4 || header < 20 {
        return None;
    }
    let total = usize::from(word(packet, 2)?);
    // More fragments, or an offset: a piece of a datagram, which is not relayed.
    if word(packet, 6)? & 0x3fff != 0 || total < header || total > packet.len() {
        return None;
    }
    Some((packet[9], header, &packet[header..total]))
}

/// The UDP datagram an IPv4 packet carries.
#[must_use]
pub fn udp(packet: &[u8]) -> Option<Udp<'_>> {
    let (protocol, _, body) = ipv4(packet)?;
    if protocol != 17 {
        return None;
    }
    let length = usize::from(word(body, 4)?);
    if length < 8 || length > body.len() {
        return None;
    }
    Some(Udp {
        src: address(packet, 12)?,
        dst: address(packet, 16)?,
        ttl: packet[8],
        sport: word(body, 0)?,
        dport: word(body, 2)?,
        payload: &body[8..length],
    })
}

/// Whether another server's router marked an IPv4 packet as a session's of that server.
#[must_use]
pub fn from_session(packet: &[u8]) -> bool {
    packet
        .get(1)
        .is_some_and(|service| service >> 2 == FROM_SESSION)
}

/// The address an IPv4 packet was sent from.
#[must_use]
pub fn source(packet: &[u8]) -> Option<Ipv4Addr> {
    ipv4(packet).and_then(|_| address(packet, 12))
}

/// The groups an IGMP membership report joins (versions 1 to 3); none for anything else.
#[must_use]
pub fn joined(packet: &[u8]) -> Vec<Ipv4Addr> {
    let Some((2, _, body)) = ipv4(packet) else {
        return Vec::new();
    };
    match body.first() {
        Some(0x12 | 0x16) => address(body, 4).into_iter().collect(),
        Some(0x22) => {
            let mut groups = Vec::new();
            let mut at = 8;
            for _ in 0..word(body, 6).unwrap_or(0) {
                let (Some(kind), Some(aux), Some(sources), Some(group)) = (
                    body.get(at),
                    body.get(at + 1),
                    word(body, at + 2),
                    address(body, at + 4),
                ) else {
                    break;
                };
                // Include with no source, and block, leave the group; the others hold it.
                if !matches!((kind, sources), (1 | 3, 0) | (6, _)) {
                    groups.push(group);
                }
                at += 8 + usize::from(sources) * 4 + usize::from(*aux) * 4;
            }
            groups
        }
        _ => Vec::new(),
    }
}

/// Whether `dst` is a destination the relay carries: multicast, or a broadcast (`broadcast` is
/// the interface's own).
#[must_use]
pub fn carried(dst: Ipv4Addr, broadcast: Ipv4Addr) -> bool {
    dst.is_multicast() || dst.is_broadcast() || dst == broadcast
}

/// Whether replies to a datagram to `dst` must come from an address on the receiver's link, as
/// mDNS and LLMNR responders and resolvers hold them to: the link-local groups.
#[must_use]
pub fn on_link_only(dst: Ipv4Addr) -> bool {
    dst.octets()[..3] == [224, 0, 0]
}

/// Where a reply to a datagram sent to `group` reaches a session from, and with what TTL: on a
/// link-local group, from the router's address on the session's link (`link`) with the TTL of a
/// datagram that crossed no router, since mDNS and LLMNR resolvers take answers from their own
/// link alone; else from its `sender`, as a routed datagram.
#[must_use]
pub fn reply_from(group: Ipv4Addr, sender: Ipv4Addr, link: Ipv4Addr) -> (Ipv4Addr, u8) {
    if on_link_only(group) {
        (link, 255)
    } else {
        (sender, 64)
    }
}

/// Whether a session's datagram is an mDNS querier's own (to an mDNS group, from and to mDNS's
/// port), which has to leave from that port too: a responder takes a query from any other port
/// for a legacy one and answers it alone, by unicast, as no mDNS querier reads an answer.
#[must_use]
pub fn mdns(datagram: &Udp<'_>) -> bool {
    on_link_only(datagram.dst) && datagram.sport == MDNS_PORT && datagram.dport == MDNS_PORT
}

/// Whether a datagram is carried: out of a session to the server's network always, its answers and
/// announcements naming its own address included; into the sessions only where it names no
/// address of the sessions' `range`, so no session hears another's.
#[must_use]
pub fn admitted(datagram: &Udp<'_>, into_sessions: bool, range: Range) -> bool {
    !into_sessions || !names(datagram, range)
}

/// Whether a datagram names an address in `range`: as a dotted quad in its text, or, on the DNS
/// ports, in an address record; a DNS message that cannot be read is taken to.
#[must_use]
pub fn names(datagram: &Udp<'_>, range: Range) -> bool {
    if in_text(datagram.payload, range) {
        return true;
    }
    let dns = DNS_PORTS.contains(&datagram.sport) || DNS_PORTS.contains(&datagram.dport);
    dns && dns_names(datagram.payload, range).unwrap_or(true)
}

fn in_text(payload: &[u8], range: Range) -> bool {
    payload
        .split(|byte| !(byte.is_ascii_digit() || *byte == b'.'))
        .filter_map(|piece| std::str::from_utf8(piece).ok())
        .filter_map(|piece| piece.trim_matches('.').parse::<Ipv4Addr>().ok())
        .any(|found| range.contains(found))
}

/// Skip a DNS name at `at`; where it ends.
fn skip_name(message: &[u8], mut at: usize) -> Option<usize> {
    loop {
        let length = *message.get(at)?;
        match length {
            0 => return Some(at + 1),
            0xc0..=0xff => return Some(at + 2),
            _ => at += 1 + usize::from(length),
        }
    }
}

fn dns_names(message: &[u8], range: Range) -> Option<bool> {
    let questions = word(message, 4)?;
    let records =
        u32::from(word(message, 6)?) + u32::from(word(message, 8)?) + u32::from(word(message, 10)?);
    let mut at = 12;
    for _ in 0..questions {
        at = skip_name(message, at)? + 4;
    }
    for _ in 0..records {
        at = skip_name(message, at)?;
        let kind = word(message, at)?;
        let length = usize::from(word(message, at + 8)?);
        let data = message.get(at + 10..at + 10 + length)?;
        if kind == 1 && data.len() == 4 && range.contains(address(data, 0)?) {
            return Some(true);
        }
        at += 10 + length;
    }
    Some(false)
}

/// The 16-bit one's complement sum the IPv4 and UDP checksums take.
fn checksum(parts: &[&[u8]]) -> u16 {
    let mut sum = 0u32;
    for part in parts {
        for pair in part.chunks(2) {
            let high = u32::from(pair[0]) << 8;
            sum += high | pair.get(1).copied().map_or(0, u32::from);
        }
    }
    while sum >> 16 != 0 {
        sum = (sum & 0xffff) + (sum >> 16);
    }
    #[expect(clippy::cast_possible_truncation, reason = "folded to 16 bits above")]
    let folded = sum as u16;
    !folded
}

/// An IPv4 UDP packet from `src` to `dst`, its checksums filled in.
///
/// # Panics
///
/// On a payload no datagram holds.
#[must_use]
pub fn datagram(src: (Ipv4Addr, u16), dst: (Ipv4Addr, u16), ttl: u8, payload: &[u8]) -> Vec<u8> {
    let udp_length = u16::try_from(8 + payload.len()).expect("a datagram's size");
    let total = udp_length.checked_add(20).expect("a datagram's size");
    let mut packet = vec![0x45, 0];
    packet.extend(total.to_be_bytes());
    packet.extend([0, 0, 0x40, 0, ttl, 17, 0, 0]);
    packet.extend(src.0.octets());
    packet.extend(dst.0.octets());
    let header = checksum(&[&packet]);
    packet[10..12].copy_from_slice(&header.to_be_bytes());
    let mut udp = Vec::with_capacity(usize::from(udp_length));
    udp.extend(src.1.to_be_bytes());
    udp.extend(dst.1.to_be_bytes());
    udp.extend(udp_length.to_be_bytes());
    udp.extend([0, 0]);
    udp.extend(payload);
    let pseudo = [
        &src.0.octets()[..],
        &dst.0.octets(),
        &[0, 17],
        &udp_length.to_be_bytes(),
    ]
    .concat();
    let sum = match checksum(&[&pseudo, &udp]) {
        0 => 0xffff,
        sum => sum,
    };
    udp[6..8].copy_from_slice(&sum.to_be_bytes());
    packet.extend(udp);
    packet
}

/// An `IGMPv3` general query from `src` to all hosts, with the router alert option, which has the
/// members of every group on the link report them: to version 2's the router's own report of a
/// group would keep the others on the link from theirs.
#[must_use]
pub fn general_query(src: Ipv4Addr) -> Vec<u8> {
    let mut packet = vec![0x46, 0xc0, 0, 36, 0, 0, 0x40, 0, 1, 2, 0, 0];
    packet.extend(src.octets());
    packet.extend([224, 0, 0, 1]);
    packet.extend([0x94, 0x04, 0, 0]);
    let header = checksum(&[&packet]);
    packet[10..12].copy_from_slice(&header.to_be_bytes());
    // 10 s to answer in, of any group, and how often it is asked: twice over, every 60 s.
    let mut igmp = vec![0x11, 100, 0, 0, 0, 0, 0, 0, 2, 60, 0, 0];
    let sum = checksum(&[&igmp]);
    igmp[2..4].copy_from_slice(&sum.to_be_bytes());
    packet.extend(igmp);
    packet
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sessions() -> Range {
        Range::parse("10.232.0.0/16").expect("a range")
    }

    #[test]
    fn a_datagram_of_another_servers_session_is_told_by_its_mark() {
        let from = (Ipv4Addr::new(10, 0, 0, 3), 5353);
        let mut packet = datagram(from, (WELL_KNOWN[1], 5353), 1, b"hello");
        assert!(!from_session(&packet));
        // The two bits of congestion notification beside it are the network's.
        for bits in 0..4 {
            packet[1] = FROM_SESSION << 2 | bits;
            assert!(from_session(&packet));
        }
        assert!(!from_session(&[]));
    }

    #[test]
    fn a_range_holds_its_addresses_alone() {
        assert!(sessions().contains(Ipv4Addr::new(10, 232, 7, 9)));
        assert!(!sessions().contains(Ipv4Addr::new(10, 233, 0, 1)));
        assert_eq!(Range::parse("10.232.0.5/16"), Range::parse("10.232.0.0/16"));
        assert_eq!(Range::parse("10.232.0.0/33"), None);
    }

    #[test]
    fn a_datagram_built_is_the_datagram_read() {
        let built = datagram(
            (Ipv4Addr::new(172, 18, 0, 5), 1900),
            (Ipv4Addr::new(239, 255, 255, 250), 1900),
            4,
            b"M-SEARCH * HTTP/1.1\r\n",
        );
        assert_eq!(checksum(&[&built[..20]]), 0, "the header's checksum holds");
        let read = udp(&built).expect("a datagram");
        assert_eq!(
            read,
            Udp {
                src: Ipv4Addr::new(172, 18, 0, 5),
                dst: Ipv4Addr::new(239, 255, 255, 250),
                ttl: 4,
                sport: 1900,
                dport: 1900,
                payload: b"M-SEARCH * HTTP/1.1\r\n",
            }
        );
        let pseudo = [&built[12..20], &[0, 17], &built[24..26]].concat();
        assert_eq!(
            checksum(&[&pseudo, &built[20..]]),
            0,
            "the UDP checksum holds"
        );
        let mut fragment = built;
        fragment[6] = 0x20;
        assert_eq!(udp(&fragment), None, "a fragment is not relayed");
    }

    #[test]
    fn igmp_reports_of_every_version_name_their_groups() {
        let header = |body: &[u8]| {
            let mut packet = vec![
                0x45, 0, 0, 0, 0, 0, 0, 0, 1, 2, 0, 0, 10, 232, 0, 20, 224, 0, 0, 22,
            ];
            let total = u16::try_from(20 + body.len()).expect("a size");
            packet[2..4].copy_from_slice(&total.to_be_bytes());
            packet.extend(body);
            packet
        };
        let group = [239, 1, 2, 3];
        let v2 = header(&[[0x16, 0, 0, 0].as_slice(), &group].concat());
        assert_eq!(joined(&v2), [Ipv4Addr::new(239, 1, 2, 3)]);
        // Two records: an exclude-mode join of 239.1.2.3, and a leave (include, no source) of 239.9.9.9.
        let v3 = header(
            &[
                [0x22, 0, 0, 0, 0, 0, 0, 2].as_slice(),
                &[2, 0, 0, 0],
                &group,
                &[3, 0, 0, 0, 239, 9, 9, 9],
            ]
            .concat(),
        );
        assert_eq!(joined(&v3), [Ipv4Addr::new(239, 1, 2, 3)]);
        let query = general_query(Ipv4Addr::new(10, 232, 0, 2));
        assert_eq!(joined(&query), Vec::<Ipv4Addr>::new());
        // Twelve bytes and more is version 3's, its length and both its sums in order.
        assert_eq!((query.len(), word(&query, 2)), (36, Some(36)));
        assert_eq!(
            (checksum(&[&query[..24]]), checksum(&[&query[24..]])),
            (0, 0)
        );
    }

    #[test]
    fn multicast_and_broadcast_are_carried_and_unicast_is_not() {
        let own = Ipv4Addr::new(10, 232, 0, 31);
        assert!(carried(Ipv4Addr::new(224, 0, 0, 251), own));
        assert!(carried(Ipv4Addr::BROADCAST, own));
        assert!(carried(own, own));
        assert!(!carried(Ipv4Addr::new(10, 232, 0, 3), own));
        assert!(on_link_only(Ipv4Addr::new(224, 0, 0, 251)));
        assert!(!on_link_only(Ipv4Addr::new(239, 255, 255, 250)));
    }

    /// An mDNS response holding one address record of `address` for `host.local`.
    #[test]
    fn link_local_replies_come_from_the_routers_address_on_the_link() {
        let (sender, link) = (Ipv4Addr::new(172, 18, 0, 5), Ipv4Addr::new(10, 232, 0, 2));
        for group in [Ipv4Addr::new(224, 0, 0, 251), Ipv4Addr::new(224, 0, 0, 252)] {
            assert_eq!(reply_from(group, sender, link), (link, 255));
        }
        for group in [
            Ipv4Addr::new(239, 255, 255, 250),
            Ipv4Addr::new(239, 255, 255, 253),
            Ipv4Addr::new(172, 18, 255, 255),
        ] {
            assert_eq!(reply_from(group, sender, link), (sender, 64));
        }
    }

    #[test]
    fn an_mdns_query_is_one_from_and_to_its_port_on_its_group() {
        let query = |sport, dst, dport| Udp {
            src: Ipv4Addr::new(10, 232, 0, 17),
            dst,
            ttl: 255,
            sport,
            dport,
            payload: &[],
        };
        let group = Ipv4Addr::new(224, 0, 0, 251);
        assert!(mdns(&query(MDNS_PORT, group, MDNS_PORT)));
        assert!(!mdns(&query(40000, group, MDNS_PORT)), "a legacy query");
        assert!(!mdns(&query(
            MDNS_PORT,
            Ipv4Addr::new(239, 255, 255, 250),
            MDNS_PORT
        )));
    }

    #[test]
    fn a_sessions_answer_goes_out_and_never_into_another_session() {
        let range = Range::parse("10.232.0.0/16").expect("a range");
        let answer = mdns_answer([10, 232, 0, 16]);
        let datagram = Udp {
            src: Ipv4Addr::new(10, 232, 0, 16),
            dst: Ipv4Addr::new(224, 0, 0, 251),
            ttl: 255,
            sport: MDNS_PORT,
            dport: MDNS_PORT,
            payload: &answer,
        };
        assert!(
            admitted(&datagram, false, range),
            "out to the server's network"
        );
        assert!(!admitted(&datagram, true, range), "never into a session's");
        let server = mdns_answer([172, 18, 0, 5]);
        let datagram = Udp {
            src: Ipv4Addr::new(172, 18, 0, 5),
            payload: &server,
            ..datagram
        };
        assert!(
            admitted(&datagram, true, range),
            "the server network's own, in"
        );
    }

    fn mdns_answer(address: [u8; 4]) -> Vec<u8> {
        let mut message = vec![0, 0, 0x84, 0, 0, 0, 0, 1, 0, 0, 0, 0];
        message.extend([
            4, b'h', b'o', b's', b't', 5, b'l', b'o', b'c', b'a', b'l', 0,
        ]);
        message.extend([0, 1, 0x80, 1, 0, 0, 0, 120, 0, 4]);
        message.extend(address);
        message
    }

    #[test]
    fn a_datagram_naming_a_sessions_address_is_known_in_records_and_in_text() {
        let as_mdns = |payload: &[u8]| {
            let read = Udp {
                src: Ipv4Addr::new(172, 18, 0, 5),
                dst: Ipv4Addr::new(224, 0, 0, 251),
                ttl: 255,
                sport: 5353,
                dport: 5353,
                payload,
            };
            names(&read, sessions())
        };
        assert!(as_mdns(&mdns_answer([10, 232, 0, 20])));
        assert!(!as_mdns(&mdns_answer([172, 18, 0, 5])));
        assert!(
            as_mdns(&[0, 0, 0x84]),
            "a message that cannot be read is not passed on"
        );
        let ssdp = |text: &str| {
            names(
                &Udp {
                    src: Ipv4Addr::new(10, 232, 0, 20),
                    dst: Ipv4Addr::new(239, 255, 255, 250),
                    ttl: 4,
                    sport: 1900,
                    dport: 1900,
                    payload: text.as_bytes(),
                },
                sessions(),
            )
        };
        assert!(ssdp(
            "NOTIFY * HTTP/1.1\r\nLOCATION: http://10.232.0.20:8080/desc.xml\r\n"
        ));
        assert!(!ssdp(
            "NOTIFY * HTTP/1.1\r\nLOCATION: http://172.18.0.5:8080/desc.xml\r\n"
        ));
        assert!(!ssdp("M-SEARCH * HTTP/1.1\r\nST: ssdp:all\r\nMX: 2\r\n"));
    }
}
