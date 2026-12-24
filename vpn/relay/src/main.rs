// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The UDP broadcast and multicast of a node's router (`sealskin-relay <egress> <sessions>`):
//! what crossed the server's Docker network while sessions sat on it, carried between each
//! session's network and the server's, and never from one session's network to another's.
//!
//! A datagram a session sends to a multicast group or a broadcast address goes out on the
//! server's network from the router's address there, from the same port where it is free (an mDNS
//! query from mDNS's port always, one socket for every session's), and the unicast replies to it
//! come back to the session from the address that sent them, or from the router's own on the
//! session's link where it went to a link-local group (mDNS, LLMNR). What a session sends goes to
//! the server's network alone, its answers and announcements naming its own address included, as
//! they reached the server's network when they shared it.
//!
//! A datagram sent on the server's network goes into every session's network, from the address
//! that sent it, or on a link-local group from the router's own on the session's link, whose
//! responders (mDNS, LLMNR) answer their link alone; their unicast answers reach a socket of the
//! router's on that link alone, and go back out to the querier from the router's address on the
//! server's network. A datagram coming into the sessions that names an address of the sessions'
//! range is not carried, so no session hears another's answers or announcements; the sessions
//! answer the rest as any datagram, through the router.
//! Groups beyond the well-known ones follow the IGMP reports of each link, which a general query
//! every minute draws out: the router joins a session's on its network and the server's, and one of
//! the server's network on every session's, so a bridge that snoops IGMP hands their traffic to
//! the router, and leaves a group that is reported no more.

mod packet;

use std::collections::{HashMap, HashSet};
use std::io;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket};
use std::os::fd::{AsRawFd as _, FromRawFd as _, OwnedFd, RawFd};
use std::time::{Duration, Instant};

use packet::Range;

/// How often the interfaces are read again, as session networks are joined and left.
const REFRESH: Duration = Duration::from_secs(2);
/// How often each link is asked which groups it holds.
const QUERY: Duration = Duration::from_secs(60);
/// How long a session's datagram waits for its replies.
const IDLE: Duration = Duration::from_secs(60);
/// Groups one reporter ([`Reported`]) has the relay follow at a time: a session makes them up, and
/// the relay is every session's.
const GROUPS: usize = 32;
/// Reporters heard on a link beyond which no other is.
const REPORTERS: usize = 64;
/// How long a group is followed past its last report: three queries, and the time to answer one.
const HELD: Duration = Duration::from_secs(190);
/// Senders of one link whose replies are waited for on another, which a session makes up too.
const KEPT: usize = 256;
/// `PACKET_BROADCAST` and `PACKET_MULTICAST`: frames that came in to every host of a link.
const ARRIVED: [u8; 2] = [1, 2];

fn checked(result: libc::c_int) -> io::Result<libc::c_int> {
    if result < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(result)
    }
}

