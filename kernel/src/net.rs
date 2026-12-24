//! H10 — Networking for user processes, written for IRON OS.
//!
//! One legacy virtio-net interface (interrupt-driven with a polling
//! fallback), Ethernet, ARP, IPv4 (no fragmentation), IPv6 with NDP/SLAAC
//! (link-local from the MAC, router-advertised /64 prefix, neighbour cache,
//! duplicate address detection; loopback `::1` and no extension headers), ICMP echo
//! replies, UDP, a TCP client and server (retransmission, SACK, in-order and
//! out-of-order receive, FIN/RST) and DHCP with a static QEMU user-network
//! fallback. The DNS server from DHCP is written to `/etc/resolv.conf`; name
//! resolution is done in user space, as on Linux.
//!
//! Not implemented yet: IPv6 fragments, DNS AAAA records (resolved in user
//! space) and TCP window scaling.

extern crate alloc;

use crate::errno::*;
use crate::sync::SpinLock;
use crate::virtio::{self, DmaHal, Queue, Transport};
use alloc::collections::VecDeque;
use alloc::vec;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

const NET_HDR: usize = 10; // legacy virtio_net_hdr without MRG_RXBUF
const BUF: usize = 2048;
const RX_BUFFERS: usize = 64;
const MTU: usize = 1500;
const MSS: usize = 1460;
// shortcut: fixed 256 KiB per socket; size it from free memory if many
// connections stall the heap.
const RECV_WINDOW: usize = 1 << 18;
/// Our window scale (RFC 7323): 65535 << 3 covers `RECV_WINDOW`.
const WSCALE: u8 = 3;
/// Unread bytes all connections together may hold; past it each one is kept
/// to `RECV_FLOOR`, so `MAX_TCP` bounds the worst case at 24 MiB.
const RECV_BUDGET: usize = 16 << 20;
const RECV_FLOOR: usize = 16 << 10;
const MAX_TCP: usize = 512;
const TIME_WAIT_MS: u64 = 30_000;
const MAX_TIME_WAIT: usize = 128;
/// The network thread wakes every 20 ms, so an ACK waits at most 40.
const ACK_DELAY_MS: u64 = 20;
/// Maximum number of segments kept beyond `rcv_nxt`.
const OOO_LIMIT: usize = 64;

/// IPv6 address (16 octets). Only `::1` is routed locally for now.
pub type Ipv6 = [u8; 16];
pub const LOOPBACK6: Ipv6 = [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1];
pub const ANY6: Ipv6 = [0; 16];

/// Socket endpoint address, IPv4 or IPv6.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Addr {
    V4(Ip),
    V6(Ipv6),
}

impl Addr {
    /// The unspecified address of `family` (`0.0.0.0` or `::`).
    pub fn unspecified(family: u16) -> Addr {
        if family == 10 {
            Addr::V6(ANY6)
        } else {
            Addr::V4([0; 4])
        }
    }

    pub fn is_loopback(self) -> bool {
        match self {
            Addr::V4(ip) => is_loopback(ip),
            Addr::V6(ip) => ip == LOOPBACK6,
        }
    }

    pub fn is_unspecified(self) -> bool {
        match self {
            Addr::V4(ip) => ip == [0; 4],
            Addr::V6(ip) => ip == ANY6,
        }
    }

    /// Whether a socket bound to this address gets packets sent to `dst`.
    fn receives(self, v6only: bool, dst: Addr) -> bool {
        self == dst
            || self.is_unspecified()
                && (self.family() == dst.family() || self.family() == 10 && !v6only)
    }

    pub fn family(self) -> u16 {
        match self {
            Addr::V4(_) => 2,
            Addr::V6(_) => 10,
        }
    }
}

/// All-nodes and all-routers IPv6 multicast groups (link-local scope).
const ALL_NODES6: Ipv6 = [0xff, 0x02, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1];
const ALL_ROUTERS6: Ipv6 = [0xff, 0x02, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 2];

fn is_link_local6(addr: Ipv6) -> bool {
    addr[0] == 0xfe && addr[1] & 0xc0 == 0x80
}

fn is_multicast6(addr: Ipv6) -> bool {
    addr[0] == 0xff
}

/// Link-local address for `mac`: fe80::/64 plus the 64-bit EUI-64 interface
/// identifier (RFC 4291), with the universal/local bit flipped.
fn eui64(mac: Mac) -> Ipv6 {
    [
        0xfe,
        0x80,
        0,
        0,
        0,
        0,
        0,
        0,
        mac[0] ^ 0x02,
        mac[1],
        mac[2],
        0xff,
        0xfe,
        mac[3],
        mac[4],
        mac[5],
    ]
}

/// Solicited-node multicast address that a neighbour solicitation targets.
fn solicited_node(addr: Ipv6) -> Ipv6 {
    [
        0xff, 0x02, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x01, 0xff, addr[13], addr[14], addr[15],
    ]
}

/// Ethernet mapping of an IPv6 multicast group (33:33 + last 32 bits).
fn multicast_mac(addr: Ipv6) -> Mac {
    [0x33, 0x33, addr[12], addr[13], addr[14], addr[15]]
}

fn prefix_matches(addr: Ipv6, prefix: Ipv6, len: u8) -> bool {
    let bytes = (len as usize) / 8;
    if bytes > 16 || addr[..bytes] != prefix[..bytes] {
        return false;
    }
    let bits = (len as usize) % 8;
    if bits == 0 {
        return true;
    }
    let mask = 0xffu8 << (8 - bits);
    addr[bytes] & mask == prefix[bytes] & mask
}

/// First autonomous, on-link /64 prefix option of a Router Advertisement.
fn ra_prefix(body: &[u8]) -> Option<(Ipv6, u8)> {
    let mut i = 16;
    while i + 2 <= body.len() {
        let kind = body[i];
        let len = body[i + 1] as usize * 8;
        if len == 0 || i + len > body.len() {
            return None;
        }
        if kind == 3 && len >= 32 {
            let prefix_len = body[i + 2];
            let flags = body[i + 3];
            let valid = u32::from_be_bytes(body[i + 4..i + 8].try_into().unwrap());
            // Autonomous + on-link, a /64 (interface ID is EUI-64) and still valid.
            if prefix_len == 64 && flags & 0xc0 == 0xc0 && valid != 0 {
                let mut prefix = [0u8; 16];
                prefix.copy_from_slice(&body[i + 16..i + 32]);
                return Some((prefix, prefix_len));
            }
        }
        i += len;
    }
    None
}

/// First option of the given type in a neighbour solicitation/advertisement.
fn ndp_option(body: &[u8], start: usize, wanted: u8) -> Option<&[u8]> {
    let mut i = start;
    while i + 2 <= body.len() {
        let kind = body[i];
        let len = body[i + 1] as usize * 8;
        if len == 0 || i + len > body.len() {
            return None;
        }
        if kind == wanted {
            return Some(&body[i..i + len]);
        }
        i += len;
    }
    None
}

fn icmp6_checksum(src: Ipv6, dst: Ipv6, body: &mut [u8]) {
    body[2] = 0;
    body[3] = 0;
    let c = fold(sum16(pseudo_sum6(src, dst, 58, body.len()), body));
    body[2..4].copy_from_slice(&c.to_be_bytes());
}

fn icmp6_valid(src: Ipv6, dst: Ipv6, body: &[u8]) -> bool {
    // `fold` returns the one's complement of the sum, which is zero once the
    // checksum field is accounted for.
    fold(sum16(pseudo_sum6(src, dst, 58, body.len()), body)) == 0
}

fn fmt_ip6(ip: Ipv6) -> alloc::string::String {
    let mut text = alloc::string::String::new();
    for i in 0..8 {
        if i > 0 {
            text.push(':');
        }
        text.push_str(&alloc::format!("{:x}", be16(&ip, i * 2)));
    }
    text
}

const NEIGHBOR_MS: u64 = 300_000;

/// NDP/SLAAC state of the interface.
struct V6 {
    /// fe80::/64 address derived from the MAC; always present.
    link_local: Ipv6,
    /// Global address formed from the advertised prefix, once duplicate
    /// detection finished.
    global: Option<Ipv6>,
    global_ready: bool,
    /// Advertised on-link prefix and its length.
    prefix: Option<(Ipv6, u8)>,
    /// Link-local address of the router that advertised the prefix.
    router: Option<Ipv6>,
    /// (address, MAC, last heard)
    neighbors: Vec<(Ipv6, Mac, u64)>,
    /// Frames waiting for a neighbour advertisement: (next hop, frame, since).
    pending: Vec<(Ipv6, Vec<u8>, u64)>,
    rs_next: u64,
    rs_tries: u8,
    dad_until: u64,
}

impl V6 {
    fn new(mac: Mac) -> V6 {
        V6 {
            link_local: eui64(mac),
            global: None,
            global_ready: false,
            prefix: None,
            router: None,
            neighbors: Vec::new(),
            pending: Vec::new(),
            rs_next: 0,
            rs_tries: 0,
            dad_until: 0,
        }
    }

    /// Source address to use towards `dst`, if the interface has one.
    fn source_for(&self, dst: Ipv6) -> Option<Ipv6> {
        if is_link_local6(dst) || is_multicast6(dst) {
            Some(self.link_local)
        } else if self.global_ready {
            self.global
        } else {
            None
        }
    }

    fn on_link(&self, dst: Ipv6) -> bool {
        is_link_local6(dst)
            || self
                .prefix
                .is_some_and(|(prefix, len)| prefix_matches(dst, prefix, len))
    }

    fn next_hop(&self, dst: Ipv6) -> Option<Ipv6> {
        if self.on_link(dst) {
            Some(dst)
        } else {
            self.router
        }
    }

    fn neighbor(&self, addr: Ipv6) -> Option<Mac> {
        self.neighbors
            .iter()
            .find(|(a, ..)| *a == addr)
            .map(|(_, mac, _)| *mac)
    }

    fn learn(&mut self, addr: Ipv6, mac: Mac, now: u64) {
        self.neighbors.retain(|(a, ..)| *a != addr);
        if self.neighbors.len() >= 16 {
            self.neighbors.remove(0);
        }
        self.neighbors.push((addr, mac, now));
    }

    /// Forgets quiet neighbours; the next packet to one solicits it again.
    fn expire(&mut self, now: u64) {
        self.neighbors
            .retain(|&(.., heard)| now.saturating_sub(heard) < NEIGHBOR_MS);
    }

    /// Whether a received IPv6 packet is addressed to this interface.
    fn accepts(&self, dst: Ipv6) -> bool {
        if dst == LOOPBACK6 {
            return true;
        }
        if is_multicast6(dst) {
            return dst == ALL_NODES6
                || dst == ALL_ROUTERS6
                || dst == solicited_node(self.link_local)
                || self.global.is_some_and(|g| dst == solicited_node(g));
        }
        dst == self.link_local || (self.global_ready && self.global == Some(dst))
    }
}

/// Datagrams being reassembled at once, and how long one may take.
const REASSEMBLY_MAX: usize = 4;
const REASSEMBLY_MS: u64 = 60_000;

/// An IPv6 datagram with fragments still missing.
struct Datagram {
    key: (Ipv6, Ipv6, u32),
    since: u64,
    next: u8,
    data: Vec<u8>,
    /// Byte ranges received so far.
    have: Vec<(usize, usize)>,
    total: Option<usize>,
}

/// Takes one fragment (starting at its fragment header) and returns the next
/// header and payload once the datagram is complete. Memory is bounded by
/// `REASSEMBLY_MAX` datagrams of at most 64 KiB; the oldest is dropped first.
fn reassemble(
    list: &mut Vec<Datagram>,
    now: u64,
    src: Ipv6,
    dst: Ipv6,
    fragment: &[u8],
) -> Option<(u8, Vec<u8>)> {
    if fragment.len() < 8 {
        return None;
    }
    let next = fragment[0];
    let field = be16(fragment, 2);
    let (start, more) = ((field & 0xfff8) as usize, field & 1 != 0);
    let data = &fragment[8..];
    if start == 0 && !more {
        return Some((next, data.to_vec())); // atomic fragment (RFC 6946)
    }
    let key = (src, dst, be32(fragment, 4));
    add_fragment(list, now, key, next, start, more, data)
}

/// The IPv4 counterpart, keyed by the v4-mapped addresses, protocol and
/// identification. `packet` is a whole IPv4 fragment with a valid header.
fn reassemble4(list: &mut Vec<Datagram>, now: u64, packet: &[u8]) -> Option<Vec<u8>> {
    let ihl = (packet[0] & 0x0f) as usize * 4;
    let mapped = |at: usize| {
        let mut a = [0u8; 16];
        a[10] = 0xff;
        a[11] = 0xff;
        a[12..].copy_from_slice(&packet[at..at + 4]);
        a
    };
    let field = be16(packet, 6);
    let start = (field & 0x1fff) as usize * 8;
    let id = (packet[9] as u32) << 16 | be16(packet, 4) as u32;
    let data = &packet[ihl..be16(packet, 2) as usize];
    let key = (mapped(12), mapped(16), id);
    let more = field & 0x2000 != 0;
    add_fragment(list, now, key, packet[9], start, more, data).map(|(_, whole)| whole)
}

fn add_fragment(
    list: &mut Vec<Datagram>,
    now: u64,
    key: (Ipv6, Ipv6, u32),
    next: u8,
    start: usize,
    more: bool,
    data: &[u8],
) -> Option<(u8, Vec<u8>)> {
    list.retain(|d| now.saturating_sub(d.since) < REASSEMBLY_MS);
    let end = start + data.len();
    if data.is_empty() || end > 0xffff || (more && !data.len().is_multiple_of(8)) {
        return None;
    }
    let i = match list.iter().position(|d| d.key == key) {
        Some(i) => i,
        None => {
            if list.len() >= REASSEMBLY_MAX {
                list.remove(0);
            }
            list.push(Datagram {
                key,
                since: now,
                next,
                data: Vec::new(),
                have: Vec::new(),
                total: None,
            });
            list.len() - 1
        }
    };
    let d = &mut list[i];
    // Overlaps and contradictory lengths discard the whole datagram (RFC 5722).
    if d.have.iter().any(|&(a, b)| start < b && a < end)
        || d.total.is_some_and(|t| end > t || !more)
        || (!more && d.data.len() > end)
    {
        list.remove(i);
        return None;
    }
    if d.data.len() < end {
        d.data.resize(end, 0);
    }
    d.data[start..end].copy_from_slice(data);
    d.have.push((start, end));
    if start == 0 {
        d.next = next;
    }
    if !more {
        d.total = Some(end);
    }
    let received: usize = d.have.iter().map(|&(a, b)| b - a).sum();
    if d.total != Some(received) {
        return None;
    }
    let d = list.remove(i);
    Some((d.next, d.data))
}

/// 40-byte IPv6 header (no extension headers).
fn ipv6_header(src: Ipv6, dst: Ipv6, next: u8, payload_len: u16) -> Vec<u8> {
    let mut header = vec![0x60, 0, 0, 0];
    header.extend_from_slice(&payload_len.to_be_bytes());
    header.push(next);
    header.push(64);
    header.extend_from_slice(&src);
    header.extend_from_slice(&dst);
    header
}

/// IPv6 pseudo-header for TCP/UDP checksums (RFC 8200 §8.1).
fn pseudo_sum6(src: Ipv6, dst: Ipv6, next: u8, length: usize) -> u32 {
    let mut pseudo = Vec::with_capacity(40);
    pseudo.extend_from_slice(&src);
    pseudo.extend_from_slice(&dst);
    pseudo.extend_from_slice(&(length as u32).to_be_bytes());
    pseudo.extend_from_slice(&[0, 0, 0, next]);
    sum16(0, &pseudo)
}

/// TCP options this stack emits: MSS + SACK permitted on SYN segments, and up
/// to two SACK blocks on pure ACKs. The result is always 4-byte aligned.
/// The window scale option of a SYN, capped at 14 (RFC 7323).
fn window_scale(mut options: &[u8]) -> Option<u8> {
    while let Some((&kind, rest)) = options.split_first() {
        if kind == 0 {
            break;
        }
        if kind == 1 {
            options = rest;
            continue;
        }
        let length = usize::from(*rest.first()?);
        if length < 2 || length > options.len() {
            break;
        }
        if kind == 3 && length == 3 {
            return Some(options[2].min(14));
        }
        options = &options[length..];
    }
    None
}

fn tcp_options(flags: u8, blocks: &[(u32, u32)]) -> Vec<u8> {
    let mut options = Vec::new();
    if flags & 0x02 != 0 {
        options.extend_from_slice(&[2, 4]);
        options.extend_from_slice(&(MSS as u16).to_be_bytes());
        options.extend_from_slice(&[4, 2, 1, 1]);
    } else if flags == 0x10 && !blocks.is_empty() {
        options.push(5);
        options.push((2 + 8 * blocks.len()) as u8);
        for (left, right) in blocks {
            options.extend_from_slice(&left.to_be_bytes());
            options.extend_from_slice(&right.to_be_bytes());
        }
        while options.len() % 4 != 0 {
            options.push(1);
        }
    }
    debug_assert_eq!(options.len() % 4, 0);
    options
}
const FEATURE_MAC: u32 = 1 << 5;

pub type Ip = [u8; 4];
type Mac = [u8; 6];
const BROADCAST: Mac = [0xff; 6];
const LOOPBACK: Ip = [127, 0, 0, 1];

fn is_loopback(ip: Ip) -> bool {
    ip[0] == 127
}

/// A network card: whole Ethernet frames, without the FCS.
pub trait Nic: Send {
    fn send(&mut self, frame: &[u8]) -> bool;
    fn receive(&mut self, out: &mut Vec<Vec<u8>>);
}

struct Device {
    mac: Mac,
    nic: alloc::boxed::Box<dyn Nic>,
}

struct Virtio {
    t: Transport,
    mac: Mac,
    rx: Queue,
    tx: Queue,
    rx_bufs: Vec<(u64, *mut u8)>,
    tx_bufs: Vec<(u64, *mut u8)>,
}

// SAFETY: only reached through the NET lock.
unsafe impl Send for Virtio {}

fn buffers(hal: DmaHal, n: usize) -> Option<Vec<(u64, *mut u8)>> {
    let mut v = Vec::with_capacity(n);
    while v.len() < n {
        let frame = (hal.allocate_frame)()?;
        let virt = (hal.phys_to_virt)(frame);
        v.push((frame, virt));
        // SAFETY: second half of the same 4 KiB frame.
        v.push((frame + BUF as u64, unsafe { virt.add(BUF) }));
    }
    v.truncate(n);
    Some(v)
}

impl Virtio {
    fn new(t: Transport, hal: DmaHal) -> Result<Virtio, &'static str> {
        t.set_status(0);
        t.set_status(virtio::STATUS_ACKNOWLEDGE);
        t.set_status(virtio::STATUS_ACKNOWLEDGE | virtio::STATUS_DRIVER);
        let host = t.host_features();
        t.set_guest_features(host & FEATURE_MAC);
        let mut mac = [0u8; 6];
        if host & FEATURE_MAC != 0 {
            for (i, b) in mac.iter_mut().enumerate() {
                *b = t.config8(i);
            }
        } else {
            mac = [0x52, 0x54, 0x00, 0x12, 0x34, 0x56];
        }
        let mut rx = Queue::new(&t, hal, 0, 128)?;
        let tx = Queue::new(&t, hal, 1, 64)?;
        let rx_count = RX_BUFFERS.min(rx.size as usize);
        let rx_bufs = buffers(hal, rx.size as usize).ok_or("no memory for receive buffers")?;
        let tx_bufs = buffers(hal, tx.size as usize).ok_or("no memory for transmit buffers")?;
        for _ in 0..rx_count {
            let id = rx.next_free().ok_or("receive queue full")?;
            rx.push(rx_bufs[id as usize].0, BUF as u32, true);
        }
        t.set_status(virtio::STATUS_ACKNOWLEDGE | virtio::STATUS_DRIVER | virtio::STATUS_DRIVER_OK);
        t.notify(0);
        if t.status() & virtio::STATUS_FAILED != 0 {
            return Err("device refused the driver");
        }
        Ok(Virtio {
            t,
            mac,
            rx,
            tx,
            rx_bufs,
            tx_bufs,
        })
    }
}

impl Nic for Virtio {
    fn send(&mut self, frame: &[u8]) -> bool {
        while self.tx.pop_used().is_some() {}
        let Some(id) = self.tx.next_free() else {
            return false;
        };
        let (phys, virt) = self.tx_bufs[id as usize];
        let len = NET_HDR + frame.len().min(BUF - NET_HDR);
        // SAFETY: the buffer is 2048 bytes and not owned by the device.
        unsafe {
            core::ptr::write_bytes(virt, 0, NET_HDR);
            core::ptr::copy_nonoverlapping(frame.as_ptr(), virt.add(NET_HDR), len - NET_HDR);
        }
        self.tx.push(phys, len as u32, false);
        self.t.notify(1);
        true
    }

    fn receive(&mut self, out: &mut Vec<Vec<u8>>) {
        let mut any = false;
        while let Some((id, len)) = self.rx.pop_used() {
            let (phys, virt) = self.rx_bufs[id as usize];
            let len = (len as usize).min(BUF);
            if len > NET_HDR {
                // SAFETY: the device wrote `len` bytes into this buffer.
                let data = unsafe { core::slice::from_raw_parts(virt.add(NET_HDR), len - NET_HDR) };
                out.push(data.to_vec());
            }
            self.rx.push(phys, BUF as u32, true);
            any = true;
        }
        if any {
            self.t.notify(0);
        }
    }
}

// --- Checksums and byte helpers ----------------------------------------------

fn sum16(mut acc: u32, data: &[u8]) -> u32 {
    let (pairs, rest) = data.as_chunks::<2>();
    for pair in pairs {
        acc += u16::from_be_bytes(*pair) as u32;
    }
    if let [last] = rest {
        acc += (*last as u32) << 8;
    }
    acc
}

fn fold(mut acc: u32) -> u16 {
    while acc > 0xffff {
        acc = (acc & 0xffff) + (acc >> 16);
    }
    !(acc as u16)
}

fn pseudo_sum(src: Ip, dst: Ip, proto: u8, len: usize) -> u32 {
    let mut acc = sum16(0, &src);
    acc = sum16(acc, &dst);
    acc + proto as u32 + len as u32
}

/// Pseudo-header sum for the address family of the packet.
fn pseudo_sum_addr(src: Addr, dst: Addr, proto: u8, len: usize) -> u32 {
    match (src, dst) {
        (Addr::V4(src), Addr::V4(dst)) => pseudo_sum(src, dst, proto, len),
        (Addr::V6(src), Addr::V6(dst)) => pseudo_sum6(src, dst, proto, len),
        _ => 0,
    }
}

fn be16(d: &[u8], i: usize) -> u16 {
    u16::from_be_bytes([d[i], d[i + 1]])
}

fn be32(d: &[u8], i: usize) -> u32 {
    u32::from_be_bytes([d[i], d[i + 1], d[i + 2], d[i + 3]])
}

// --- Sockets -------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum TcpState {
    Closed,
    SynSent,
    /// A listener accepted the SYN and sent SYN-ACK; the handshake is not
    /// complete until the peer's ACK arrives.
    SynReceived,
    Established,
    FinWait1,
    FinWait2,
    CloseWait,
    LastAck,
    TimeWait,
}

#[derive(Debug, PartialEq, Eq)]
enum Rst {
    Accept,
    Challenge,
    Ignore,
}

struct Tcp {
    state: TcpState,
    /// Address the connection is bound to (the interface address or the
    /// loopback address).
    local_ip: Addr,
    local_port: u16,
    remote: Addr,
    remote_port: u16,
    /// First unacknowledged sequence number and next to send.
    snd_una: u32,
    snd_nxt: u32,
    snd_wnd: u32,
    /// Bytes sent but not acknowledged, starting at `snd_una` (after SYN).
    unacked: VecDeque<u8>,
    /// Bytes accepted from the application, not yet sent.
    pending: VecDeque<u8>,
    rcv_nxt: u32,
    received: VecDeque<u8>,
    /// Segments received ahead of `rcv_nxt`, kept until the gap closes.
    out_of_order: Vec<(u32, Vec<u8>)>,
    fin_received: bool,
    fin_queued: bool,
    fin_sent: bool,
    error: i64,
    rto_ms: u64,
    retransmit_at: u64,
    retries: u32,
    /// Consecutive duplicate ACKs; the third one triggers a fast retransmit.
    dup_acks: u32,
    /// Congestion window and slow-start threshold, in bytes (RFC 5681).
    // shortcut: no fast-recovery window inflation; add it if recovery on
    // lossy links stalls new data.
    cwnd: usize,
    ssthresh: usize,
    /// NewReno: `snd_nxt` when loss recovery began, until it is acknowledged.
    recover: Option<u32>,
    /// When a delayed ACK must be sent.
    ack_due: Option<u64>,
    /// The peer's window scale; `None` if scaling was not negotiated.
    peer_scale: Option<u8>,
    /// The peer advertised SACK and we may send SACK blocks.
    sack_permitted: bool,
    /// Ranges the peer reports as received, absolute sequence numbers.
    sacked: Vec<(u32, u32)>,
    syn_acked: bool,
    /// Set when the application closed the socket; the slot is reaped
    /// once the connection ends (or after a grace period).
    orphan_since: Option<u64>,
    /// Listening socket that created this connection, until `accept` takes
    /// ownership of it.
    listener: Option<usize>,
}

impl Tcp {
    /// Bytes accepted from the peer but not yet read by the application,
    /// including segments still waiting for a gap to close.
    fn buffered(&self) -> usize {
        self.received.len()
            + self
                .out_of_order
                .iter()
                .map(|(_, data)| data.len())
                .sum::<usize>()
    }

    fn deliver(&mut self, data: &[u8]) {
        let room = RECV_WINDOW.saturating_sub(self.received.len());
        let take = data.len().min(room);
        self.received.extend(&data[..take]);
        self.rcv_nxt = self.rcv_nxt.wrapping_add(take as u32);
    }

    /// Accepts a payload starting at `seq`. Data ahead of `rcv_nxt` is kept in
    /// the out-of-order buffer and released as soon as the missing bytes
    /// arrive; duplicates and bytes already delivered are dropped.
    fn receive_data(&mut self, seq: u32, data: &[u8]) -> bool {
        if data.is_empty()
            || !matches!(
                self.state,
                TcpState::Established | TcpState::FinWait1 | TcpState::FinWait2
            )
        {
            return false;
        }
        let delta = seq.wrapping_sub(self.rcv_nxt) as i32;
        if delta <= 0 {
            let skip = (-delta) as usize;
            if skip < data.len() {
                self.deliver(&data[skip..]);
            }
        } else if (delta as usize) < RECV_WINDOW
            && self.out_of_order.len() < OOO_LIMIT
            && self.buffered() + data.len() <= RECV_WINDOW
            && !self.overlaps_out_of_order(seq, data.len())
        {
            self.out_of_order.push((seq, data.to_vec()));
        }
        self.drain_out_of_order();
        true
    }

    /// Counts an ACK that repeats `snd_una` while data is in flight.
    /// RFC 5961: only a RST at exactly the expected sequence number (or one
    /// acknowledging our SYN) kills the connection.
    fn rst_check(&self, flags: u8, seq: u32, ack: u32) -> Rst {
        if self.state == TcpState::SynSent {
            if flags & 0x10 != 0 && ack == self.snd_nxt {
                Rst::Accept
            } else {
                Rst::Ignore
            }
        } else if seq == self.rcv_nxt {
            Rst::Accept
        } else if seq.wrapping_sub(self.rcv_nxt) < 65535 {
            Rst::Challenge
        } else {
            Rst::Ignore
        }
    }

    fn note_duplicate_ack(&mut self) -> bool {
        self.dup_acks += 1;
        if self.dup_acks >= 3 {
            self.dup_acks = 0;
            true
        } else {
            false
        }
    }

    /// Merged ranges of the out-of-order buffer, newest first, for a SACK
    /// option.
    fn sack_blocks(&self) -> Vec<(u32, u32)> {
        let mut ranges: Vec<(u32, u32)> = self
            .out_of_order
            .iter()
            .map(|(seq, data)| (*seq, seq.wrapping_add(data.len() as u32)))
            .collect();
        ranges.sort_by_key(|(start, _)| *start);
        let mut merged: Vec<(u32, u32)> = Vec::new();
        for (start, end) in ranges {
            if let Some(last) = merged.last_mut()
                && start.wrapping_sub(last.1) == 0
            {
                last.1 = end;
                continue;
            }
            merged.push((start, end));
        }
        merged.into_iter().rev().take(2).collect()
    }

    /// First unacknowledged bytes not already covered by a SACK block.
    fn retransmit_segment(&self) -> Option<(u32, Vec<u8>)> {
        let mut data = Vec::new();
        let mut start = None;
        for (offset, byte) in self.unacked.iter().enumerate() {
            let seq = self.snd_una.wrapping_add(offset as u32);
            let sacked = self.sacked.iter().any(|(left, right)| {
                (seq.wrapping_sub(*left) as i32) >= 0 && (right.wrapping_sub(seq) as i32) > 0
            });
            if sacked {
                if start.is_some() {
                    break;
                }
                continue;
            }
            if start.is_none() {
                start = Some(seq);
            }
            data.push(*byte);
            if data.len() == MSS {
                break;
            }
        }
        start.map(|seq| (seq, data))
    }

    fn update_sacked(&mut self, blocks: &[(u32, u32)]) {
        for &(left, right) in blocks {
            if (left.wrapping_sub(self.snd_una) as i32) >= 0
                && (self.snd_nxt.wrapping_sub(right) as i32) >= 0
                && left != right
            {
                self.sacked.push((left, right));
            }
        }
        self.sacked.sort_by_key(|(left, _)| *left);
        let mut merged: Vec<(u32, u32)> = Vec::new();
        for (left, right) in self.sacked.drain(..) {
            if let Some(last) = merged.last_mut()
                && (left.wrapping_sub(last.1) as i32) <= 0
            {
                if (right.wrapping_sub(last.1) as i32) > 0 {
                    last.1 = right;
                }
                continue;
            }
            merged.push((left, right));
        }
        self.sacked = merged;
    }

    fn overlaps_out_of_order(&self, seq: u32, len: usize) -> bool {
        self.out_of_order.iter().any(|(start, data)| {
            (seq.wrapping_sub(*start) as i32) < data.len() as i32
                && (start.wrapping_sub(seq) as i32) < len as i32
        })
    }

    fn drain_out_of_order(&mut self) {
        loop {
            let mut progressed = false;
            let mut index = 0;
            while index < self.out_of_order.len() {
                let delta = {
                    let (seq, _) = &self.out_of_order[index];
                    seq.wrapping_sub(self.rcv_nxt) as i32
                };
                if delta > 0 {
                    index += 1;
                    continue;
                }
                let (_, data) = self.out_of_order.remove(index);
                let skip = (-delta) as usize;
                if skip < data.len() {
                    self.deliver(&data[skip..]);
                    progressed = true;
                }
            }
            if !progressed {
                break;
            }
        }
    }
}

struct Udp {
    /// Address family of the socket (2 = IPv4, 10 = IPv6).
    family: u16,
    /// `IPV6_V6ONLY`: an IPv6 socket that refuses IPv4 traffic.
    v6only: bool,
    local_ip: Addr,
    local_port: u16,
    peer: Option<(Addr, u16)>,
    queue: VecDeque<(Addr, u16, Vec<u8>)>,
}

/// A TCP socket in listen state: completed handshakes wait here for `accept`.
struct TcpListener {
    v6only: bool,
    local_ip: Addr,
    local_port: u16,
    backlog: usize,
    pending: VecDeque<usize>,
}

// Nearly every socket is TCP: a box would only add an allocation.
#[allow(clippy::large_enum_variant)]
enum Socket {
    Tcp(Tcp),
    Listener(TcpListener),
    Udp(Udp),
    /// A TCP socket before `connect` or `listen`, with an optional local bind.
    TcpFresh {
        family: u16,
        v6only: bool,
        local_ip: Addr,
        local_port: u16,
    },
    Free,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Stream,
    Datagram,
}

// --- Stack state ---------------------------------------------------------------

const ARP_MAX: usize = 64;