/// An owned descriptor of `socket(domain, kind, protocol)`.
fn socket(domain: libc::c_int, kind: libc::c_int, protocol: libc::c_int) -> io::Result<OwnedFd> {
    // SAFETY: socket(2) takes no pointer, and a descriptor it returns is ours alone.
    let fd = checked(unsafe { libc::socket(domain, kind | libc::SOCK_CLOEXEC, protocol) })?;
    // SAFETY: fd was just opened and is owned nowhere else.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

fn option<T>(fd: RawFd, level: libc::c_int, name: libc::c_int, value: &T) -> io::Result<()> {
    let size = libc::socklen_t::try_from(size_of::<T>()).unwrap_or(0);
    // SAFETY: value points at size bytes of a live T for the length of the call.
    checked(unsafe { libc::setsockopt(fd, level, name, std::ptr::from_ref(value).cast(), size) })
        .map(drop)
}

/// A socket that holds `group` on the link of `address` until it is dropped: one for each, since
/// the kernel gives a socket 20 (`igmp_max_memberships`), and unbound, so it takes no port.
fn membership(group: Ipv4Addr, address: Ipv4Addr) -> io::Result<UdpSocket> {
    let member = UdpSocket::from(socket(libc::AF_INET, libc::SOCK_DGRAM, 0)?);
    member.join_multicast_v4(&group, &address)?;
    Ok(member)
}

fn sockaddr(address: Ipv4Addr) -> libc::sockaddr_in {
    // SAFETY: an all-zero sockaddr_in is a valid value.
    let mut found: libc::sockaddr_in = unsafe { std::mem::zeroed() };
    found.sin_family = libc::sa_family_t::try_from(libc::AF_INET).unwrap_or(0);
    found.sin_addr.s_addr = u32::from(address).to_be();
    found
}

/// A link the router is on.
struct Link {
    name: String,
    address: Ipv4Addr,
    broadcast: Ipv4Addr,
    /// Sends whole IPv4 packets out of this link alone.
    raw: OwnedFd,
    /// The groups held on this link; none for one the kernel refused, which is not asked again.
    joined: HashMap<Ipv4Addr, Option<UdpSocket>>,
}

impl Link {
    fn new(name: &str, address: Ipv4Addr, broadcast: Ipv4Addr) -> io::Result<Self> {
        let raw = socket(libc::AF_INET, libc::SOCK_RAW, libc::IPPROTO_RAW)?;
        let mut device = [0u8; libc::IFNAMSIZ];
        let length = name.len().min(libc::IFNAMSIZ - 1);
        device[..length].copy_from_slice(&name.as_bytes()[..length]);
        option(
            raw.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_BINDTODEVICE,
            &device,
        )?;
        option(raw.as_raw_fd(), libc::SOL_SOCKET, libc::SO_BROADCAST, &1i32)?;
        Ok(Self {
            name: name.to_owned(),
            address,
            broadcast,
            raw,
            joined: HashMap::new(),
        })
    }

    fn join(&mut self, group: Ipv4Addr) {
        if self.joined.contains_key(&group) {
            return;
        }
        let member = membership(group, self.address);
        if let Err(error) = &member {
            eprintln!(
                "[sealskin-relay] {}: cannot join {group}: {error}",
                self.name
            );
        }
        self.joined.insert(group, member.ok());
    }

    /// Hold `groups` and no other.
    fn hold(&mut self, groups: &HashSet<Ipv4Addr>) {
        self.joined.retain(|group, _| groups.contains(group));
        for group in groups {
            self.join(*group);
        }
    }

    fn send(&self, packet: &[u8], to: Ipv4Addr) {
        let address = sockaddr(to);
        let size = libc::socklen_t::try_from(size_of::<libc::sockaddr_in>()).unwrap_or(0);
        // SAFETY: packet and address are live for the call and their lengths are theirs.
        let sent = unsafe {
            libc::sendto(
                self.raw.as_raw_fd(),
                packet.as_ptr().cast(),
                packet.len(),
                0,
                std::ptr::from_ref(&address).cast(),
                size,
            )
        };
        if sent < 0 {
            eprintln!(
                "[sealskin-relay] {}: {}",
                self.name,
                io::Error::last_os_error()
            );
        }
    }
}

/// The IPv4 links of this namespace but loopback: index, name, address, broadcast.
fn links() -> Vec<(i32, String, Ipv4Addr, Ipv4Addr)> {
    let mut found = Vec::new();
    let mut list = std::mem::MaybeUninit::<*mut libc::ifaddrs>::uninit();
    // SAFETY: getifaddrs fills list, which freeifaddrs releases below.
    if unsafe { libc::getifaddrs(list.as_mut_ptr()) } != 0 {
        return found;
    }
    // SAFETY: getifaddrs returned 0, so it wrote list.
    let list = unsafe { list.assume_init() };
    let mut entry = list;
    // SAFETY: entry is null or a node of the list getifaddrs returned, live until freeifaddrs.
    while let Some(item) = unsafe { entry.as_ref() } {
        entry = item.ifa_next;
        if item.ifa_addr.is_null() || item.ifa_netmask.is_null() {
            continue;
        }
        // SAFETY: ifa_addr is non-null and points at a sockaddr.
        if i32::from(unsafe { (*item.ifa_addr).sa_family }) != libc::AF_INET {
            continue;
        }
        // SAFETY: an AF_INET address and its netmask are sockaddr_in.
        let (address, mask) = unsafe {
            (
                (*item.ifa_addr.cast::<libc::sockaddr_in>()).sin_addr.s_addr,
                (*item.ifa_netmask.cast::<libc::sockaddr_in>())
                    .sin_addr
                    .s_addr,
            )
        };
        // SAFETY: ifa_name is a NUL-terminated string.
        let name = unsafe { std::ffi::CStr::from_ptr(item.ifa_name) }
            .to_string_lossy()
            .into_owned();
        // SAFETY: if_nametoindex reads the NUL-terminated name.
        let index = i32::try_from(unsafe { libc::if_nametoindex(item.ifa_name) }).unwrap_or(0);
        if name == "lo" || index == 0 {
            continue;
        }
        let address = Ipv4Addr::from(u32::from_be(address));
        let broadcast = Ipv4Addr::from(u32::from(address) | !u32::from_be(mask));
        found.push((index, name, address, broadcast));
    }
    // SAFETY: list came from getifaddrs and is released once.
    unsafe { libc::freeifaddrs(list) };
    found
}

/// A datagram carried from one side to the other, and the socket its unicast replies reach: on the
/// server's network for a session's, or on a session's network for one the server's network sent
/// to a link-local group.
struct Pending {
    /// The link whose router address the socket holds.
    at: i32,
    /// Where the datagram went: a group, or a broadcast address.
    group: Ipv4Addr,
    /// Who sent from this socket's side, by link, and when each last did: one, but for mDNS's
    /// port, which every querier sends from.
    clients: Vec<(i32, SocketAddrV4, Instant)>,
    /// Whether this is the one socket on mDNS's port of its link.
    mdns: bool,
    socket: UdpSocket,
}

/// The groups each reporter named, and when each last was: a session's link as a whole, whose
/// session can send from any address, or an address on the server's network, where the router of
/// another server names what all of its sessions do.
#[derive(Default)]
struct Reported(HashMap<(i32, Ipv4Addr), HashMap<Ipv4Addr, Instant>>);

impl Reported {
    /// Note a report of `group` by `from`; whether it has it followed from now on.
    fn add(&mut self, from: (i32, Ipv4Addr), group: Ipv4Addr, now: Instant) -> bool {
        if !group.is_multicast() || packet::WELL_KNOWN.contains(&group) {
            return false;
        }
        let others = self.0.keys().filter(|(link, _)| *link == from.0).count();
        if others >= REPORTERS && !self.0.contains_key(&from) {
            return false;
        }
        let held = self.0.entry(from).or_default();
        let known = held.contains_key(&group);
        if known || held.len() < GROUPS {
            held.insert(group, now);
        }
        !known && held.contains_key(&group)
    }

    /// Forget what no report named for [`HELD`], and the links that are gone.
    fn expire(&mut self, links: &HashSet<i32>, now: Instant) {
        self.0.retain(|(link, _), held| {
            held.retain(|_, last| now.saturating_duration_since(*last) < HELD);
            links.contains(link) && !held.is_empty()
        });
    }

    /// The groups to hold on `link`: the well-known ones, and those [`holds`] says it has to.
    fn wanted(&self, link: i32, egress: Option<i32>) -> HashSet<Ipv4Addr> {
        self.0
            .iter()
            .filter(|((from, _), _)| holds(link, *from, egress))
            .flat_map(|(_, held)| held.keys().copied())
            .chain(packet::WELL_KNOWN)
            .collect()
    }
}

/// Whether the router joins on `link` what `from` reported: a session's on its own network, where
/// it may send to it too, and on `egress`, the server's; `egress`'s on every session's alone, or
/// the routers of two servers on it would draw each other's reports out for good.
fn holds(link: i32, from: i32, egress: Option<i32>) -> bool {
    if Some(link) == egress {
        from != link
    } else {
        from == link || Some(from) == egress
    }
}

/// What the relay holds while it runs.
struct Relay {
    egress: String,
    sessions: Range,
    links: HashMap<i32, Link>,
    reported: Reported,
    pending: Vec<Pending>,
}

impl Relay {
    fn refresh(&mut self) {
        let now = links();
        self.links
            .retain(|index, _| now.iter().any(|(found, ..)| found == index));
        for (index, name, address, broadcast) in now {
            if self.links.contains_key(&index) {
                continue;
            }
            match Link::new(&name, address, broadcast) {
                Ok(link) => {
                    self.links.insert(index, link);
                }
                Err(error) => eprintln!("[sealskin-relay] {name}: {error}"),
            }
        }
        let held: HashSet<i32> = self.links.keys().copied().collect();
        self.reported.expire(&held, Instant::now());
        let egress = self.egress();
        for (index, link) in &mut self.links {
            link.hold(&self.reported.wanted(*index, egress));
        }
        for pending in &mut self.pending {
            pending
                .clients
                .retain(|(link, _, last)| held.contains(link) && last.elapsed() < IDLE);
        }
        self.pending
            .retain(|pending| held.contains(&pending.at) && !pending.clients.is_empty());
    }

    /// The link on the server's network.
    fn egress(&self) -> Option<i32> {
        self.links
            .iter()
            .find(|(_, link)| link.name == self.egress)
            .map(|(index, _)| *index)
    }

    fn query(&self) {
        for link in self.links.values() {
            link.send(
                &packet::general_query(link.address),
                Ipv4Addr::new(224, 0, 0, 1),
            );
        }
    }

    fn arrived(&mut self, bytes: &[u8], index: i32) {
        let groups = packet::joined(bytes);
        if !groups.is_empty() {
            let egress = self.egress();
            let from = if Some(index) == egress {
                packet::source(bytes)
            } else {
                None
            };
            let from = (index, from.unwrap_or(Ipv4Addr::UNSPECIFIED));
            for group in groups {
                if self.reported.add(from, group, Instant::now()) {
                    for (at, link) in &mut self.links {
                        if holds(*at, index, egress) {
                            link.join(group);
                        }
                    }
                }
            }
            return;
        }
        let Some(datagram) = packet::udp(bytes) else {
            return;
        };
        let Some(from) = self.links.get(&index) else {
            return;
        };
        if !packet::carried(datagram.dst, from.broadcast) {
            return;
        }
        if from.name != self.egress {
            self.out(&datagram, index);
            return;
        }
        if packet::from_session(bytes) {
            return;
        }
        if !packet::admitted(&datagram, true, self.sessions) {
            return;
        }
        let querier = SocketAddrV4::new(datagram.src, datagram.sport);
        let into: Vec<(i32, Ipv4Addr, Ipv4Addr)> = self
            .links
            .iter()
            .filter(|(_, link)| link.name != self.egress)
            .map(|(at, link)| (*at, link.address, link.broadcast))
            .collect();
        for (at, address, broadcast) in into {
            let to = if datagram.dst.is_multicast() || datagram.dst.is_broadcast() {
                datagram.dst
            } else {
                broadcast
            };
            let (src, sport) = if packet::on_link_only(to) {
                let port = self
                    .socket(at, address, &datagram, (index, querier))
                    .and_then(|found| self.pending[found].socket.local_addr().ok())
                    .map_or(datagram.sport, |local| local.port());
                (address, port)
            } else {
                (datagram.src, datagram.sport)
            };
            let built = packet::datagram(
                (src, sport),
                (to, datagram.dport),
                datagram.ttl.max(1),
                datagram.payload,
            );
            if let Some(link) = self.links.get(&at) {
                link.send(&built, to);
            }
        }
    }

    /// The socket on the router's `address` of link `at` that the replies to `datagram`, sent by
    /// `client` (its link and address), come back to: mDNS's one where it is an mDNS querier's,
    /// else the client's own, made where there is none, on the datagram's own port where it is
    /// free; its index in `pending`, none where the client's link has [`KEPT`] waiting there.
    fn socket(
        &mut self,
        at: i32,
        address: Ipv4Addr,
        datagram: &packet::Udp<'_>,
        client: (i32, SocketAddrV4),
    ) -> Option<usize> {
        let mdns = packet::mdns(datagram);
        let found = self
            .pending
            .iter()
            .position(|pending| pending.at == at && mdns && pending.mdns)
            .or_else(|| {
                self.pending.iter().position(|pending| {
                    pending.at == at
                        && pending
                            .clients
                            .iter()
                            .any(|(from, sent, _)| (*from, *sent) == client)
                })
            });
        let known = found.is_some_and(|found| {
            self.pending[found]
                .clients
                .iter()
                .any(|(from, sent, _)| (*from, *sent) == client)
        });
        if !known && self.waiting(at, client.0) >= KEPT {
            return None;
        }
        let found = if let Some(found) = found {
            found
        } else {
            let socket = UdpSocket::bind((address, datagram.sport))
                .or_else(|_| UdpSocket::bind((address, 0)))
                .ok()?;
            let _ = socket.set_broadcast(true);
            let _ = socket.set_multicast_loop_v4(false);
            let _ = socket.set_nonblocking(true);
            let interface = libc::in_addr {
                s_addr: u32::from(address).to_be(),
            };
            let _ = option(
                socket.as_raw_fd(),
                libc::IPPROTO_IP,
                libc::IP_MULTICAST_IF,
                &interface,
            );
            let mdns = mdns
                && socket
                    .local_addr()
                    .is_ok_and(|local| local.port() == packet::MDNS_PORT);
            self.pending.push(Pending {
                at,
                group: datagram.dst,
                clients: Vec::new(),
                mdns,
                socket,
            });
            self.pending.len() - 1
        };
        let pending = &mut self.pending[found];
        let now = Instant::now();
        if let Some(known) = pending
            .clients
            .iter_mut()
            .find(|(from, sent, _)| (*from, *sent) == client)
        {
            known.2 = now;
        } else {
            pending.clients.push((client.0, client.1, now));
        }
        Some(found)
    }

    /// How many senders on `link` replies are waited for on link `at`: one on the server's
    /// network is carried to every session's, and counts once on each.
    fn waiting(&self, at: i32, link: i32) -> usize {
        self.pending
            .iter()
            .filter(|pending| pending.at == at)
            .flat_map(|pending| &pending.clients)
            .filter(|(from, ..)| *from == link)
            .count()
    }

    /// A session's datagram on the server's network, from the router's address there.
    fn out(&mut self, datagram: &packet::Udp<'_>, link: i32) {
        let Some((at, address, broadcast)) = self
            .links
            .iter()
            .find(|(_, found)| found.name == self.egress)
            .map(|(at, egress)| (*at, egress.address, egress.broadcast))
        else {
            return;
        };
        let client = SocketAddrV4::new(datagram.src, datagram.sport);
        let Some(found) = self.socket(at, address, datagram, (link, client)) else {
            return;
        };
        let pending = &self.pending[found];
        let _ = option(
            pending.socket.as_raw_fd(),
            libc::IPPROTO_IP,
            libc::IP_TOS,
            &(i32::from(packet::FROM_SESSION) << 2),
        );
        let _ = pending
            .socket
            .set_multicast_ttl_v4(u32::from(datagram.ttl.max(1)));
        let to = if datagram.dst.is_multicast() || datagram.dst.is_broadcast() {
            datagram.dst
        } else {
            broadcast
        };
        if let Err(error) = pending
            .socket
            .send_to(datagram.payload, (to, datagram.dport))
        {
            eprintln!("[sealskin-relay] to {to}: {error}");
        }
    }

    /// The unicast replies to what was carried, each back to whoever sent from its socket's side
    /// ([`packet::reply_from`]); one into a session's network that names an address of the
    /// sessions' range is not carried.
    fn replies(&mut self, buffer: &mut [u8]) {
        for pending in &self.pending {
            while let Ok((length, SocketAddr::V4(sender))) = pending.socket.recv_from(buffer) {
                for (link, client, _) in &pending.clients {
                    let Some(link) = self.links.get(link) else {
                        continue;
                    };
                    let (src, ttl) = packet::reply_from(pending.group, *sender.ip(), link.address);
                    let reply = packet::Udp {
                        src,
                        dst: *client.ip(),
                        ttl,
                        sport: sender.port(),
                        dport: client.port(),
                        payload: &buffer[..length],
                    };
                    if !packet::admitted(&reply, link.name != self.egress, self.sessions) {
                        continue;
                    }
                    let built = packet::datagram(
                        (reply.src, reply.sport),
                        (reply.dst, reply.dport),
                        reply.ttl,
                        reply.payload,
                    );
                    link.send(&built, reply.dst);
                }
            }
        }
    }
}

/// The frames of every link, as IPv4 packets with the link and how they arrived.
fn receive(fd: RawFd, buffer: &mut [u8]) -> Option<(usize, i32, u8)> {
    // SAFETY: an all-zero sockaddr_ll is a valid value.
    let mut from: libc::sockaddr_ll = unsafe { std::mem::zeroed() };
    let mut size = libc::socklen_t::try_from(size_of::<libc::sockaddr_ll>()).unwrap_or(0);
    // SAFETY: buffer and from are live and their lengths are given.
    let length = unsafe {
        libc::recvfrom(
            fd,
            buffer.as_mut_ptr().cast(),
            buffer.len(),
            libc::MSG_DONTWAIT,
            std::ptr::from_mut(&mut from).cast(),
            &raw mut size,
        )
    };
    let length = usize::try_from(length).ok()?;
    Some((length, from.sll_ifindex, from.sll_pkttype))
}

fn main() {
    let mut args = std::env::args().skip(1);
    let (Some(egress), Some(sessions)) =
        (args.next(), args.next().as_deref().and_then(Range::parse))
    else {
        eprintln!("usage: sealskin-relay <egress interface> <sessions' range>");
        std::process::exit(2);
    };
    let protocol = i32::from(u16::try_from(libc::ETH_P_IP).unwrap_or(0).to_be());
    let packets = match socket(libc::AF_PACKET, libc::SOCK_DGRAM, protocol) {
        Ok(fd) => fd,
        Err(error) => {
            eprintln!("[sealskin-relay] cannot read the links: {error}");
            std::process::exit(1);
        }
    };
    let mut relay = Relay {
        egress,
        sessions,
        links: HashMap::new(),
        reported: Reported::default(),
        pending: Vec::new(),
    };
    let (mut refreshed, mut queried) = (None::<Instant>, None::<Instant>);
    let mut buffer = vec![0u8; 65536];
    loop {
        if refreshed.is_none_or(|at| at.elapsed() >= REFRESH) {
            relay.refresh();
            refreshed = Some(Instant::now());
        }
        if queried.is_none_or(|at| at.elapsed() >= QUERY) {
            relay.query();
            queried = Some(Instant::now());
        }
        let mut polled = vec![libc::pollfd {
            fd: packets.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        }];
        polled.extend(relay.pending.iter().map(|pending| libc::pollfd {
            fd: pending.socket.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        }));
        let count = libc::nfds_t::try_from(polled.len()).unwrap_or(0);
        // SAFETY: polled holds count live pollfd for the call.
        unsafe { libc::poll(polled.as_mut_ptr(), count, 500) };
        while let Some((length, index, kind)) = receive(packets.as_raw_fd(), &mut buffer) {
            if ARRIVED.contains(&kind) {
                relay.arrived(&buffer[..length], index);
            }
        }
        relay.replies(&mut buffer);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ANY: Ipv4Addr = Ipv4Addr::UNSPECIFIED;

    fn relay() -> Relay {
        Relay {
            egress: "eth0".into(),
            sessions: Range::parse("10.232.0.0/16").expect("a range"),
            links: HashMap::new(),
            reported: Reported::default(),
            pending: Vec::new(),
        }
    }

    /// An `IGMPv2` report of `group`.
    fn report(group: Ipv4Addr) -> Vec<u8> {
        let mut packet = vec![0x45, 0, 0, 28, 0, 0, 0, 0, 1, 2, 0, 0, 10, 232, 0, 17];
        packet.extend(group.octets());
        packet.extend([0x16, 0, 0, 0]);
        packet.extend(group.octets());
        packet
    }

    #[test]
    fn a_session_that_reports_every_group_leaves_the_others_theirs() {
        let mut relay = relay();
        let group = Ipv4Addr::new(239, 1, 2, 3);
        relay.arrived(&report(Ipv4Addr::new(10, 0, 0, 1)), 1);
        assert!(relay.reported.0.values().all(HashMap::is_empty));
        for at in 0..2000u32 {
            let made = u32::from(Ipv4Addr::new(239, 9, 0, 0)) + at;
            relay.arrived(&report(Ipv4Addr::from(made)), 1);
        }
        assert_eq!(relay.reported.0[&(1, ANY)].len(), GROUPS);
        relay.arrived(&report(group), 2);
        assert!(relay.reported.0[&(2, ANY)].contains_key(&group));
    }

    #[test]
    fn another_servers_router_leaves_the_rest_of_the_servers_network_theirs() {
        let mut reported = Reported::default();
        let (now, router) = (Instant::now(), Ipv4Addr::new(10, 0, 0, 3));
        for last in 0..100 {
            reported.add((9, router), Ipv4Addr::new(239, 9, 0, last), now);
        }
        assert_eq!(reported.0[&(9, router)].len(), GROUPS);
        let group = Ipv4Addr::new(239, 1, 2, 3);
        for last in 4..=255 {
            reported.add((9, Ipv4Addr::new(10, 0, 0, last)), group, now);
        }
        assert!(reported.wanted(1, Some(9)).contains(&group));
        assert_eq!(reported.0.len(), REPORTERS);
        assert!(reported.add((1, ANY), group, now), "a link has its own");
    }

    #[test]
    fn a_group_nobody_reports_any_more_makes_room_for_another() {
        let mut reported = Reported::default();
        let (start, links) = (Instant::now(), HashSet::from([1, 2]));
        let group = |last| Ipv4Addr::new(239, 1, 2, last);
        for last in 0..32 {
            assert!(reported.add((1, ANY), group(last), start));
        }
        let later = start + HELD / 2;
        assert!(!reported.add((1, ANY), group(0), later), "followed already");
        assert!(!reported.add((1, ANY), group(99), later), "no room");
        reported.expire(&links, start + HELD);
        assert_eq!(reported.0[&(1, ANY)].len(), 1);
        assert!(reported.add((1, ANY), group(99), start + HELD));
        reported.expire(&HashSet::from([2]), start + HELD);
        assert!(reported.0.is_empty(), "the link is gone");
    }

    #[test]
    fn a_group_is_held_where_it_has_to_be_and_nowhere_else() {
        let mut reported = Reported::default();
        let (ours, theirs) = (Ipv4Addr::new(239, 1, 1, 1), Ipv4Addr::new(239, 2, 2, 2));
        reported.add((1, ANY), ours, Instant::now());
        reported.add((9, Ipv4Addr::new(10, 0, 0, 5)), theirs, Instant::now());
        for (link, held) in [(1, vec![ours, theirs]), (2, vec![theirs]), (9, vec![ours])] {
            let mut wanted = reported.wanted(link, Some(9));
            for known in packet::WELL_KNOWN {
                assert!(wanted.remove(&known), "{link}");
            }
            assert_eq!(wanted, held.into_iter().collect(), "{link}");
        }
    }

    #[test]
    fn a_link_holds_more_groups_than_the_kernel_gives_a_socket() {
        let held: Vec<UdpSocket> = (0..100)
            .map(|last| membership(Ipv4Addr::new(239, 1, 2, last), Ipv4Addr::LOCALHOST))
            .collect::<io::Result<_>>()
            .expect("every group");
        assert_eq!(held[0].local_addr().expect("an address").port(), 0);
    }

    #[test]
    fn a_session_that_sends_from_every_port_leaves_the_others_theirs() {
        let mut relay = relay();
        let ask = |relay: &mut Relay, link: i32, port: u16| {
            let from = Ipv4Addr::new(10, 232, 0, 17);
            let datagram = packet::Udp {
                src: from,
                dst: Ipv4Addr::new(239, 255, 255, 250),
                ttl: 1,
                // Any free port of this host's.
                sport: 0,
                dport: 1900,
                payload: b"",
            };
            let client = (link, SocketAddrV4::new(from, port));
            relay.socket(9, Ipv4Addr::LOCALHOST, &datagram, client)
        };
        for port in 1..1000 {
            ask(&mut relay, 1, port);
        }
        assert_eq!(relay.pending.len(), KEPT);
        assert_eq!(ask(&mut relay, 1, 5), Some(4), "one it waits for already");
        assert_eq!(ask(&mut relay, 1, 2000), None);
        assert_eq!(ask(&mut relay, 2, 2000), Some(KEPT));
    }

    #[test]
    fn a_querier_of_the_servers_network_is_answered_from_every_session_of_many() {
        let mut relay = relay();
        let from = Ipv4Addr::new(10, 0, 0, 5);
        let query = packet::Udp {
            src: from,
            dst: Ipv4Addr::new(224, 0, 0, 252),
            ttl: 1,
            sport: 0,
            dport: 5355,
            payload: b"",
        };
        for at in 10..310 {
            let client = (1, SocketAddrV4::new(from, 40000));
            let found = relay.socket(at, Ipv4Addr::LOCALHOST, &query, client);
            assert!(found.is_some(), "session network {at}");
        }
    }
}