/// Renews at half the lease; an infinite lease (all ones) never does.
fn dhcp_bound(xid: u32, now: u64, lease: u32) -> Dhcp {
    let ms = u64::from(lease) * 1000;
    let (renew, expire) = if lease == u32::MAX {
        (u64::MAX, u64::MAX)
    } else {
        (now + (ms / 2).max(1000), now + ms.max(2000))
    };
    Dhcp::Bound { xid, renew, expire }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Dhcp {
    Idle,
    Discovering {
        xid: u32,
        next: u64,
        tries: u32,
    },
    Bound {
        xid: u32,
        renew: u64,
        expire: u64,
    },
    Requesting {
        xid: u32,
        offered: Ip,
        server: Ip,
        next: u64,
        tries: u32,
    },
}

struct Stack {
    /// `None` without a network card: only loopback works.
    dev: Option<Device>,
    /// A loopback packet was delivered since the last `poll`.
    looped: bool,
    ip: Ip,
    mask: Ip,
    gateway: Ip,
    dns: Ip,
    arp: Vec<(Ip, Mac)>,
    /// IP packets waiting for an ARP answer: (next hop, packet).
    arp_wait: Vec<(Ip, Vec<u8>, u64)>,
    reassembly: Vec<Datagram>,
    reassembly4: Vec<Datagram>,
    sockets: Vec<Socket>,
    next_port: u16,
    ip_id: u16,
    dhcp: Dhcp,
    v6: V6,
    now: fn() -> u64,
    configured: bool,
}

static NET: SpinLock<Option<Stack>> = SpinLock::new(None);
static RESOLV_WRITTEN: SpinLock<bool> = SpinLock::new(false);

/// Bumped by every network interrupt so the kernel thread can wait for it.
static WAKE_SEQ: AtomicU64 = AtomicU64::new(0);
/// Scheduler channel the network thread blocks on.
const NET_CHANNEL: usize = 0x4e45_5401;
/// Transport for the IRQ handler: bit 0 set means a virtio-mmio base.
static IRQ_DEVICE: AtomicUsize = AtomicUsize::new(0);
static IRQ_ENABLED: AtomicBool = AtomicBool::new(false);
/// Set by the interrupt handler; the platform re-arms the line after `poll`.
static IRQ_PENDING: AtomicBool = AtomicBool::new(false);
static IRQ_REARM: SpinLock<Option<fn()>> = SpinLock::new(None);

fn irq_transport() -> Option<Transport> {
    let value = IRQ_DEVICE.load(Ordering::Acquire);
    if value == 0 {
        return None;
    }
    if value & 1 != 0 {
        Some(Transport::Mmio { base: value & !1 })
    } else {
        Some(Transport::Pci { io: value as u16 })
    }
}

/// Interrupt service for the network device: reads the device status (which
/// acknowledges it) and wakes the kernel network thread. Runs in interrupt
/// context, so it takes no locks and allocates nothing.
///
/// Every platform calls this from its own interrupt controller (GIC SPI on
/// AArch64, a legacy PIC line on x86); `poll` also runs on a timer as a
/// safety net in case one interrupt is lost.
#[allow(dead_code)]
pub fn irq() {
    if let Some(transport) = irq_transport() {
        // Reading the status register acknowledges the device.
        let _ = transport.isr_status();
    }
    IRQ_PENDING.store(true, Ordering::Release);
    WAKE_SEQ.fetch_add(1, Ordering::Release);
    if crate::sched::is_initialized() {
        crate::sched::wake(NET_CHANNEL);
    }
}

/// Installs the platform function that re-enables the device interrupt line
/// after the stack drained it (masked in the handler to avoid a level storm).
pub fn set_irq_rearm(f: fn()) {
    *IRQ_REARM.lock() = Some(f);
}

/// Called by the platform once the device interrupt line is routed to the CPU.
pub fn mark_irq_enabled() {
    IRQ_ENABLED.store(true, Ordering::Release);
}

impl Stack {
    fn new(dev: Option<Device>, now_ms: fn() -> u64) -> Stack {
        let mac = dev.as_ref().map_or([0; 6], |d| d.mac);
        let xid = u32::from_be_bytes([mac[2], mac[3], mac[4], mac[5]]) ^ (now_ms() as u32);
        Stack {
            dev,
            looped: false,
            ip: [0; 4],
            mask: [0; 4],
            gateway: [0; 4],
            dns: [0; 4],
            arp: Vec::new(),
            arp_wait: Vec::new(),
            reassembly: Vec::new(),
            reassembly4: Vec::new(),
            sockets: Vec::new(),
            next_port: 49152 + (now_ms() % 10000) as u16,
            ip_id: 1,
            dhcp: Dhcp::Discovering {
                xid,
                next: 0,
                tries: 0,
            },
            v6: V6::new(mac),
            now: now_ms,
            configured: false,
        }
    }

    fn ether(&mut self, dst: Mac, kind: u16, payload: &[u8]) {
        let mut f = Vec::with_capacity(14 + payload.len());
        f.extend_from_slice(&dst);
        f.extend_from_slice(&self.mac());
        f.extend_from_slice(&kind.to_be_bytes());
        f.extend_from_slice(payload);
        while f.len() < 60 {
            f.push(0);
        }
        if let Some(dev) = &mut self.dev {
            dev.nic.send(&f);
        }
    }

    fn mac(&self) -> Mac {
        self.dev.as_ref().map_or([0; 6], |d| d.mac)
    }

    /// Anything beyond loopback needs a network card.
    fn require_nic(&self) -> Result<(), i64> {
        self.dev.as_ref().map(drop).ok_or(ENETDOWN)
    }

    fn arp_send(&mut self, op: u16, target_mac: Mac, target_ip: Ip) {
        let mut p = vec![0, 1, 8, 0, 6, 4];
        p.extend_from_slice(&op.to_be_bytes());
        p.extend_from_slice(&self.mac());
        p.extend_from_slice(&self.ip);
        p.extend_from_slice(&target_mac);
        p.extend_from_slice(&target_ip);
        let dst = if op == 1 { BROADCAST } else { target_mac };
        self.ether(dst, 0x0806, &p);
    }

    fn next_hop(&self, dst: Ip) -> Ip {
        let same = (0..4).all(|i| dst[i] & self.mask[i] == self.ip[i] & self.mask[i]);
        if same || dst == [255; 4] {
            dst
        } else {
            self.gateway
        }
    }

    fn ip_send(&mut self, dst: Ip, proto: u8, payload: &[u8]) {
        self.ip_send_from(Addr::V4(self.ip), Addr::V4(dst), proto, payload);
    }

    /// Sends one IP packet. Loopback destinations (`127.0.0.0/8` and `::1`)
    /// are re-injected into the same input path as device frames, so ARP,
    /// ports, listeners and socket queues behave alike.
    fn ip_send_from(&mut self, src: Addr, dst: Addr, proto: u8, payload: &[u8]) {
        match (src, dst) {
            (Addr::V4(src), Addr::V4(dst)) => {
                self.ip_id = self.ip_id.wrapping_add(1);
                let total = 20 + payload.len();
                let mut h = vec![0x45, 0];
                h.extend_from_slice(&(total as u16).to_be_bytes());
                h.extend_from_slice(&self.ip_id.to_be_bytes());
                h.extend_from_slice(&[0x40, 0, 64, proto, 0, 0]);
                h.extend_from_slice(&src);
                h.extend_from_slice(&dst);
                let c = fold(sum16(0, &h));
                h[10..12].copy_from_slice(&c.to_be_bytes());
                h.extend_from_slice(payload);
                if is_loopback(dst) {
                    let mut frame = Vec::with_capacity(14 + h.len());
                    frame.extend_from_slice(&self.mac());
                    frame.extend_from_slice(&self.mac());
                    frame.extend_from_slice(&0x0800u16.to_be_bytes());
                    frame.extend_from_slice(&h);
                    self.looped = true;
                    self.input(&frame);
                    return;
                }
                if dst == [255; 4] {
                    return self.ether(BROADCAST, 0x0800, &h);
                }
                let hop = self.next_hop(dst);
                match self.arp.iter().find(|(ip, _)| *ip == hop) {
                    Some(&(_, mac)) => self.ether(mac, 0x0800, &h),
                    None => {
                        let now = (self.now)();
                        if self.arp_wait.len() < 32 {
                            self.arp_wait.push((hop, h, now));
                        }
                        self.arp_send(1, [0; 6], hop);
                    }
                }
            }
            (Addr::V6(src), Addr::V6(dst)) => {
                if dst == LOOPBACK6 {
                    let src = if src == ANY6 { LOOPBACK6 } else { src };
                    let mut packet = ipv6_header(src, dst, proto, payload.len() as u16);
                    packet.extend_from_slice(payload);
                    let mut frame = Vec::with_capacity(14 + packet.len());
                    frame.extend_from_slice(&self.mac());
                    frame.extend_from_slice(&self.mac());
                    frame.extend_from_slice(&0x86ddu16.to_be_bytes());
                    frame.extend_from_slice(&packet);
                    self.looped = true;
                    self.input(&frame);
                    return;
                }
                // Global and link-local destinations go through NDP: the
                // socket's source is kept when it is a concrete address.
                let src = if src == ANY6 {
                    match self.v6.source_for(dst) {
                        Some(source) => source,
                        None => return,
                    }
                } else {
                    src
                };
                self.v6_frame(src, dst, proto, payload, 64);
            }
            _ => {}
        }
    }

    fn udp_send(&mut self, src: Addr, src_port: u16, dst: Addr, dst_port: u16, data: &[u8]) {
        // A wildcard IPv6 socket has no source yet: choose it before the
        // checksum, because the pseudo-header includes the address.
        let src = match (src, dst) {
            (Addr::V6(any), Addr::V6(d)) if any == ANY6 => {
                Addr::V6(self.v6.source_for(d).unwrap_or(ANY6))
            }
            _ => src,
        };
        let len = 8 + data.len();
        let mut u = Vec::with_capacity(len);
        u.extend_from_slice(&src_port.to_be_bytes());
        u.extend_from_slice(&dst_port.to_be_bytes());
        u.extend_from_slice(&(len as u16).to_be_bytes());
        u.extend_from_slice(&[0, 0]);
        u.extend_from_slice(data);
        let mut c = fold(sum16(pseudo_sum_addr(src, dst, 17, len), &u));
        if c == 0 {
            c = 0xffff;
        }
        u[6..8].copy_from_slice(&c.to_be_bytes());
        self.ip_send_from(src, dst, 17, &u);
    }

    fn tcp_segment(&mut self, idx: usize, flags: u8, seq: u32, data: &[u8]) {
        let Socket::Tcp(t) = &self.sockets[idx] else {
            return;
        };
        let (lip, lp, rp, remote, ack) =
            (t.local_ip, t.local_port, t.remote_port, t.remote, t.rcv_nxt);
        let blocks = if t.sack_permitted {
            t.sack_blocks()
        } else {
            Vec::new()
        };
        let mut options = tcp_options(flags, &blocks);
        let syn = flags & 0x02 != 0;
        // A SYN-ACK offers scaling only if the SYN did.
        if syn && (flags & 0x10 == 0 || t.peer_scale.is_some()) {
            options.extend_from_slice(&[1, 3, 3, WSCALE]);
        }
        // The window in a SYN is never scaled.
        let shift = if syn || t.peer_scale.is_none() {
            0
        } else {
            WSCALE
        };
        let buffered = t.received.len()
            + t.out_of_order
                .iter()
                .map(|(_, data)| data.len())
                .sum::<usize>();
        let room = RECV_BUDGET
            .saturating_sub(self.tcp_buffered())
            .max(RECV_FLOOR.saturating_sub(buffered));
        let window = (RECV_WINDOW.saturating_sub(buffered).min(room) >> shift).min(65535) as u16;
        let hlen = 20 + options.len();
        let mut s = Vec::with_capacity(hlen + data.len());
        s.extend_from_slice(&lp.to_be_bytes());
        s.extend_from_slice(&rp.to_be_bytes());
        s.extend_from_slice(&seq.to_be_bytes());
        s.extend_from_slice(&(if flags & 0x10 != 0 { ack } else { 0 }).to_be_bytes());
        s.push(((hlen / 4) as u8) << 4);
        s.push(flags);
        s.extend_from_slice(&window.to_be_bytes());
        s.extend_from_slice(&[0, 0, 0, 0]);
        s.extend_from_slice(&options);
        s.extend_from_slice(data);
        let c = fold(sum16(pseudo_sum_addr(lip, remote, 6, s.len()), &s));
        s[16..18].copy_from_slice(&c.to_be_bytes());
        if flags & 0x10 != 0
            && let Socket::Tcp(t) = &mut self.sockets[idx]
        {
            t.ack_due = None;
        }
        self.ip_send_from(lip, remote, 6, &s);
    }

    fn alloc_port(&mut self) -> u16 {
        loop {
            self.next_port = if self.next_port >= 60999 {
                49152
            } else {
                self.next_port + 1
            };
            let p = self.next_port;
            let used = self.sockets.iter().any(|s| match s {
                Socket::Tcp(t) => t.local_port == p,
                Socket::Listener(l) => l.local_port == p,
                Socket::Udp(u) => u.local_port == p,
                Socket::TcpFresh { local_port, .. } => *local_port == p,
                Socket::Free => false,
            });
            if !used {
                return p;
            }
        }
    }

    /// Endpoint reported by `getsockname`/`accept`: a wildcard IPv4 bind shows
    /// the interface address, a wildcard IPv6 bind stays `::`.
    fn present(&self, ip: Addr, port: u16) -> (Addr, u16) {
        if ip.is_unspecified() && ip.family() == 2 {
            (Addr::V4(self.ip), port)
        } else {
            (ip, port)
        }
    }

    fn tcp_count(&self) -> usize {
        self.sockets
            .iter()
            .filter(|s| matches!(s, Socket::Tcp(_)))
            .count()
    }

    fn tcp_buffered(&self) -> usize {
        self.sockets
            .iter()
            .map(|s| match s {
                Socket::Tcp(t) => t.buffered(),
                _ => 0,
            })
            .sum()
    }

    /// Whether another socket already owns this local address/port for the
    /// same protocol. A wildcard address conflicts with every address it
    /// receives for, which for `::` includes IPv4 unless it is IPv6-only.
    fn local_conflict(&self, id: usize, ip: Addr, v6only: bool, port: u16, tcp: bool) -> bool {
        self.sockets.iter().enumerate().any(|(i, slot)| {
            if i == id {
                return false;
            }
            let (local_ip, only, local_port, slot_tcp) = match slot {
                Socket::Tcp(t) if t.state == TcpState::TimeWait => return false,
                Socket::Tcp(t) => (t.local_ip, true, t.local_port, true),
                Socket::Listener(l) => (l.local_ip, l.v6only, l.local_port, true),
                Socket::TcpFresh {
                    v6only,
                    local_ip,
                    local_port,
                    ..
                } => (*local_ip, *v6only, *local_port, true),
                Socket::Udp(u) => (u.local_ip, u.v6only, u.local_port, false),
                Socket::Free => return false,
            };
            slot_tcp == tcp
                && local_port == port
                && (local_ip.receives(only, ip) || ip.receives(v6only, local_ip))
        })
    }

    // --- Input -------------------------------------------------------------

    fn input(&mut self, f: &[u8]) {
        if f.len() < 14 {
            return;
        }
        let kind = be16(f, 12);
        let p = &f[14..];
        match kind {
            0x0806 if p.len() >= 28 => {
                let op = be16(p, 6);
                let smac: Mac = p[8..14].try_into().unwrap();
                let sip: Ip = p[14..18].try_into().unwrap();
                let tip: Ip = p[24..28].try_into().unwrap();
                if sip != [0; 4] {
                    learn_arp(&mut self.arp, self.gateway, sip, smac);
                    // Flush packets waiting for this address.
                    let waiting: Vec<Vec<u8>> = {
                        let mut out = Vec::new();
                        self.arp_wait.retain(|(hop, pkt, _)| {
                            if *hop == sip {
                                out.push(pkt.clone());
                                false
                            } else {
                                true
                            }
                        });
                        out
                    };
                    for pkt in waiting {
                        self.ether(smac, 0x0800, &pkt);
                    }
                }
                if op == 1 && tip == self.ip && self.configured {
                    self.arp_send(2, smac, sip);
                }
            }
            0x0800 if p.len() >= 20 => {
                let ihl = ((p[0] & 15) as usize) * 4;
                let total = be16(p, 2) as usize;
                if p[0] >> 4 != 4 || ihl < 20 || total > p.len() || total < ihl {
                    return;
                }
                let dst: Ip = p[16..20].try_into().unwrap();
                if dst != self.ip && dst != [255; 4] && !is_loopback(dst) && self.configured {
                    return;
                }
                let src: Ip = p[12..16].try_into().unwrap();
                let mut body = &p[ihl..total];
                let whole;
                if be16(p, 6) & 0x3fff != 0 {
                    let now = (self.now)();
                    let Some(done) = reassemble4(&mut self.reassembly4, now, &p[..total]) else {
                        return;
                    };
                    whole = done;
                    body = &whole;
                }
                match p[9] {
                    1 => self.icmp_input(src, body),
                    6 => self.tcp_input(Addr::V4(dst), Addr::V4(src), body),
                    17 => self.udp_input(Addr::V4(dst), Addr::V4(src), body),
                    _ => {}
                }
            }
            0x86dd if p.len() >= 40 => {
                if p[0] >> 4 != 6 {
                    return;
                }
                let total = 40 + be16(p, 4) as usize;
                if total > p.len() {
                    return;
                }
                let dst: Ipv6 = p[24..40].try_into().unwrap();
                if !self.v6.accepts(dst) {
                    return;
                }
                let src: Ipv6 = p[8..24].try_into().unwrap();
                if src != ANY6 && (is_link_local6(src) || self.v6.on_link(src)) {
                    self.v6
                        .learn(src, f[6..12].try_into().unwrap(), (self.now)());
                }
                let mut next = p[6];
                let mut body = &p[40..total];
                let whole;
                // Only a fragment header right after the fixed header is handled.
                if next == 44 {
                    let now = (self.now)();
                    let Some(done) = reassemble(&mut self.reassembly, now, src, dst, body) else {
                        return;
                    };
                    (next, whole) = done;
                    body = &whole;
                    // RFC 6980: neighbour discovery must not be fragmented.
                    if next == 58 && matches!(whole.first(), Some(133..=137)) {
                        return;
                    }
                }
                match next {
                    58 => {
                        let kind = body.first().copied().unwrap_or(0);
                        // Neighbour discovery must arrive with hop limit 255.
                        if matches!(kind, 133..=136) && p[7] != 255 {
                            return;
                        }
                        self.icmp6_input(dst, src, body)
                    }
                    6 | 17 if !is_multicast6(dst) => {
                        if next == 6 {
                            self.tcp_input(Addr::V6(dst), Addr::V6(src), body)
                        } else {
                            self.udp_input(Addr::V6(dst), Addr::V6(src), body)
                        }
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }

    /// Sends an ICMPv6 message from `src` to `dst` (hop limit 255, as NDP
    /// requires) with the checksum filled in.
    fn icmp6_send(&mut self, src: Ipv6, dst: Ipv6, mut body: Vec<u8>) {
        icmp6_checksum(src, dst, &mut body);
        self.v6_frame(src, dst, 58, &body, 255);
    }

    /// Builds and sends one IPv6 packet, resolving the next hop through NDP
    /// when its link-layer address is not cached.
    fn v6_frame(&mut self, src: Ipv6, dst: Ipv6, proto: u8, payload: &[u8], hop_limit: u8) {
        let mut packet = ipv6_header(src, dst, proto, payload.len() as u16);
        packet[7] = hop_limit;
        packet.extend_from_slice(payload);
        if is_multicast6(dst) {
            return self.ether(multicast_mac(dst), 0x86dd, &packet);
        }
        let Some(hop) = self.v6.next_hop(dst) else {
            return;
        };
        match self.v6.neighbor(hop) {
            Some(mac) => self.ether(mac, 0x86dd, &packet),
            None => {
                let now = (self.now)();
                if self.v6.pending.len() < 16 {
                    self.v6.pending.push((hop, packet, now));
                }
                self.ndp_solicit(hop);
            }
        }
    }

    /// Neighbour solicitation for `target` (also used as the duplicate
    /// address detection probe, where `target` is our tentative address).
    fn ndp_solicit(&mut self, target: Ipv6) {
        let src = self.v6.source_for(target).unwrap_or(self.v6.link_local);
        let mut b = vec![135, 0, 0, 0, 0, 0, 0, 0];
        b.extend_from_slice(&target);
        b.push(1); // source link-layer address
        b.push(1);
        b.extend_from_slice(&self.mac());
        self.icmp6_send(src, solicited_node(target), b);
    }

    fn ndp_advertise(&mut self, target: Ipv6, to: Ipv6) {
        let mut b = vec![136, 0, 0, 0, 0x60, 0, 0, 0]; // solicited + override
        b.extend_from_slice(&target);
        b.push(2); // target link-layer address
        b.push(1);
        b.extend_from_slice(&self.mac());
        self.icmp6_send(target, to, b);
    }

    /// Router solicitations, duplicate address detection and stale NDP queues.
    fn v6_timers(&mut self) {
        let now = (self.now)();
        self.v6.expire(now);
        if let Some(global) = self.v6.global
            && !self.v6.global_ready
            && now >= self.v6.dad_until
        {
            self.v6.global_ready = true;
            if let Some(f) = *LOGGER.lock() {
                f(&alloc::format!("[OK] Network: IPv6 {}\n", fmt_ip6(global)));
            }
        }
        if self.v6.router.is_none() && self.v6.rs_tries < 3 && now >= self.v6.rs_next {
            let mut b = vec![133, 0, 0, 0, 0, 0, 0, 0];
            b.push(1);
            b.push(1);
            b.extend_from_slice(&self.mac());
            let src = self.v6.link_local;
            self.icmp6_send(src, ALL_ROUTERS6, b);
            self.v6.rs_tries += 1;
            self.v6.rs_next = now + 1000 * (1 << self.v6.rs_tries);
        }
        self.v6
            .pending
            .retain(|(_, _, since)| now.saturating_sub(*since) < 3000);
    }

    /// ICMPv6: echo, router advertisements (SLAAC) and neighbour discovery.
    fn icmp6_input(&mut self, dst: Ipv6, src: Ipv6, b: &[u8]) {
        if b.len() < 8 || !icmp6_valid(src, dst, b) {
            return;
        }
        match b[0] {
            128 => {
                if is_multicast6(dst) || src == ANY6 {
                    return;
                }
                let mut r = b.to_vec();
                r[0] = 129;
                self.icmp6_send(dst, src, r);
            }
            134 => {
                // Router advertisement: only from a link-local router.
                if !is_link_local6(src) {
                    return;
                }
                let Some((prefix, len)) = ra_prefix(b) else {
                    return;
                };
                self.v6.router = Some(src);
                if let Some(option) = ndp_option(b, 16, 1).filter(|o| o.len() >= 8) {
                    self.v6
                        .learn(src, option[2..8].try_into().unwrap(), (self.now)());
                }
                self.v6.prefix = Some((prefix, len));
                let iid = self.v6.link_local;
                let mut global = [0u8; 16];
                global[..8].copy_from_slice(&prefix[..8]);
                global[8..].copy_from_slice(&iid[8..]);
                if self.v6.global != Some(global) {
                    self.v6.global = Some(global);
                    self.v6.global_ready = false;
                    self.v6.dad_until = (self.now)() + 1000;
                    // Duplicate address detection: probe from `::` before use.
                    let mut probe = vec![135, 0, 0, 0, 0, 0, 0, 0];
                    probe.extend_from_slice(&global);
                    self.icmp6_send(ANY6, solicited_node(global), probe);
                }
            }
            135 => {
                if b.len() < 24 {
                    return;
                }
                let target: Ipv6 = b[8..24].try_into().unwrap();
                let ours = target == self.v6.link_local
                    || (self.v6.global_ready && self.v6.global == Some(target));
                if !ours {
                    return;
                }
                let to = if src == ANY6 { ALL_NODES6 } else { src };
                self.ndp_advertise(target, to);
            }
            136 => {
                if b.len() < 24 {
                    return;
                }
                let target: Ipv6 = b[8..24].try_into().unwrap();
                if self.v6.global == Some(target) && !self.v6.global_ready {
                    // Someone else owns the tentative address: drop it.
                    self.v6.global = None;
                    self.v6.prefix = None;
                    return;
                }
                let Some(option) = ndp_option(b, 24, 2).filter(|o| o.len() >= 8) else {
                    return;
                };
                let mac: Mac = option[2..8].try_into().unwrap();
                self.v6.learn(target, mac, (self.now)());
                let waiting: Vec<Vec<u8>> = {
                    let mut out = Vec::new();
                    self.v6.pending.retain(|(hop, frame, _)| {
                        if *hop == target {
                            out.push(frame.clone());
                            false
                        } else {
                            true
                        }
                    });
                    out
                };
                for frame in waiting {
                    self.ether(mac, 0x86dd, &frame);
                }
            }
            _ => {}
        }
    }

    fn icmp_input(&mut self, src: Ip, b: &[u8]) {
        if b.len() >= 8 && b[0] == 8 && self.configured {
            let mut r = b.to_vec();
            r[0] = 0;
            r[2] = 0;
            r[3] = 0;
            let c = fold(sum16(0, &r));
            r[2..4].copy_from_slice(&c.to_be_bytes());
            self.ip_send(src, 1, &r);
        }
    }

    fn udp_input(&mut self, dst: Addr, src: Addr, b: &[u8]) {
        if b.len() < 8 {
            return;
        }
        let (sport, dport, len) = (be16(b, 0), be16(b, 2), be16(b, 4) as usize);
        if len < 8 || len > b.len() {
            return;
        }
        let data = &b[8..len];
        if matches!(dst, Addr::V4(_)) && dport == 68 && sport == 67 {
            return self.dhcp_input(data);
        }
        for s in self.sockets.iter_mut() {
            if let Socket::Udp(u) = s
                && u.local_port == dport
                && u.local_ip.receives(u.v6only, dst)
                && u.peer.is_none_or(|(ip, port)| ip == src && port == sport)
            {
                if u.queue.len() < 64 {
                    u.queue.push_back((src, sport, data.to_vec()));
                }
                return;
            }
        }
    }

    fn tcp_reset(
        &mut self,
        local: Addr,
        remote: Addr,
        local_port: u16,
        remote_port: u16,
        ack: u32,
    ) {
        let mut s = vec![0u8; 20];
        s[0..2].copy_from_slice(&local_port.to_be_bytes());
        s[2..4].copy_from_slice(&remote_port.to_be_bytes());
        s[8..12].copy_from_slice(&ack.to_be_bytes());
        s[12] = 5 << 4;
        s[13] = 0x14; // RST | ACK
        let c = fold(sum16(pseudo_sum_addr(local, remote, 6, 20), &s));
        s[16..18].copy_from_slice(&c.to_be_bytes());
        self.ip_send_from(local, remote, 6, &s);
    }

    /// Parses the option area of a TCP header: returns whether the peer
    /// advertised SACK and appends every SACK block it sent.
    fn parse_tcp_options(mut options: &[u8], blocks: &mut Vec<(u32, u32)>) -> bool {
        let mut permitted = false;
        while let Some((&kind, rest)) = options.split_first() {
            if kind == 0 {
                break;
            }
            if kind == 1 {
                options = rest;
                continue;
            }
            let Some((&length, _)) = rest.split_first() else {
                break;
            };
            let length = length as usize;
            if length < 2 || length > options.len() {
                break;
            }
            if kind == 4 && length == 2 {
                permitted = true;
            }
            if kind == 5 && length >= 10 && (length - 2).is_multiple_of(8) {
                for block in options[2..length].as_chunks::<8>().0 {
                    let left = u32::from_be_bytes(block[0..4].try_into().unwrap());
                    let right = u32::from_be_bytes(block[4..8].try_into().unwrap());
                    if left != right {
                        blocks.push((left, right));
                    }
                }
            }
            options = &options[length..];
        }
        permitted
    }

    fn tcp_input(&mut self, dst: Addr, src: Addr, b: &[u8]) {
        if b.len() < 20 {
            return;
        }
        let (sport, dport) = (be16(b, 0), be16(b, 2));
        let (seq, ack) = (be32(b, 4), be32(b, 8));
        let off = ((b[12] >> 4) as usize) * 4;
        let flags = b[13];
        let wnd = be16(b, 14) as u32;
        if off < 20 || off > b.len() {
            return;
        }
        let data = &b[off..];
        let mut sack_blocks = Vec::new();
        let peer_sack = Self::parse_tcp_options(&b[20..off], &mut sack_blocks);
        let now = (self.now)();
        // A later SYN may replace a connection in TIME_WAIT (RFC 6191).
        for slot in self.sockets.iter_mut() {
            if flags & 0x12 == 0x02
                && matches!(slot, Socket::Tcp(t)
                    if t.state == TcpState::TimeWait
                        && t.orphan_since.is_some()
                        && t.local_port == dport
                        && t.remote_port == sport
                        && t.remote == src
                        && (seq.wrapping_sub(t.rcv_nxt) as i32) > 0)
            {
                *slot = Socket::Free;
            }
        }
        let total_buffered = self.tcp_buffered();
        // A new connection to the same peer wins over one in TIME_WAIT.
        let waiting = |s: &Socket| matches!(s, Socket::Tcp(t) if t.state == TcpState::TimeWait);
        let matching = |s: &Socket| {
            matches!(s, Socket::Tcp(t)
                if t.local_port == dport
                    && t.remote_port == sport
                    && t.remote == src
                    && t.state != TcpState::Closed
                    && (t.local_ip == dst || t.local_ip.is_unspecified()))
        };
        let existing = self
            .sockets
            .iter()
            .position(|s| matching(s) && !waiting(s))
            .or_else(|| self.sockets.iter().position(matching));
        if existing.is_none() {
            let listener = self.sockets.iter().position(|s| {
                matches!(s, Socket::Listener(l)
                    if l.local_port == dport
                        && l.local_ip.receives(l.v6only, dst))
            });
            if let Some(li) = listener {
                if flags & 0x12 != 0x02 {
                    return;
                }
                let (backlog, bound_ip) = match &self.sockets[li] {
                    Socket::Listener(l) => (l.backlog, l.local_ip),
                    _ => return,
                };
                // A wildcard listener hands out the address the SYN reached.
                let in_use = self
                    .sockets
                    .iter()
                    .filter(|s| matches!(s, Socket::Tcp(t) if t.listener == Some(li)))
                    .count();
                // A full backlog drops its most retried half-open connection,
                // so spoofed SYNs cannot lock real clients out.
                let stale = self
                    .sockets
                    .iter()
                    .enumerate()
                    .filter_map(|(i, s)| match s {
                        Socket::Tcp(t)
                            if t.listener == Some(li) && t.state == TcpState::SynReceived =>
                        {
                            Some((i, (t.retries, u64::MAX - t.retransmit_at)))
                        }
                        _ => None,
                    })
                    .max_by_key(|&(_, age)| age);
                if in_use >= backlog
                    && let Some((i, _)) = stale
                {
                    {
                        self.sockets[i] = Socket::Free;
                    }
                }
                if in_use >= backlog && stale.is_none() {
                    self.tcp_reset(dst, src, dport, sport, seq.wrapping_add(1));
                    return;
                }
                if self.tcp_count() >= MAX_TCP {
                    return;
                }
                let iss = initial_seq(now, dport, sport);
                let child = match self.sockets.iter().position(|s| matches!(s, Socket::Free)) {
                    Some(i) => i,
                    None => {
                        self.sockets.push(Socket::Free);
                        self.sockets.len() - 1
                    }
                };
                self.sockets[child] = Socket::Tcp(Tcp {
                    state: TcpState::SynReceived,
                    local_ip: if bound_ip.is_unspecified() {
                        dst
                    } else {
                        bound_ip
                    },
                    local_port: dport,
                    remote: src,
                    remote_port: sport,
                    snd_una: iss.wrapping_add(1),
                    snd_nxt: iss.wrapping_add(1),
                    snd_wnd: wnd,
                    unacked: VecDeque::new(),
                    pending: VecDeque::new(),
                    rcv_nxt: seq.wrapping_add(1),
                    received: VecDeque::new(),
                    out_of_order: Vec::new(),
                    fin_received: false,
                    fin_queued: false,
                    fin_sent: false,
                    error: 0,
                    rto_ms: 1000,
                    retransmit_at: now + 1000,
                    retries: 0,
                    dup_acks: 0,
                    cwnd: 10 * MSS,
                    ssthresh: usize::MAX,
                    recover: None,
                    ack_due: None,
                    peer_scale: window_scale(&b[20..off]),
                    sack_permitted: peer_sack,
                    sacked: Vec::new(),
                    syn_acked: false,
                    orphan_since: None,
                    listener: Some(li),
                });
                self.tcp_segment(child, 0x12, iss, &[]);
                return;
            }
            let ack_no = seq
                .wrapping_add(data.len() as u32)
                .wrapping_add(u32::from(flags & 0x02 != 0))
                .wrapping_add(u32::from(flags & 0x01 != 0));
            self.tcp_reset(dst, src, dport, sport, ack_no);
            return;
        }
        let idx = existing.unwrap();
        let mut reply_ack = false;
        let mut newly_established = false;
        let mut fast_retransmit = false;
        {
            let Socket::Tcp(t) = &mut self.sockets[idx] else {
                return;
            };
            if flags & 0x04 != 0 {
                match t.rst_check(flags, seq, ack) {
                    Rst::Accept => {}
                    Rst::Ignore => return,
                    Rst::Challenge => {
                        let next = t.snd_nxt;
                        self.tcp_segment(idx, 0x10, next, &[]);
                        return;
                    }
                }
                t.error = if t.state == TcpState::SynSent {
                    ECONNREFUSED
                } else {
                    ECONNRESET
                };
                t.state = TcpState::Closed;
                if t.listener.is_some() && !t.syn_acked {
                    self.sockets[idx] = Socket::Free;
                }
                return;
            }
            if t.state == TcpState::SynReceived {
                if flags & 0x10 != 0 && ack == t.snd_nxt {
                    t.snd_una = ack;
                    t.snd_wnd = wnd << t.peer_scale.unwrap_or(0);
                    t.state = TcpState::Established;
                    t.syn_acked = true;
                    t.retries = 0;
                    t.retransmit_at = now + t.rto_ms;
                    newly_established = true;
                } else {
                    return;
                }
            } else if t.state == TcpState::SynSent {
                if flags & 0x12 == 0x12 && ack == t.snd_nxt {
                    t.sack_permitted = peer_sack;
                    t.peer_scale = window_scale(&b[20..off]);
                    t.rcv_nxt = seq.wrapping_add(1);
                    t.snd_una = ack;
                    t.snd_wnd = wnd;
                    t.syn_acked = true;
                    t.state = TcpState::Established;
                    t.retries = 0;
                    reply_ack = true;
                } else {
                    return;
                }
            } else {
                // ACK processing.
                if peer_sack {
                    t.sack_permitted = true;
                }
                if t.sack_permitted && !sack_blocks.is_empty() {
                    t.update_sacked(&sack_blocks);
                }
                if flags & 0x10 != 0 {
                    let acked = ack.wrapping_sub(t.snd_una);
                    let in_flight = t.snd_nxt.wrapping_sub(t.snd_una);
                    if acked > 0 && acked <= in_flight {
                        let mut n = acked as usize;
                        if t.fin_sent && ack == t.snd_nxt {
                            n -= 1; // the FIN
                            match t.state {
                                TcpState::FinWait1 => t.state = TcpState::FinWait2,
                                TcpState::LastAck => t.state = TcpState::Closed,
                                _ => {}
                            }
                        }
                        let n = n.min(t.unacked.len());
                        t.unacked.drain(..n);
                        t.snd_una = ack;
                        t.retries = 0;
                        t.dup_acks = 0;
                        // A partial ACK exposes the next hole: resend it now.
                        match t.recover {
                            Some(end) if (ack.wrapping_sub(end) as i32) < 0 => {
                                fast_retransmit = true;
                            }
                            _ => t.recover = None,
                        }
                        let grow = if t.recover.is_some() {
                            0
                        } else if t.cwnd < t.ssthresh {
                            (acked as usize).min(MSS)
                        } else {
                            (MSS * MSS / t.cwnd).max(1)
                        };
                        t.cwnd = (t.cwnd + grow).min(1 << 20);
                        t.sacked
                            .retain(|(_, right)| (right.wrapping_sub(ack) as i32) > 0);
                        t.retransmit_at = now + t.rto_ms;
                    } else if acked == 0
                        && in_flight > 0
                        && data.is_empty()
                        && flags == 0x10
                        && t.note_duplicate_ack()
                    {
                        fast_retransmit = true;
                        t.ssthresh = (in_flight as usize / 2).max(2 * MSS);
                        t.cwnd = t.ssthresh;
                        t.recover = Some(t.snd_nxt);
                    } else {
                        t.dup_acks = 0;
                    }
                    t.snd_wnd = wnd << t.peer_scale.unwrap_or(0);
                    // A peer that answers zero-window probes is alive: keep
                    // probing instead of timing the connection out.
                    if wnd == 0 {
                        t.retries = 0;
                    }
                }
                // In-order data is delivered; future segments wait in the
                // out-of-order buffer until the missing gap arrives.
                if !data.is_empty() {
                    let expected = t.rcv_nxt;
                    if total_buffered < RECV_BUDGET || t.buffered() < RECV_FLOOR {
                        t.receive_data(seq, data);
                    }
                    // Delay only the first of two plainly in-order segments.
                    if seq == expected
                        && t.rcv_nxt == expected.wrapping_add(data.len() as u32)
                        && t.out_of_order.is_empty()
                        && t.ack_due.is_none()
                        && flags & 0x01 == 0
                    {
                        t.ack_due = Some(now + ACK_DELAY_MS);
                    } else {
                        reply_ack = true;
                    }
                }
                // A repeated FIN means our last ACK was lost.
                if flags & 0x01 != 0 && t.state == TcpState::TimeWait {
                    reply_ack = true;
                }
                if flags & 0x01 != 0
                    && seq.wrapping_add(data.len() as u32) == t.rcv_nxt
                    && !t.fin_received
                {
                    t.rcv_nxt = t.rcv_nxt.wrapping_add(1);
                    t.fin_received = true;
                    t.state = match t.state {
                        TcpState::Established => TcpState::CloseWait,
                        TcpState::FinWait1 | TcpState::FinWait2 => TcpState::TimeWait,
                        s => s,
                    };
                    if t.state == TcpState::TimeWait {
                        t.retransmit_at = now + TIME_WAIT_MS;
                    }
                    reply_ack = true;
                }
            }
        }
        if fast_retransmit {
            let now = (self.now)();
            let resend = match &self.sockets[idx] {
                Socket::Tcp(t) => t.retransmit_segment(),
                _ => None,
            };
            if let Some((seq, chunk)) = resend {
                if let Socket::Tcp(t) = &mut self.sockets[idx] {
                    t.retransmit_at = now + t.rto_ms;
                }
                self.tcp_segment(idx, 0x18, seq, &chunk);
            }
        }
        if newly_established {
            let listener = match &self.sockets[idx] {
                Socket::Tcp(t) => t.listener,
                _ => None,
            };
            if let Some(li) = listener
                && let Some(Socket::Listener(l)) = self.sockets.get_mut(li)
            {
                l.pending.push_back(idx);
            }
        }
        if reply_ack {
            let Socket::Tcp(t) = &self.sockets[idx] else {
                return;
            };
            let seq = t.snd_nxt;
            self.tcp_segment(idx, 0x10, seq, &[]);
        }
        self.tcp_output(idx);
    }

    /// Sends pending data and a queued FIN as the peer window allows.
    fn tcp_output(&mut self, idx: usize) {
        loop {
            let Socket::Tcp(t) = &mut self.sockets[idx] else {
                return;
            };
            if !matches!(t.state, TcpState::Established | TcpState::CloseWait) {
                return;
            }
            let in_flight = t.unacked.len();
            let window = (t.snd_wnd as usize).max(1).min(t.cwnd);
            if !t.pending.is_empty() && in_flight < window {
                let n = t.pending.len().min(MSS).min(window - in_flight);
                let chunk: Vec<u8> = t.pending.drain(..n).collect();
                t.unacked.extend(&chunk);
                let seq = t.snd_nxt;
                t.snd_nxt = t.snd_nxt.wrapping_add(n as u32);
                if in_flight == 0 {
                    t.retransmit_at = (self.now)() + t.rto_ms;
                }
                self.tcp_segment(idx, 0x18, seq, &chunk);
                continue;
            }
            if t.pending.is_empty() && t.fin_queued && !t.fin_sent {
                t.fin_sent = true;
                let seq = t.snd_nxt;
                t.snd_nxt = t.snd_nxt.wrapping_add(1);
                t.state = if t.state == TcpState::CloseWait {
                    TcpState::LastAck
                } else {
                    TcpState::FinWait1
                };
                t.retransmit_at = (self.now)() + t.rto_ms;
                self.tcp_segment(idx, 0x11, seq, &[]);
            }
            return;
        }
    }

    /// Retransmission timers, ARP and DHCP retries.
    fn timers(&mut self) {
        let now = (self.now)();
        self.arp_wait
            .retain(|(_, _, t)| now.saturating_sub(*t) < 3000);
        if self.dev.is_some() {
            self.dhcp_timer(now);
            self.v6_timers();
        }
        let mut time_wait = Vec::new();
        for (i, slot) in self.sockets.iter_mut().enumerate() {
            if let Socket::Tcp(t) = slot
                && let Some(since) = t.orphan_since
            {
                let done = match t.state {
                    TcpState::Closed => true,
                    TcpState::TimeWait => now >= t.retransmit_at,
                    _ => now.saturating_sub(since) > 30_000,
                };
                if done {
                    *slot = Socket::Free;
                } else if t.state == TcpState::TimeWait {
                    time_wait.push((t.retransmit_at, i));
                }
            }
        }
        time_wait.sort_unstable();
        let excess = time_wait.len().saturating_sub(MAX_TIME_WAIT);
        for &(_, i) in &time_wait[..excess] {
            self.sockets[i] = Socket::Free;
        }
        for idx in 0..self.sockets.len() {
            if let Socket::Tcp(t) = &self.sockets[idx]
                && t.ack_due.is_some_and(|due| now >= due)
            {
                let seq = t.snd_nxt;
                self.tcp_segment(idx, 0x10, seq, &[]);
            }
        }
        for idx in 0..self.sockets.len() {
            let Socket::Tcp(t) = &mut self.sockets[idx] else {
                continue;
            };
            let outstanding = matches!(t.state, TcpState::SynSent | TcpState::SynReceived)
                || !t.unacked.is_empty()
                || (t.fin_sent && t.snd_una != t.snd_nxt);
            if !outstanding || now < t.retransmit_at || t.state == TcpState::Closed {
                continue;
            }
            t.retries += 1;
            if t.retries > 8 {
                // Nobody will ever accept a half-open child: free it.
                if t.state == TcpState::SynReceived {
                    self.sockets[idx] = Socket::Free;
                    continue;
                }
                t.error = ETIMEDOUT;
                t.state = TcpState::Closed;
                continue;
            }
            t.rto_ms = (t.rto_ms * 2).min(16_000);
            t.retransmit_at = now + t.rto_ms;
            let una = t.snd_una;
            t.ssthresh = (t.unacked.len() / 2).max(2 * MSS);
            t.cwnd = MSS;
            t.recover = None;
            if matches!(t.state, TcpState::SynSent | TcpState::SynReceived) {
                let flags = if t.state == TcpState::SynSent {
                    0x02
                } else {
                    0x12
                };
                self.tcp_segment(idx, flags, una.wrapping_sub(1), &[]);
            } else {
                let resend = t.retransmit_segment();
                let fin_sent = t.fin_sent;
                if let Some((seq, chunk)) = resend {
                    self.tcp_segment(idx, 0x18, seq, &chunk);
                } else if fin_sent {
                    self.tcp_segment(idx, 0x11, una, &[]);
                }
            }
        }
    }

    // --- DHCP ----------------------------------------------------------------

    fn dhcp_packet(&mut self, kind: u8, xid: u32, requested: Option<(Ip, Ip)>) {
        let mut p = vec![0u8; 240];
        p[0] = 1;
        p[1] = 1;
        p[2] = 6;
        p[4..8].copy_from_slice(&xid.to_be_bytes());
        p[10] = 0x80; // broadcast reply
        p[28..34].copy_from_slice(&self.mac());
        if kind == 3 && requested.is_none() {
            p[12..16].copy_from_slice(&self.ip); // renewing: ciaddr
        }
        p[236..240].copy_from_slice(&[99, 130, 83, 99]);
        p.extend_from_slice(&[53, 1, kind]);
        if let Some((ip, server)) = requested {
            p.extend_from_slice(&[50, 4]);
            p.extend_from_slice(&ip);
            p.extend_from_slice(&[54, 4]);
            p.extend_from_slice(&server);
        }
        p.extend_from_slice(&[55, 3, 1, 3, 6, 255]);
        self.udp_send(Addr::V4(self.ip), 68, Addr::V4([255; 4]), 67, &p);
    }

    fn dhcp_input(&mut self, d: &[u8]) {
        if d.len() < 240 || d[0] != 2 || d[236..240] != [99, 130, 83, 99] {
            return;
        }
        let xid = be32(d, 4);
        let yiaddr: Ip = d[16..20].try_into().unwrap();
        let (mut kind, mut mask, mut router, mut dns, mut server) = (0u8, None, None, None, None);
        let mut lease = u32::MAX;
        let mut i = 240;
        while i + 1 < d.len() && d[i] != 255 {
            if d[i] == 0 {
                i += 1;
                continue;
            }
            let (code, len) = (d[i], d[i + 1] as usize);
            let v = &d[(i + 2).min(d.len())..(i + 2 + len).min(d.len())];
            let ip = |v: &[u8]| -> Option<Ip> { v.get(..4).map(|s| s.try_into().unwrap()) };
            match code {
                53 => kind = v.first().copied().unwrap_or(0),
                1 => mask = ip(v),
                3 => router = ip(v),
                6 => dns = ip(v),
                54 => server = ip(v),
                51 => lease = ip(v).map_or(u32::MAX, u32::from_be_bytes),
                _ => {}
            }
            i += 2 + len;
        }
        let now = (self.now)();
        match self.dhcp {
            Dhcp::Discovering { xid: x, .. } if x == xid && kind == 2 => {
                let server = server.unwrap_or([0; 4]);
                self.dhcp = Dhcp::Requesting {
                    xid,
                    offered: yiaddr,
                    server,
                    next: now + 2000,
                    tries: 0,
                };
                self.dhcp_packet(3, xid, Some((yiaddr, server)));
            }
            Dhcp::Requesting { xid: x, .. } if x == xid && kind == 5 => {
                self.configure(yiaddr, mask.unwrap_or([255, 255, 255, 0]), router, dns);
                self.dhcp = dhcp_bound(xid, now, lease);
            }
            Dhcp::Bound { xid: x, .. } if x == xid && kind == 5 => {
                self.dhcp = dhcp_bound(xid, now, lease);
            }
            Dhcp::Bound { xid: x, .. } if x == xid && kind == 6 => self.dhcp_expire(now),
            _ => {}
        }
    }

    fn dhcp_timer(&mut self, now: u64) {
        match self.dhcp {
            Dhcp::Bound { expire, .. } if now >= expire => self.dhcp_expire(now),
            Dhcp::Bound { xid, renew, expire } if now >= renew => {
                self.dhcp = Dhcp::Bound {
                    xid,
                    renew: now + 60_000,
                    expire,
                };
                self.dhcp_packet(3, xid, None);
            }
            Dhcp::Discovering { xid, next, tries } if now >= next => {
                if tries >= 4 {
                    // QEMU user networking defaults.
                    self.configure(
                        [10, 0, 2, 15],
                        [255, 255, 255, 0],
                        Some([10, 0, 2, 2]),
                        Some([10, 0, 2, 3]),
                    );
                    self.dhcp = Dhcp::Idle;
                } else {
                    self.dhcp = Dhcp::Discovering {
                        xid,
                        next: now + 1500,
                        tries: tries + 1,
                    };
                    self.dhcp_packet(1, xid, None);
                }
            }
            Dhcp::Requesting {
                xid,
                offered,
                server,
                next,
                tries,
            } if now >= next => {
                if tries >= 3 {
                    self.dhcp = Dhcp::Discovering {
                        xid: xid.wrapping_add(1),
                        next: now,
                        tries: 0,
                    };
                } else {
                    self.dhcp = Dhcp::Requesting {
                        xid,
                        offered,
                        server,
                        next: now + 2000,
                        tries: tries + 1,
                    };
                    self.dhcp_packet(3, xid, Some((offered, server)));
                }
            }
            _ => {}
        }
    }

    /// The lease is gone: drop the address and start over.
    fn dhcp_expire(&mut self, now: u64) {
        self.ip = [0; 4];
        self.configured = false;
        self.dhcp = Dhcp::Discovering {
            xid: (now as u32) | 1,
            next: now,
            tries: 0,
        };
    }

    fn configure(&mut self, ip: Ip, mask: Ip, router: Option<Ip>, dns: Option<Ip>) {
        self.ip = ip;
        self.mask = mask;
        self.gateway = router.unwrap_or([0; 4]);
        self.dns = dns.unwrap_or(self.gateway);
        self.configured = true;
    }
}

// --- Public API ----------------------------------------------------------------

/// Brings up the interface on `transport`. Returns the MAC address.
pub fn init(
    transport: Transport,
    hal: DmaHal,
    now_ms: fn() -> u64,
) -> Result<[u8; 6], &'static str> {
    let irq_device = match transport {
        Transport::Mmio { base } => base | 1,
        Transport::Pci { io } => io as usize,
    };
    let nic = Virtio::new(transport, hal)?;
    let mac = nic.mac;
    start_stack(mac, alloc::boxed::Box::new(nic), now_ms);
    IRQ_DEVICE.store(irq_device, Ordering::Release);
    Ok(mac)
}

fn start_stack(mac: Mac, nic: alloc::boxed::Box<dyn Nic>, now_ms: fn() -> u64) {
    let mut stack = Stack::new(Some(Device { mac, nic }), now_ms);
    stack.dhcp_timer(now_ms());
    *NET.lock() = Some(stack);
}

/// Runs the stack, polled, on a card other than VirtIO.
pub fn register(mac: Mac, nic: alloc::boxed::Box<dyn Nic>, now_ms: fn() -> u64, log: fn(&str)) {
    // A loopback-only stack, if installed, already has its thread.
    let running = NET.lock().is_some();
    start_stack(mac, nic, now_ms);
    set_logger(log);
    if !running {
        crate::sched::spawn("net", thread_main, 0);
    }
}

/// Whether a network card drives the stack (loopback alone does not count).
pub fn is_present() -> bool {
    NET.lock().as_ref().is_some_and(|stack| stack.dev.is_some())
}

/// Installs a loopback-only stack when no network card came up.
fn start_loopback(now_ms: fn() -> u64) {
    let mut net = NET.lock();
    if net.is_none() {
        *net = Some(Stack::new(None, now_ms));
        crate::sched::spawn("net", thread_main, 0);
    }
}

/// A frame from the wire claiming a loopback address: forged, to be dropped.
fn martian(f: &[u8]) -> bool {
    let Some((head, p)) = f.split_at_checked(14) else {
        return false;
    };
    match be16(head, 12) {
        0x0800 if p.len() >= 20 => p[12] == 127 || p[16] == 127,
        0x86dd if p.len() >= 40 => p[8..24] == LOOPBACK6 || p[24..40] == LOOPBACK6,
        _ => false,
    }
}

/// Processes received frames and timers. Called by the network thread and
/// while syscalls wait.
pub fn poll() {
    let mut frames = Vec::new();
    let mut configured_now = None;
    let looped;
    {
        let mut guard = NET.lock();
        let Some(stack) = guard.as_mut() else { return };
        let was = stack.configured;
        if let Some(dev) = &mut stack.dev {
            dev.nic.receive(&mut frames);
        }
        looped = core::mem::take(&mut stack.looped);
        for f in frames.iter().filter(|f| !martian(f)) {
            stack.input(f);
        }
        stack.timers();
        if !was && stack.configured {
            configured_now = Some((stack.ip, stack.gateway, stack.dns));
        }
        let pending: Vec<usize> = (0..stack.sockets.len()).collect();
        for i in pending {
            stack.tcp_output(i);
        }
    }
    if looped || !frames.is_empty() {
        // Sockets may have become readable: wake poll/ppoll/epoll waiters.
        crate::files::wake_poll();
    }
    if let Some((ip, gw, dns)) = configured_now {
        write_resolv_conf(dns);
        log_config(ip, gw, dns);
    }
    if IRQ_PENDING.swap(false, Ordering::AcqRel)
        && let Some(rearm) = *IRQ_REARM.lock()
    {
        rearm();
    }
}

static LOGGER: SpinLock<Option<fn(&str)>> = SpinLock::new(None);

/// Sets a function that prints network status lines (serial console).
pub fn set_logger(f: fn(&str)) {
    *LOGGER.lock() = Some(f);
}

fn fmt_ip(ip: Ip) -> alloc::string::String {
    alloc::format!("{}.{}.{}.{}", ip[0], ip[1], ip[2], ip[3])
}

fn log_config(ip: Ip, gw: Ip, dns: Ip) {
    if let Some(f) = *LOGGER.lock() {
        f(&alloc::format!(
            "[OK] Network: IPv4 {} gateway {} DNS {} (/etc/resolv.conf)\n",
            fmt_ip(ip),
            fmt_ip(gw),
            fmt_ip(dns)
        ));
    }
}

fn write_resolv_conf(dns: Ip) {
    let mut written = RESOLV_WRITTEN.lock();
    if *written {
        return;
    }
    let text = alloc::format!(
        "# Written by the IRON OS DHCP client\nnameserver {}\n",
        fmt_ip(dns)
    );
    if crate::vfs::with(|fs| {
        fs.write_file("/etc/resolv.conf", text.as_bytes(), 0o644)
            .ok()
    })
    .flatten()
    .is_some()
    {
        *written = true;
    }
}

/// Interface address once configured.
pub fn address() -> Option<(Ip, Ip, Ip)> {
    let g = NET.lock();
    let s = g.as_ref()?;
    s.configured.then_some((s.ip, s.gateway, s.dns))
}

/// The network card, for `NETLINK_ROUTE`: its MAC and every address with its
/// prefix length. `None` without a card.
pub fn card() -> Option<(Mac, Vec<(Addr, u8)>)> {
    let g = NET.lock();
    let s = g.as_ref()?;
    let mac = s.dev.as_ref()?.mac;
    let mut addresses = Vec::new();
    if s.configured {
        let prefix = u32::from_be_bytes(s.mask).leading_ones() as u8;
        addresses.push((Addr::V4(s.ip), prefix));
    }
    if s.v6.global_ready
        && let Some(global) = s.v6.global
    {
        addresses.push((Addr::V6(global), 64));
    }
    addresses.push((Addr::V6(s.v6.link_local), 64));
    Some((mac, addresses))
}

/// Body of the kernel network thread: processes the device, then sleeps until
/// the next interrupt. The timeout is only a safety net (2 ms while polling).
pub fn thread_main(_: usize) {
    loop {
        poll();
        let seen = WAKE_SEQ.load(Ordering::Acquire);
        // With interrupts routed the thread sleeps until the device raises
        // one; the timeout is only a safety net in case an interrupt is lost.
        let timeout = if IRQ_ENABLED.load(Ordering::Acquire) {
            20
        } else {
            2
        };
        crate::sched::wait_until_timeout(NET_CHANNEL, Some(timeout), || {
            WAKE_SEQ.load(Ordering::Acquire) != seen
        });
    }
}

fn with_stack<R>(f: impl FnOnce(&mut Stack) -> R) -> Result<R, i64> {
    let mut g = NET.lock();
    g.as_mut().map(f).ok_or(ENETDOWN)
}

/// Waits (polling the device) until `ready` or the timeout.
fn wait(timeout_ms: u64, mut ready: impl FnMut(&mut Stack) -> bool) -> Result<bool, i64> {
    let start = with_stack(|s| (s.now)())?;
    loop {
        poll();
        let (done, now) = with_stack(|s| (ready(s), (s.now)()))?;
        if done {
            return Ok(true);
        }
        if now.saturating_sub(start) >= timeout_ms {
            return Ok(false);
        }
        if crate::sched::is_initialized() {
            crate::sched::sleep_ms(1);
        }
    }
}

/// Creates a socket of `family` (`2` = IPv4, `10` = IPv6).
pub fn socket(kind: Kind, family: u16) -> Result<usize, i64> {
    with_stack(|s| {
        let sock = match kind {
            Kind::Stream => Socket::TcpFresh {
                family,
                v6only: false,
                local_ip: Addr::unspecified(family),
                local_port: 0,
            },
            Kind::Datagram => {
                let port = s.alloc_port();
                Socket::Udp(Udp {
                    family,
                    v6only: false,
                    local_ip: Addr::unspecified(family),
                    local_port: port,
                    peer: None,
                    queue: VecDeque::new(),
                })
            }
        };
        match s.sockets.iter().position(|x| matches!(x, Socket::Free)) {
            Some(i) => {
                s.sockets[i] = sock;
                i
            }
            None => {
                s.sockets.push(sock);
                s.sockets.len() - 1
            }
        }
    })
}

/// Binds a socket to a local address and port. A zero port asks the stack for
/// an ephemeral one; the chosen port is visible through `getsockname`.
pub fn bind(id: usize, ip: Addr, port: u16) -> Result<(), i64> {
    with_stack(|s| {
        let (tcp, family, v6only) = match s.sockets.get(id) {
            Some(Socket::TcpFresh { family, v6only, .. }) => (true, *family, *v6only),
            Some(Socket::Udp(u)) => (false, u.family, u.v6only),
            Some(Socket::Listener(_)) | Some(Socket::Tcp(_)) => return Err(EINVAL),
            _ => return Err(EBADF),
        };
        if !reaches(family, v6only, ip) {
            return Err(EINVAL);
        }
        let local = ip.is_unspecified()
            || ip.is_loopback()
            || matches!(ip, Addr::V4(v4) if s.configured && v4 == s.ip)
            || matches!(ip, Addr::V6(v6) if v6 == s.v6.link_local
                || (s.v6.global_ready && s.v6.global == Some(v6)));
        if !local {
            return Err(EADDRNOTAVAIL);
        }
        let port = if port == 0 { s.alloc_port() } else { port };
        if s.local_conflict(id, ip, v6only, port, tcp) {
            return Err(EADDRINUSE);
        }
        match s.sockets.get_mut(id) {
            Some(Socket::TcpFresh {
                local_ip,
                local_port,
                ..
            }) => {
                *local_ip = ip;
                *local_port = port;
                Ok(())
            }
            Some(Socket::Udp(u)) => {
                u.local_ip = ip;
                u.local_port = port;
                Ok(())
            }
            _ => Err(EINVAL),
        }
    })?
}

/// Puts a bound TCP socket in listen state. Re-listening only updates the
/// backlog.
pub fn listen(id: usize, backlog: usize) -> Result<(), i64> {
    with_stack(|s| {
        let backlog = backlog.clamp(1, 128);
        if let Some(Socket::Listener(l)) = s.sockets.get_mut(id) {
            l.backlog = backlog;
            return Ok(());
        }
        let (v6only, ip, port) = match s.sockets.get(id) {
            Some(Socket::TcpFresh {
                v6only,
                local_ip,
                local_port,
                ..
            }) => (*v6only, *local_ip, *local_port),
            _ => return Err(EINVAL),
        };
        let port = if port == 0 { s.alloc_port() } else { port };
        if s.local_conflict(id, ip, v6only, port, true) {
            return Err(EADDRINUSE);
        }
        s.sockets[id] = Socket::Listener(TcpListener {
            v6only,
            local_ip: ip,
            local_port: port,
            backlog,
            pending: VecDeque::new(),
        });
        Ok(())
    })?
}

/// Waits for a completed handshake on a listening socket and transfers the
/// connection to the caller (the listener no longer owns it).
pub fn accept(id: usize, nonblocking: bool) -> Result<usize, i64> {
    loop {
        let child = with_stack(|s| match s.sockets.get_mut(id) {
            Some(Socket::Listener(l)) => Ok(l.pending.pop_front()),
            Some(_) => Err(EINVAL),
            None => Err(EBADF),
        })??;
        if let Some(child) = child {
            let valid = with_stack(|s| {
                if let Some(Socket::Tcp(t)) = s.sockets.get_mut(child) {
                    t.listener = None;
                    true
                } else {
                    false
                }
            })?;
            if valid {
                return Ok(child);
            }
            continue;
        }
        if nonblocking {
            return Err(EAGAIN);
        }
        if !wait(120_000, |s| match s.sockets.get(id) {
            Some(Socket::Listener(l)) => !l.pending.is_empty(),
            _ => true,
        })? {
            return Err(ETIMEDOUT);
        }
    }
}

/// Whether a socket of `family` can talk to `ip`.
fn reaches(family: u16, v6only: bool, ip: Addr) -> bool {
    family == ip.family() || family == 10 && !v6only
}

/// A socket bound to one address cannot send from it to the other family.
fn route_from(local: Addr, ip: Addr) -> Result<(), i64> {
    if local.is_unspecified() || local.family() == ip.family() {
        Ok(())
    } else {
        Err(ENETUNREACH)
    }
}

/// `IPV6_V6ONLY`, which can only change before the socket has a port.
pub fn set_v6only(id: usize, value: bool) -> Result<(), i64> {
    with_stack(|s| match s.sockets.get_mut(id) {
        Some(Socket::TcpFresh {
            family: 10,
            v6only,
            local_port: 0,
            ..
        }) => {
            *v6only = value;
            Ok(())
        }
        Some(Socket::Udp(u)) if u.family == 10 => {
            u.v6only = value;
            Ok(())
        }
        _ => Err(EINVAL),
    })?
}

pub fn v6only(id: usize) -> bool {
    with_stack(|s| match s.sockets.get(id) {
        Some(Socket::TcpFresh { v6only, .. }) => *v6only,
        Some(Socket::Listener(l)) => l.v6only,
        Some(Socket::Udp(u)) => u.v6only,
        _ => false,
    })
    .unwrap_or(false)
}

/// Waits for DHCP (at most a few seconds) before the first connection.
fn wait_configured() -> Result<(), i64> {
    if wait(8000, |s| s.configured)? {
        Ok(())
    } else {
        Err(ENETUNREACH)
    }
}

pub fn connect(id: usize, ip: Addr, port: u16, nonblocking: bool) -> Result<(), i64> {
    let udp = with_stack(|s| match &mut s.sockets.get_mut(id) {
        Some(Socket::Udp(u)) => {
            if !reaches(u.family, u.v6only, ip) {
                return Err(EINVAL);
            }
            route_from(u.local_ip, ip)?;
            u.peer = Some((ip, port));
            Ok(true)
        }
        Some(Socket::TcpFresh {
            family,
            v6only,
            local_ip,
            ..
        }) => {
            if !reaches(*family, *v6only, ip) {
                return Err(EINVAL);
            }
            route_from(*local_ip, ip)?;
            Ok(false)
        }
        Some(Socket::Tcp(_)) | Some(Socket::Listener(_)) => Err(EISCONN),
        _ => Err(EBADF),
    })??;
    if !ip.is_loopback() {
        with_stack(|s| s.require_nic())??;
        if let Addr::V6(dst) = ip {
            let source = with_stack(|s| s.v6.source_for(dst))?;
            if source.is_none() {
                return Err(ENETUNREACH);
            }
        } else {
            wait_configured()?;
        }
    }
    if udp {
        return Ok(());
    }
    with_stack(|s| {
        let (bound_ip, bound_port) = match s.sockets.get(id) {
            Some(Socket::TcpFresh {
                local_ip,
                local_port,
                ..
            }) => (*local_ip, *local_port),
            _ => return Err(EBADF),
        };
        let local_port = if bound_port != 0 {
            bound_port
        } else {
            s.alloc_port()
        };
        let local_ip = if ip.is_loopback() {
            if ip.family() == 10 {
                Addr::V6(LOOPBACK6)
            } else {
                Addr::V4(LOOPBACK)
            }
        } else if !bound_ip.is_unspecified() {
            bound_ip
        } else if let Addr::V6(dst) = ip {
            Addr::V6(s.v6.source_for(dst).unwrap_or(ANY6))
        } else {
            Addr::V4(s.ip)
        };
        if s.tcp_count() >= MAX_TCP {
            return Err(EADDRNOTAVAIL);
        }
        let now = (s.now)();
        let iss = initial_seq(now, local_port, port);
        s.sockets[id] = Socket::Tcp(Tcp {
            state: TcpState::SynSent,
            local_ip,
            local_port,
            remote: ip,
            remote_port: port,
            snd_una: iss.wrapping_add(1),
            snd_nxt: iss.wrapping_add(1),
            snd_wnd: 0,
            unacked: VecDeque::new(),
            pending: VecDeque::new(),
            rcv_nxt: 0,
            received: VecDeque::new(),
            out_of_order: Vec::new(),
            fin_received: false,
            fin_queued: false,
            fin_sent: false,
            error: 0,
            rto_ms: 1000,
            retransmit_at: now + 1000,
            retries: 0,
            dup_acks: 0,
            cwnd: 10 * MSS,
            ssthresh: usize::MAX,
            recover: None,
            ack_due: None,
            peer_scale: None,
            sack_permitted: false,
            sacked: Vec::new(),
            syn_acked: false,
            orphan_since: None,
            listener: None,
        });
        s.tcp_segment(id, 0x02, iss, &[]);
        Ok(())
    })??;
    if nonblocking {
        return Err(EINPROGRESS);
    }
    wait(75_000, |s| match &s.sockets[id] {
        Socket::Tcp(t) => t.state != TcpState::SynSent,
        _ => true,
    })?;
    with_stack(|s| match &s.sockets[id] {
        Socket::Tcp(t) if t.state == TcpState::Established => Ok(()),
        Socket::Tcp(t) if t.state == TcpState::SynSent => Err(ETIMEDOUT),
        Socket::Tcp(t) => Err(if t.error != 0 { t.error } else { ECONNREFUSED }),
        _ => Err(EBADF),
    })?
}

/// Sends on a connected socket (UDP: to `to` or the connected peer).
pub fn send(
    id: usize,
    data: &[u8],
    to: Option<(Addr, u16)>,
    nonblocking: bool,
) -> Result<usize, i64> {
    let (is_udp, udp_dst) = with_stack(|s| match s.sockets.get(id) {
        Some(Socket::Udp(u)) => Ok((true, to.or(u.peer))),
        Some(Socket::Tcp(_)) | Some(Socket::TcpFresh { .. }) | Some(Socket::Listener(_)) => {
            Ok((false, None))
        }
        _ => Err(EBADF),
    })??;
    if is_udp {
        let (ip, _dport) = udp_dst.ok_or(EDESTADDRREQ)?;
        if !ip.is_loopback() {
            with_stack(|s| s.require_nic())??;
            if ip.family() == 10 {
                return Err(ENETUNREACH); // no global IPv6 yet
            }
            wait_configured()?;
        }
        return with_stack(|s| {
            let Some(Socket::Udp(u)) = s.sockets.get(id) else {
                return Err(EBADF);
            };
            if !reaches(u.family, u.v6only, ip) {
                return Err(EINVAL);
            }
            route_from(u.local_ip, ip)?;
            let (port, peer, local_ip) = (u.local_port, u.peer, u.local_ip);
            let (ip, dport) = to.or(peer).ok_or(EDESTADDRREQ)?;
            let limit = if ip.family() == 10 {
                MTU - 48
            } else {
                MTU - 28
            };
            if data.len() > limit {
                return Err(EMSGSIZE);
            }
            let src = if ip.is_loopback() {
                if ip.family() == 10 {
                    Addr::V6(LOOPBACK6)
                } else {
                    Addr::V4(LOOPBACK)
                }
            } else if !local_ip.is_unspecified() {
                local_ip
            } else {
                Addr::V4(s.ip)
            };
            s.udp_send(src, port, ip, dport, data);
            Ok(data.len())
        })?;
    }
    // TCP: queue up to 256 KiB, waiting for room.
    let mut sent = 0;
    while sent < data.len() {
        let room = with_stack(|s| match &s.sockets.get(id) {
            Some(Socket::Tcp(t)) if t.error != 0 => Err(t.error),
            Some(Socket::Tcp(t))
                if !matches!(t.state, TcpState::Established | TcpState::CloseWait) =>
            {
                Err(EPIPE)
            }
            Some(Socket::Tcp(t)) => {
                Ok((256 * 1024usize).saturating_sub(t.pending.len() + t.unacked.len()))
            }
            Some(Socket::TcpFresh { .. }) => Err(ENOTCONN),
            Some(Socket::Listener(_)) => Err(EPIPE),
            _ => Err(EBADF),
        })??;
        if room == 0 {
            if nonblocking {
                return if sent > 0 { Ok(sent) } else { Err(EAGAIN) };
            }
            wait(60_000, |s| match &s.sockets[id] {
                Socket::Tcp(t) => {
                    t.pending.len() + t.unacked.len() < 256 * 1024 || t.state == TcpState::Closed
                }
                _ => true,
            })?;
            continue;
        }
        let n = room.min(data.len() - sent);
        with_stack(|s| {
            if let Some(Socket::Tcp(t)) = s.sockets.get_mut(id) {
                t.pending.extend(&data[sent..sent + n]);
            }
            s.tcp_output(id);
        })?;
        sent += n;
    }
    Ok(sent)
}

/// Receives into `buf`; returns (bytes, source). 0 bytes = end of stream.
pub fn recv(
    id: usize,
    buf: &mut [u8],
    nonblocking: bool,
) -> Result<(usize, Option<(Addr, u16)>), i64> {
    loop {
        let r = with_stack(|s| -> Result<Option<(usize, Option<(Addr, u16)>)>, i64> {
            match s.sockets.get_mut(id) {
                Some(Socket::Tcp(t)) => {
                    if !t.received.is_empty() {
                        let n = buf.len().min(t.received.len());
                        for (b, v) in buf.iter_mut().zip(t.received.drain(..n)) {
                            *b = v;
                        }
                        return Ok(Some((n, Some((t.remote, t.remote_port)))));
                    }
                    if t.fin_received {
                        return Ok(Some((0, None)));
                    }
                    if t.error != 0 {
                        return Err(t.error);
                    }
                    if t.state == TcpState::Closed {
                        return Ok(Some((0, None)));
                    }
                    Ok(None)
                }
                Some(Socket::Udp(u)) => match u.queue.pop_front() {
                    Some((ip, port, d)) => {
                        let n = buf.len().min(d.len());
                        buf[..n].copy_from_slice(&d[..n]);
                        Ok(Some((n, Some((ip, port)))))
                    }
                    None => Ok(None),
                },
                Some(Socket::TcpFresh { .. }) => Err(ENOTCONN),
                Some(Socket::Listener(_)) => Err(EINVAL),
                _ => Err(EBADF),
            }
        })??;
        if let Some(r) = r {
            // A window update after the application drained data.
            with_stack(|s| {
                if let Some(Socket::Tcp(t)) = s.sockets.get(id)
                    && t.state == TcpState::Established
                    && r.0 > 0
                    && t.received.len() < RECV_WINDOW / 2
                {
                    let seq = t.snd_nxt;
                    s.tcp_segment(id, 0x10, seq, &[]);
                }
            })?;
            return Ok(r);
        }
        if nonblocking {
            return Err(EAGAIN);
        }
        wait(120_000, |s| match &s.sockets[id] {
            Socket::Tcp(t) => {
                !t.received.is_empty() || t.fin_received || t.state == TcpState::Closed
            }
            Socket::Udp(u) => !u.queue.is_empty(),
            _ => true,
        })?;
    }
}

/// (readable, writable, hung up) for poll.
pub fn readiness(id: usize) -> (bool, bool, bool) {
    poll();
    with_stack(|s| match s.sockets.get(id) {
        Some(Socket::Tcp(t)) => {
            let closed = t.state == TcpState::Closed;
            let readable = !t.received.is_empty() || t.fin_received || closed;
            let writable = matches!(t.state, TcpState::Established | TcpState::CloseWait)
                && t.pending.len() + t.unacked.len() < 256 * 1024;
            (readable, writable || closed, closed)
        }
        Some(Socket::Listener(l)) => (!l.pending.is_empty(), false, false),
        Some(Socket::Udp(u)) => (!u.queue.is_empty(), true, false),
        _ => (false, false, true),
    })
    .unwrap_or((false, false, true))
}

/// Pending error (`SO_ERROR`), cleared on read.
pub fn take_error(id: usize) -> i64 {
    with_stack(|s| match s.sockets.get_mut(id) {
        Some(Socket::Tcp(t)) => core::mem::take(&mut t.error),
        _ => 0,
    })
    .unwrap_or(0)
}

/// Local and remote endpoints.
/// Socket type and listening state for `getsockopt`.
pub fn kind(id: usize) -> Option<Kind> {
    with_stack(|s| match s.sockets.get(id) {
        Some(Socket::Udp(_)) => Some(Kind::Datagram),
        Some(Socket::Tcp(_)) | Some(Socket::Listener(_)) | Some(Socket::TcpFresh { .. }) => {
            Some(Kind::Stream)
        }
        _ => None,
    })
    .ok()
    .flatten()
}

pub fn is_listening(id: usize) -> bool {
    with_stack(|s| matches!(s.sockets.get(id), Some(Socket::Listener(_)))).unwrap_or(false)
}

pub fn endpoints(id: usize) -> Option<((Addr, u16), Option<(Addr, u16)>)> {
    with_stack(|s| match s.sockets.get(id) {
        Some(Socket::Tcp(t)) => Some(((t.local_ip, t.local_port), Some((t.remote, t.remote_port)))),
        Some(Socket::Listener(l)) => Some(((l.local_ip, l.local_port), None)),
        Some(Socket::Udp(u)) => Some((s.present(u.local_ip, u.local_port), u.peer)),
        Some(Socket::TcpFresh {
            local_ip,
            local_port,
            ..
        }) => Some((s.present(*local_ip, *local_port), None)),
        _ => None,
    })
    .ok()
    .flatten()
}

/// Shuts down the sending side (TCP FIN).
pub fn shutdown_write(id: usize) {
    let _ = with_stack(|s| {
        if let Some(Socket::Tcp(t)) = s.sockets.get_mut(id) {
            t.fin_queued = true;
        }
        s.tcp_output(id);
    });
}

/// Releases a socket (sends FIN, or RST when unread data remains).
pub fn close(id: usize) {
    let _ = with_stack(|s| {
        let now = (s.now)();
        if matches!(s.sockets.get(id), Some(Socket::Listener(_))) {
            let children: Vec<usize> = s
                .sockets
                .iter()
                .enumerate()
                .filter_map(|(i, slot)| match slot {
                    Socket::Tcp(t) if t.listener == Some(id) => Some(i),
                    _ => None,
                })
                .collect();
            for child in children {
                if let Some(Socket::Tcp(t)) = s.sockets.get_mut(child) {
                    t.state = TcpState::Closed;
                    t.listener = None;
                    t.orphan_since = Some(now);
                }
            }
            s.sockets[id] = Socket::Free;
            return;
        }
        if let Some(Socket::Tcp(t)) = s.sockets.get_mut(id) {
            t.orphan_since = Some(now);
            if t.state == TcpState::TimeWait {
                t.received.clear();
                return; // `timers` frees it
            }
            if matches!(t.state, TcpState::Established | TcpState::CloseWait) {
                t.fin_queued = true;
                s.tcp_output(id);
                // The connection finishes in the background; the slot is
                // kept until the peer acknowledges or the timers give up.
                if let Some(Socket::Tcp(t)) = s.sockets.get_mut(id) {
                    t.received.clear();
                    t.error = 0;
                }
                return;
            }
        }
        if let Some(slot) = s.sockets.get_mut(id) {
            *slot = Socket::Free;
        }
    });
}

// --- Device discovery (shared by every architecture) ------------------------

fn log_line(log: fn(&str), parts: &[&str]) {
    for p in parts {
        log(p);
    }
}

fn seed_from(t: Transport, hal: DmaHal, log: fn(&str)) {
    match virtio::rng_read(t, hal, 64, 50_000_000) {
        Ok(seed) => {
            crate::entropy::add_seed(&seed);
            log("[OK] VirtIO entropy device: kernel CSPRNG seeded (getrandom, /dev/urandom)\n");
        }
        Err(message) => log_line(log, &["[FAIL] VirtIO entropy device: ", message, "\n"]),
    }
}

fn start_net(t: Transport, hal: DmaHal, now_ms: fn() -> u64, log: fn(&str)) {
    match init(t, hal, now_ms) {
        Ok(mac) => {
            let text = alloc::format!(
                "[OK] VirtIO network device: MAC {:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}, DHCP started\n",
                mac[0],
                mac[1],
                mac[2],
                mac[3],
                mac[4],
                mac[5]
            );
            log(&text);
            set_logger(log);
            crate::sched::spawn("net", thread_main, 0);
        }
        Err(message) => {
            log_line(
                log,
                &["[FAIL] VirtIO network initialization: ", message, "\n"],
            );
            start_loopback(now_ms);
        }
    }
}

/// x86: finds legacy VirtIO PCI entropy (0x1005) and network (0x1000)
/// devices, seeds the CSPRNG and starts the network thread.
#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
pub fn start_pci(hal: DmaHal, now_ms: fn() -> u64, log: fn(&str)) {
    match virtio::pci::find_legacy(0x1005) {
        Some(io) => seed_from(Transport::Pci { io }, hal, log),
        None => log("[INFO] No legacy VirtIO entropy device: getrandom stays unavailable\n"),
    }
    match virtio::pci::find_legacy_irq(0x1000) {
        Some((io, line)) => {
            start_net(Transport::Pci { io }, hal, now_ms, log);
            if crate::pic::unmask_line(line) {
                set_irq_rearm(crate::pic::rearm_network);
                mark_irq_enabled();
                log("[OK] Network interrupts enabled (legacy PCI IRQ)\n");
            } else {
                log("[INFO] Network device without a usable IRQ line: polling\n");
            }
        }
        None => {
            log("[INFO] No legacy VirtIO network device found\n");
            start_loopback(now_ms);
        }
    }
}

/// MMIO platforms: `slots` are the mapped virtio-mmio register windows
/// (QEMU `virt`: 32 × 0x200 bytes from 0x0a000000).
pub fn start_mmio(slots: &[usize], hal: DmaHal, now_ms: fn() -> u64, log: fn(&str)) {
    let (mut rng, mut net) = (None, None);
    for &base in slots {
        match Transport::mmio_device_id(base) {
            Some(1) if net.is_none() => net = Some(base),
            Some(4) if rng.is_none() => rng = Some(base),
            _ => {}
        }
    }
    match rng {
        Some(base) => seed_from(Transport::Mmio { base }, hal, log),
        None => log("[INFO] No VirtIO-MMIO entropy device: getrandom stays unavailable\n"),
    }
    match net {
        Some(base) => start_net(Transport::Mmio { base }, hal, now_ms, log),
        None => {
            log("[INFO] No VirtIO-MMIO network device found\n");
            start_loopback(now_ms);
        }
    }
}

/// Inserts or refreshes an ARP entry; a full table drops its stalest one, but
/// never the gateway, so a flood of claimed addresses cannot push it out.
fn learn_arp(table: &mut Vec<(Ip, Mac)>, gateway: Ip, ip: Ip, mac: Mac) {
    table.retain(|(a, _)| *a != ip);
    if table.len() >= ARP_MAX
        && let Some(i) = table.iter().position(|(a, _)| *a != gateway)
    {
        table.remove(i);
    }
    table.push((ip, mac));
}

/// Initial sequence number, unpredictable to an off-path attacker.
fn initial_seq(now: u64, local: u16, remote: u16) -> u32 {
    let mut b = [0; 4];
    if crate::entropy::fill(&mut b) {
        return u32::from_le_bytes(b);
    }
    // shortcut: guessable without an entropy device; needs another seed source.
    (now as u32).wrapping_mul(2_654_435_761) ^ ((local as u32) << 16) ^ remote as u32
}

#[cfg(test)]
mod tests {
    use super::*;

    fn connection() -> Tcp {
        Tcp {
            state: TcpState::Established,
            local_ip: Addr::V4(LOOPBACK),
            local_port: 40000,
            remote: Addr::V4([10, 0, 2, 2]),
            remote_port: 45678,
            snd_una: 0,
            snd_nxt: 0,
            snd_wnd: 65535,
            unacked: VecDeque::new(),
            pending: VecDeque::new(),
            rcv_nxt: 100,
            received: VecDeque::new(),
            out_of_order: Vec::new(),
            fin_received: false,
            fin_queued: false,
            fin_sent: false,
            error: 0,
            rto_ms: 1000,
            retransmit_at: 0,
            retries: 0,
            dup_acks: 0,
            cwnd: 10 * MSS,
            ssthresh: usize::MAX,
            recover: None,
            ack_due: None,
            peer_scale: None,
            sack_permitted: false,
            sacked: Vec::new(),
            syn_acked: true,
            orphan_since: None,
            listener: None,
        }
    }

    fn received(t: &Tcp) -> Vec<u8> {
        t.received.iter().copied().collect()
    }

    /// A data segment from the peer of `connection()`.
    fn deliver_segment(stack: &mut Stack, seq: u32, data: &[u8]) {
        let mut b = vec![0u8; 20];
        b[..2].copy_from_slice(&45678u16.to_be_bytes());
        b[2..4].copy_from_slice(&40000u16.to_be_bytes());
        b[4..8].copy_from_slice(&seq.to_be_bytes());
        b[12] = 0x50;
        b[13] = 0x18;
        b.extend_from_slice(data);
        stack.tcp_input(Addr::V4(LOOPBACK), Addr::V4([10, 0, 2, 2]), &b);
    }

    fn ack_due(stack: &Stack) -> Option<u64> {
        match &stack.sockets[0] {
            Socket::Tcp(t) => t.ack_due,
            _ => panic!("not a connection"),
        }
    }

    #[test]
    fn every_second_segment_is_acknowledged_at_once() {
        let mut stack = Stack::new(None, || 1000);
        stack.sockets = vec![Socket::Tcp(connection())];
        deliver_segment(&mut stack, 100, b"hello");
        assert_eq!(ack_due(&stack), Some(1000 + ACK_DELAY_MS));
        deliver_segment(&mut stack, 105, b"world");
        assert_eq!(ack_due(&stack), None);
        // Out of order: acknowledged at once.
        deliver_segment(&mut stack, 200, b"later");
        assert_eq!(ack_due(&stack), None);
    }

    #[test]
    fn unread_data_of_all_connections_is_capped() {
        let mut stack = Stack::new(None, || 0);
        stack.sockets = vec![Socket::Tcp(connection())];
        for port in 0..(RECV_BUDGET / RECV_WINDOW) as u16 {
            let mut t = connection();
            t.local_port = 1000 + port;
            t.received.resize(RECV_WINDOW, 0);
            stack.sockets.push(Socket::Tcp(t));
        }
        // Over budget: a connection still gets its floor, and no more.
        deliver_segment(&mut stack, 100, &vec![0; RECV_FLOOR]);
        deliver_segment(&mut stack, 100 + RECV_FLOOR as u32, b"more");
        assert_eq!(stack.tcp_buffered(), RECV_BUDGET + RECV_FLOOR);
    }

    #[test]
    fn in_order_data_is_delivered_immediately() {
        let mut t = connection();
        assert!(t.receive_data(100, b"hello"));
        assert_eq!(received(&t), b"hello");
        assert_eq!(t.rcv_nxt, 105);
    }

    #[test]
    fn future_segment_waits_until_the_gap_closes() {
        let mut t = connection();
        assert!(t.receive_data(105, b"world"));
        assert!(t.received.is_empty());
        assert_eq!(t.rcv_nxt, 100);
        assert_eq!(t.out_of_order.len(), 1);

        assert!(t.receive_data(100, b"hello"));
        assert_eq!(received(&t), b"helloworld");
        assert_eq!(t.rcv_nxt, 110);
        assert!(t.out_of_order.is_empty());
    }

    #[test]
    fn window_scale_option() {
        assert_eq!(window_scale(&[2, 4, 5, 0xb4, 1, 3, 3, 7]), Some(7));
        assert_eq!(window_scale(&[3, 3, 200]), Some(14));
        assert_eq!(window_scale(&[3, 3]), None);
    }

    #[test]
    fn time_wait_is_bounded_in_count() {
        let mut stack = Stack::new(None, || 0);
        for _ in 0..MAX_TIME_WAIT + 5 {
            let mut t = connection();
            t.state = TcpState::TimeWait;
            t.orphan_since = Some(0);
            t.retransmit_at = TIME_WAIT_MS;
            stack.sockets.push(Socket::Tcp(t));
        }
        stack.timers();
        assert_eq!(stack.tcp_count(), MAX_TIME_WAIT);
    }

    #[test]
    fn dhcp_lease_times() {
        assert!(
            dhcp_bound(1, 5, 100)
                == Dhcp::Bound {
                    xid: 1,
                    renew: 50_005,
                    expire: 100_005
                }
        );
        let forever = Dhcp::Bound {
            xid: 1,
            renew: u64::MAX,
            expire: u64::MAX,
        };
        assert!(dhcp_bound(1, 5, u32::MAX) == forever);
    }

    #[test]
    fn out_of_order_segments_are_released_together() {
        let mut t = connection();
        t.receive_data(110, b"!!");
        t.receive_data(105, b"world");
        assert!(t.received.is_empty());
        t.receive_data(100, b"hello");
        assert_eq!(received(&t), b"helloworld!!");
        assert_eq!(t.rcv_nxt, 112);
    }

    #[test]
    fn duplicate_and_already_delivered_bytes_are_ignored() {
        let mut t = connection();
        t.receive_data(100, b"hello");
        t.receive_data(100, b"hello");
        t.receive_data(98, b"xxhello");
        assert_eq!(received(&t), b"hello");
        assert_eq!(t.rcv_nxt, 105);
    }

    #[test]
    fn overlapping_future_segment_is_dropped() {
        let mut t = connection();
        t.receive_data(105, b"world");
        t.receive_data(103, b"lowor");
        t.receive_data(100, b"hello");
        assert_eq!(received(&t), b"helloworld");
        assert_eq!(t.rcv_nxt, 110);
    }

    #[test]
    fn segment_outside_the_receive_window_is_not_buffered() {
        let mut t = connection();
        t.receive_data(100 + RECV_WINDOW as u32 + 1, b"late");
        assert!(t.out_of_order.is_empty());
        assert_eq!(t.rcv_nxt, 100);
    }

    #[test]
    fn ipv6_header_has_rfc_fields() {
        let header = ipv6_header(LOOPBACK6, [0x20; 16], 6, 20);
        assert_eq!(header.len(), 40);
        assert_eq!(header[0] >> 4, 6);
        assert_eq!(u16::from_be_bytes([header[4], header[5]]), 20);
        assert_eq!(header[6], 6);
        assert_eq!(header[7], 64);
        assert_eq!(&header[8..24], &LOOPBACK6);
        assert_eq!(&header[24..40], &[0x20; 16]);
    }

    #[test]
    fn ipv6_pseudo_header_matches_explicit_bytes() {
        let mut expected = Vec::new();
        expected.extend_from_slice(&LOOPBACK6);
        expected.extend_from_slice(&LOOPBACK6);
        expected.extend_from_slice(&8u32.to_be_bytes());
        expected.extend_from_slice(&[0, 0, 0, 17]);
        assert_eq!(
            pseudo_sum6(LOOPBACK6, LOOPBACK6, 17, 8),
            sum16(0, &expected)
        );
        assert!(!Addr::V6(LOOPBACK6).is_unspecified());
        assert!(Addr::V6(ANY6).is_unspecified());
        assert!(Addr::V6(LOOPBACK6).is_loopback());
        assert_eq!(Addr::V6(LOOPBACK6).family(), 10);
    }

    #[test]
    fn syn_options_advertise_mss_and_sack() {
        assert_eq!(tcp_options(0x02, &[]), vec![2, 4, 0x05, 0xb4, 4, 2, 1, 1]);
    }

    #[test]
    fn sack_options_are_aligned_and_parse_back() {
        let one = tcp_options(0x10, &[(100, 110)]);
        assert_eq!(one.len(), 12);
        let two = tcp_options(0x10, &[(100, 110), (200, 240)]);
        assert_eq!(two.len(), 20);
        let mut blocks = Vec::new();
        Stack::parse_tcp_options(&two, &mut blocks);
        assert_eq!(blocks, vec![(100, 110), (200, 240)]);
    }

    #[test]
    fn sack_blocks_merge_contiguous_ranges() {
        let mut t = connection();
        t.out_of_order.push((105, b"world".to_vec()));
        t.out_of_order.push((110, b"!!".to_vec()));
        t.out_of_order.push((120, b"z".to_vec()));
        assert_eq!(t.sack_blocks(), vec![(120, 121), (105, 112)]);
    }

    #[test]
    fn parse_sack_permitted_and_blocks() {
        let mut blocks = Vec::new();
        assert!(Stack::parse_tcp_options(
            &[2, 4, 0x05, 0xb4, 4, 2, 1, 1],
            &mut blocks
        ));
        assert!(blocks.is_empty());
        let mut options = vec![5, 10];
        options.extend_from_slice(&100u32.to_be_bytes());
        options.extend_from_slice(&110u32.to_be_bytes());
        options.extend_from_slice(&[1, 1]);
        assert!(!Stack::parse_tcp_options(&options, &mut blocks));
        assert_eq!(blocks, vec![(100, 110)]);
    }

    #[test]
    fn retransmit_skips_bytes_already_sacked() {
        let mut t = connection();
        t.snd_una = 100;
        t.snd_nxt = 108;
        t.unacked.extend(b"abcdefgh");
        t.sacked = vec![(103, 105)];
        assert_eq!(t.retransmit_segment(), Some((100, b"abc".to_vec())));

        t.sacked = vec![(100, 103)];
        assert_eq!(t.retransmit_segment(), Some((103, b"defgh".to_vec())));
    }

    #[test]
    fn three_duplicate_acks_request_a_fast_retransmit() {
        let mut t = connection();
        t.snd_una = 10;
        t.snd_nxt = 13;
        t.unacked.extend(b"abc");
        assert!(!t.note_duplicate_ack());
        assert!(!t.note_duplicate_ack());
        assert!(t.note_duplicate_ack());
        assert_eq!(t.dup_acks, 0);
        assert!(!t.note_duplicate_ack());
    }

    #[test]
    fn arp_table_is_bounded_and_keeps_the_gateway() {
        let gateway = [10, 0, 2, 2];
        let mut table = Vec::new();
        learn_arp(&mut table, gateway, gateway, [1; 6]);
        for i in 0..=255 {
            learn_arp(&mut table, gateway, [10, 0, 3, i], [2; 6]);
        }
        assert_eq!(table.len(), ARP_MAX);
        assert!(table.contains(&(gateway, [1; 6])));
    }

    #[test]
    fn rst_needs_the_exact_sequence_number() {
        let mut t = connection();
        assert_eq!(t.rst_check(0x04, 100, 0), Rst::Accept);
        assert_eq!(t.rst_check(0x04, 101, 0), Rst::Challenge);
        assert_eq!(t.rst_check(0x04, 99, 0), Rst::Ignore);
        t.state = TcpState::SynSent;
        t.snd_nxt = 7;
        assert_eq!(t.rst_check(0x04, 100, 7), Rst::Ignore);
        assert_eq!(t.rst_check(0x14, 0, 7), Rst::Accept);
    }

    #[test]
    fn ipv6_fragments_reassemble_and_overlaps_are_dropped() {
        let frag = |offset: u16, more: u16, data: &[u8]| {
            let mut f = vec![17, 0];
            f.extend_from_slice(&(offset | more).to_be_bytes());
            f.extend_from_slice(&[0, 0, 0, 9]);
            f.extend_from_slice(data);
            f
        };
        let mut list = Vec::new();
        let mut put = |f: Vec<u8>| reassemble(&mut list, 0, ANY6, LOOPBACK6, &f);
        assert_eq!(put(frag(8, 0, b"tail")), None);
        assert_eq!(
            put(frag(0, 1, b"01234567")),
            Some((17, b"01234567tail".to_vec()))
        );
        assert_eq!(put(frag(0, 1, b"01234567")), None);
        assert_eq!(put(frag(0, 1, b"01234567")), None); // overlap: dropped
        assert!(list.is_empty());
    }

    #[test]
    fn loopback_works_without_a_network_card() {
        *NET.lock() = Some(Stack::new(None, || 0));
        for (family, ip) in [(2, Addr::V4(LOOPBACK)), (10, Addr::V6(LOOPBACK6))] {
            let server = socket(Kind::Stream, family).unwrap();
            bind(server, ip, 3000).unwrap();
            listen(server, 4).unwrap();
            let client = socket(Kind::Stream, family).unwrap();
            let _ = connect(client, ip, 3000, true);
            let peer = accept(server, true).unwrap();
            assert_eq!(send(client, b"ping", None, true), Ok(4));
            poll();
            let mut buf = [0; 8];
            assert!(recv(peer, &mut buf, true).is_ok());
            assert_eq!(&buf[..4], b"ping");
        }
        let udp = socket(Kind::Datagram, 2).unwrap();
        let remote = Addr::V4([10, 0, 2, 2]);
        assert_eq!(connect(udp, remote, 53, true), Err(ENETDOWN));
        *NET.lock() = None;
    }

    #[test]
    fn wire_frames_with_loopback_addresses_are_martians() {
        let mut f = vec![0; 34];
        f[12] = 8;
        assert!(!martian(&f));
        f[26] = 127;
        assert!(martian(&f));
    }

    #[test]
    fn ipv4_fragments_reassemble() {
        let frag = |field: u16, data: &[u8]| {
            let mut p = vec![0x45, 0, 0, 20 + data.len() as u8, 0, 7];
            p.extend_from_slice(&field.to_be_bytes());
            p.extend_from_slice(&[64, 17, 0, 0, 10, 0, 0, 1, 10, 0, 0, 2]);
            p.extend_from_slice(data);
            p
        };
        let mut list = Vec::new();
        assert_eq!(reassemble4(&mut list, 0, &frag(1, b"tail")), None);
        assert_eq!(
            reassemble4(&mut list, 0, &frag(0x2000, b"01234567")),
            Some(b"01234567tail".to_vec())
        );
        assert!(list.is_empty());
    }

    #[test]
    fn closed_socket_does_not_accept_data() {
        let mut t = connection();
        t.state = TcpState::Closed;
        assert!(!t.receive_data(100, b"hello"));
        assert!(t.received.is_empty());
    }

    #[test]
    fn ipv6_link_local_comes_from_the_mac() {
        assert_eq!(
            eui64([0x52, 0x54, 0x00, 0x12, 0x34, 0x56]),
            [
                0xfe, 0x80, 0, 0, 0, 0, 0, 0, 0x50, 0x54, 0x00, 0xff, 0xfe, 0x12, 0x34, 0x56
            ]
        );
    }

    #[test]
    fn ipv6_solicited_node_and_multicast_ethernet() {
        let addr: Ipv6 = [
            0xfe, 0x80, 0, 0, 0, 0, 0, 0, 0x50, 0x54, 0x00, 0xff, 0xfe, 0x12, 0x34, 0x56,
        ];
        let solicited = solicited_node(addr);
        assert_eq!(
            &solicited[..13],
            &[0xff, 0x02, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x01, 0xff]
        );
        assert_eq!(&solicited[13..], &[0x12, 0x34, 0x56]);
        assert_eq!(
            multicast_mac(solicited),
            [0x33, 0x33, 0xff, 0x12, 0x34, 0x56]
        );
    }

    #[test]
    fn ipv6_prefix_matching_honours_partial_bytes() {
        let prefix: Ipv6 = [
            0x20, 0x01, 0x0d, 0xb8, 0x12, 0x34, 0x56, 0x78, 0, 0, 0, 0, 0, 0, 0, 0,
        ];
        let mut inside = prefix;
        inside[15] = 1;
        assert!(prefix_matches(inside, prefix, 64));
        let mut outside = prefix;
        outside[7] ^= 0x80;
        assert!(!prefix_matches(outside, prefix, 64));
        assert!(prefix_matches(outside, prefix, 56));
        assert!(prefix_matches(prefix, prefix, 0));
    }

    #[test]
    fn ipv6_router_advertisement_prefix_option_is_parsed() {
        let prefix: Ipv6 = [0x20, 0x01, 0x0d, 0xb8, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        let mut ra = vec![134, 0, 0, 0];
        ra.extend_from_slice(&[64, 0, 0x07, 0x08, 0, 0, 0, 0, 0, 0, 0, 0]); // body
        ra.extend_from_slice(&[3, 4, 64, 0xc0]); // prefix information, /64, L+A
        ra.extend_from_slice(&[0, 0, 0x0e, 0x10]); // valid, 3600 s
        ra.extend_from_slice(&[0, 0, 0x0e, 0x10]); // preferred, 3600 s
        ra.extend_from_slice(&[0; 4]); // reserved
        ra.extend_from_slice(&prefix);
        assert_eq!(ra_prefix(&ra), Some((prefix, 64)));

        // A deprecated prefix (zero valid lifetime) must be ignored.
        let mut expired = ra.clone();
        expired[20..24].copy_from_slice(&0u32.to_be_bytes());
        assert_eq!(ra_prefix(&expired), None);
    }

    #[test]
    fn ipv6_icmp_checksum_round_trips() {
        let src: Ipv6 = [0xfe, 0x80, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1];
        let dst: Ipv6 = [0xfe, 0x80, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 2];
        let mut body = vec![128, 0, 0, 0, 0, 1, 0, 0x2a, b'h', b'i'];
        icmp6_checksum(src, dst, &mut body);
        assert!(icmp6_valid(src, dst, &body));
        body[9] ^= 1;
        assert!(!icmp6_valid(src, dst, &body));
    }

    #[test]
    fn ipv6_neighbour_cache_learns_and_forgets() {
        let mut v6 = V6::new([0x52, 0x54, 0x00, 0x12, 0x34, 0x56]);
        let peer = solicited_node(v6.link_local);
        assert_eq!(v6.neighbor(peer), None);
        v6.learn(peer, [2, 0, 0, 0, 0, 1], 0);
        v6.learn(peer, [2, 0, 0, 0, 0, 2], 0);
        assert_eq!(v6.neighbor(peer), Some([2, 0, 0, 0, 0, 2]));
        assert_eq!(v6.neighbors.len(), 1);
        v6.expire(NEIGHBOR_MS);
        assert_eq!(v6.neighbor(peer), None);
    }

    #[test]
    fn a_wildcard_ipv6_socket_also_receives_ipv4() {
        let (any4, any6) = (Addr::unspecified(2), Addr::unspecified(10));
        let host = Addr::V4([10, 0, 2, 15]);
        assert!(any6.receives(false, host) && any6.receives(false, Addr::V6(LOOPBACK6)));
        assert!(!any6.receives(true, host) && any6.receives(true, Addr::V6(LOOPBACK6)));
        assert!(any4.receives(false, host) && !any4.receives(false, Addr::V6(LOOPBACK6)));
        assert!(!Addr::V6(LOOPBACK6).receives(false, host));
    }
}
