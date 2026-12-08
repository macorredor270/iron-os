//! H10 — IPv4 networking for user processes, written for IRON OS.
//!
//! One legacy virtio-net interface (polling), Ethernet, ARP, IPv4 (no
//! fragmentation), ICMP echo replies, UDP, a TCP client (active open,
//! retransmission, in-order receive, FIN/RST) and DHCP with a static
//! QEMU user-network fallback. The DNS server from DHCP is written to
//! `/etc/resolv.conf`; name resolution is done in user space, as on Linux.
//!
//! Not implemented yet: listening sockets (bind/listen/accept for TCP),
//! IPv6, IP fragments, TCP window scaling/SACK/out-of-order queueing,
//! interrupts (a kernel thread and the syscalls poll the device).

extern crate alloc;

use crate::errno::*;
use crate::sync::SpinLock;
use crate::virtio::{self, DmaHal, Queue, Transport};
use alloc::collections::VecDeque;
use alloc::vec;
use alloc::vec::Vec;

const NET_HDR: usize = 10; // legacy virtio_net_hdr without MRG_RXBUF
const BUF: usize = 2048;
const RX_BUFFERS: usize = 64;
const MTU: usize = 1500;
const MSS: usize = 1460;
const RECV_WINDOW: usize = 65535;
/// Maximum number of segments kept beyond `rcv_nxt`.
const OOO_LIMIT: usize = 64;
const FEATURE_MAC: u32 = 1 << 5;

pub type Ip = [u8; 4];
type Mac = [u8; 6];
const BROADCAST: Mac = [0xff; 6];
const LOOPBACK: Ip = [127, 0, 0, 1];

fn is_loopback(ip: Ip) -> bool {
    ip[0] == 127
}

struct Device {
    t: Transport,
    mac: Mac,
    rx: Queue,
    tx: Queue,
    rx_bufs: Vec<(u64, *mut u8)>,
    tx_bufs: Vec<(u64, *mut u8)>,
}

// SAFETY: only reached through the NET lock.
unsafe impl Send for Device {}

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

impl Device {
    fn new(t: Transport, hal: DmaHal) -> Result<Device, &'static str> {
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
        Ok(Device {
            t,
            mac,
            rx,
            tx,
            rx_bufs,
            tx_bufs,
        })
    }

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

struct Tcp {
    state: TcpState,
    /// Address the connection is bound to (the interface address or the
    /// loopback address).
    local_ip: Ip,
    local_port: u16,
    remote: Ip,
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
                (seq.wrapping_sub(*left) as i32) >= 0
                    && (right.wrapping_sub(seq) as i32) > 0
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
    local_ip: Ip,
    local_port: u16,
    peer: Option<(Ip, u16)>,
    queue: VecDeque<(Ip, u16, Vec<u8>)>,
}

/// A TCP socket in listen state: completed handshakes wait here for `accept`.
struct TcpListener {
    local_ip: Ip,
    local_port: u16,
    backlog: usize,
    pending: VecDeque<usize>,
}

enum Socket {
    Tcp(Tcp),
    Listener(TcpListener),
    Udp(Udp),
    /// A TCP socket before `connect` or `listen`, with an optional local bind.
    TcpFresh {
        local_ip: Ip,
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

#[derive(Clone, Copy, PartialEq, Eq)]
enum Dhcp {
    Idle,
    Discovering {
        xid: u32,
        next: u64,
        tries: u32,
    },
    Requesting {
        xid: u32,
        offered: Ip,
        server: Ip,
        next: u64,
        tries: u32,
    },
    Bound,
}

struct Stack {
    dev: Device,
    ip: Ip,
    mask: Ip,
    gateway: Ip,
    dns: Ip,
    arp: Vec<(Ip, Mac)>,
    /// IP packets waiting for an ARP answer: (next hop, packet).
    arp_wait: Vec<(Ip, Vec<u8>, u64)>,
    sockets: Vec<Socket>,
    next_port: u16,
    ip_id: u16,
    dhcp: Dhcp,
    now: fn() -> u64,
    configured: bool,
}

static NET: SpinLock<Option<Stack>> = SpinLock::new(None);
static RESOLV_WRITTEN: SpinLock<bool> = SpinLock::new(false);

impl Stack {
    fn ether(&mut self, dst: Mac, kind: u16, payload: &[u8]) {
        let mut f = Vec::with_capacity(14 + payload.len());
        f.extend_from_slice(&dst);
        f.extend_from_slice(&self.dev.mac);
        f.extend_from_slice(&kind.to_be_bytes());
        f.extend_from_slice(payload);
        while f.len() < 60 {
            f.push(0);
        }
        self.dev.send(&f);
    }

    fn arp_send(&mut self, op: u16, target_mac: Mac, target_ip: Ip) {
        let mut p = vec![0, 1, 8, 0, 6, 4];
        p.extend_from_slice(&op.to_be_bytes());
        p.extend_from_slice(&self.dev.mac);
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
        self.ip_send_from(self.ip, dst, proto, payload);
    }

    fn ip_send_from(&mut self, src: Ip, dst: Ip, proto: u8, payload: &[u8]) {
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
            // Loopback is delivered through the same input path as device
            // frames, so ARP, ports, listeners and socket queues behave alike.
            let mut frame = Vec::with_capacity(14 + h.len());
            frame.extend_from_slice(&self.dev.mac);
            frame.extend_from_slice(&self.dev.mac);
            frame.extend_from_slice(&0x0800u16.to_be_bytes());
            frame.extend_from_slice(&h);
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

    fn udp_send(&mut self, src: Ip, src_port: u16, dst: Ip, dst_port: u16, data: &[u8]) {
        let len = 8 + data.len();
        let mut u = Vec::with_capacity(len);
        u.extend_from_slice(&src_port.to_be_bytes());
        u.extend_from_slice(&dst_port.to_be_bytes());
        u.extend_from_slice(&(len as u16).to_be_bytes());
        u.extend_from_slice(&[0, 0]);
        u.extend_from_slice(data);
        let mut c = fold(sum16(pseudo_sum(src, dst, 17, len), &u));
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
        let mut options = Vec::new();
        if flags & 0x02 != 0 {
            // MSS and SACK permitted; two NOPs keep the option area aligned.
            options.extend_from_slice(&[2, 4]);
            options.extend_from_slice(&(MSS as u16).to_be_bytes());
            options.extend_from_slice(&[4, 2, 1, 1]);
        } else if flags == 0x10 && t.sack_permitted {
            let blocks = t.sack_blocks();
            if !blocks.is_empty() {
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
        }
        let buffered = t.received.len()
            + t.out_of_order
                .iter()
                .map(|(_, data)| data.len())
                .sum::<usize>();
        let window = RECV_WINDOW.saturating_sub(buffered).min(65535) as u16;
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
        let c = fold(sum16(pseudo_sum(lip, remote, 6, s.len()), &s));
        s[16..18].copy_from_slice(&c.to_be_bytes());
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

    /// Whether another socket already owns this local address/port for the
    /// same protocol. A wildcard address conflicts with every address.
    fn local_conflict(&self, id: usize, ip: Ip, port: u16, tcp: bool) -> bool {
        self.sockets.iter().enumerate().any(|(i, slot)| {
            if i == id {
                return false;
            }
            let (local_ip, local_port, slot_tcp) = match slot {
                Socket::Tcp(t) => (t.local_ip, t.local_port, true),
                Socket::Listener(l) => (l.local_ip, l.local_port, true),
                Socket::TcpFresh {
                    local_ip,
                    local_port,
                } => (*local_ip, *local_port, true),
                Socket::Udp(u) => (u.local_ip, u.local_port, false),
                Socket::Free => return false,
            };
            slot_tcp == tcp
                && local_port == port
                && (local_ip == [0; 4] || ip == [0; 4] || local_ip == ip)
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
                    self.arp.retain(|(ip, _)| *ip != sip);
                    self.arp.push((sip, smac));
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
                if be16(p, 6) & 0x3fff != 0 {
                    return; // fragment: not supported
                }
                let dst: Ip = p[16..20].try_into().unwrap();
                if dst != self.ip && dst != [255; 4] && !is_loopback(dst) && self.configured {
                    return;
                }
                let src: Ip = p[12..16].try_into().unwrap();
                let body = &p[ihl..total];
                match p[9] {
                    1 => self.icmp_input(src, body),
                    6 => self.tcp_input(dst, src, body),
                    17 => self.udp_input(dst, src, body),
                    _ => {}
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

    fn udp_input(&mut self, dst: Ip, src: Ip, b: &[u8]) {
        if b.len() < 8 {
            return;
        }
        let (sport, dport, len) = (be16(b, 0), be16(b, 2), be16(b, 4) as usize);
        if len < 8 || len > b.len() {
            return;
        }
        let data = &b[8..len];
        if dport == 68 && sport == 67 {
            return self.dhcp_input(data);
        }
        for s in self.sockets.iter_mut() {
            if let Socket::Udp(u) = s
                && u.local_port == dport
                && (u.local_ip == [0; 4] || u.local_ip == dst)
                && u.peer.is_none_or(|(ip, port)| ip == src && port == sport)
            {
                if u.queue.len() < 64 {
                    u.queue.push_back((src, sport, data.to_vec()));
                }
                return;
            }
        }
    }

    fn tcp_reset(&mut self, local: Ip, remote: Ip, local_port: u16, remote_port: u16, ack: u32) {
        let mut s = vec![0u8; 20];
        s[0..2].copy_from_slice(&local_port.to_be_bytes());
        s[2..4].copy_from_slice(&remote_port.to_be_bytes());
        s[8..12].copy_from_slice(&ack.to_be_bytes());
        s[12] = 5 << 4;
        s[13] = 0x14; // RST | ACK
        let c = fold(sum16(pseudo_sum(local, remote, 6, 20), &s));
        s[16..18].copy_from_slice(&c.to_be_bytes());
        self.ip_send_from(local, remote, 6, &s);
    }

    fn tcp_input(&mut self, dst: Ip, src: Ip, b: &[u8]) {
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
        let now = (self.now)();
        let existing = self.sockets.iter().position(|s| {
            matches!(s, Socket::Tcp(t)
                if t.local_port == dport
                    && t.remote_port == sport
                    && t.remote == src
                    && t.state != TcpState::Closed
                    && (t.local_ip == dst || t.local_ip == [0; 4]))
        });
        if existing.is_none() {
            let listener = self.sockets.iter().position(|s| {
                matches!(s, Socket::Listener(l)
                    if l.local_port == dport && (l.local_ip == dst || l.local_ip == [0; 4]))
            });
            if let Some(li) = listener {
                if flags & 0x12 != 0x02 {
                    return;
                }
                let (backlog, bound_ip) = match &self.sockets[li] {
                    Socket::Listener(l) => (l.backlog, l.local_ip),
                    _ => return,
                };
                let in_use = self
                    .sockets
                    .iter()
                    .filter(|s| matches!(s, Socket::Tcp(t) if t.listener == Some(li)))
                    .count();
                if in_use >= backlog {
                    self.tcp_reset(dst, src, dport, sport, seq.wrapping_add(1));
                    return;
                }
                let iss = (now as u32).wrapping_mul(2_654_435_761)
                    ^ ((dport as u32) << 16)
                    ^ sport as u32;
                let child = match self.sockets.iter().position(|s| matches!(s, Socket::Free)) {
                    Some(i) => i,
                    None => {
                        self.sockets.push(Socket::Free);
                        self.sockets.len() - 1
                    }
                };
                self.sockets[child] = Socket::Tcp(Tcp {
                    state: TcpState::SynReceived,
                    local_ip: if bound_ip == [0; 4] { dst } else { bound_ip },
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
                // RST
                t.error = if t.state == TcpState::SynSent {
                    ECONNREFUSED
                } else {
                    ECONNRESET
                };
                t.state = TcpState::Closed;
                return;
            }
            if t.state == TcpState::SynReceived {
                if flags & 0x10 != 0 && ack == t.snd_nxt {
                    t.snd_una = ack;
                    t.snd_wnd = wnd;
                    t.state = TcpState::Established;
                    t.retries = 0;
                    t.retransmit_at = now + t.rto_ms;
                    newly_established = true;
                } else {
                    return;
                }
            } else if t.state == TcpState::SynSent {
                if flags & 0x12 == 0x12 && ack == t.snd_nxt {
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
                        t.retransmit_at = now + t.rto_ms;
                    } else if acked == 0
                        && in_flight > 0
                        && data.is_empty()
                        && flags == 0x10
                        && t.note_duplicate_ack()
                    {
                        fast_retransmit = true;
                    } else {
                        t.dup_acks = 0;
                    }
                    t.snd_wnd = wnd;
                }
                // In-order data is delivered; future segments wait in the
                // out-of-order buffer until the missing gap arrives.
                if !data.is_empty() {
                    t.receive_data(seq, data);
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
                    reply_ack = true;
                }
            }
        }
        if fast_retransmit {
            let now = (self.now)();
            let resend = match &self.sockets[idx] {
                Socket::Tcp(t) => {
                    let n = t.unacked.len().min(MSS);
                    if n == 0 {
                        None
                    } else {
                        Some((
                            t.snd_una,
                            t.unacked.iter().take(n).copied().collect::<Vec<u8>>(),
                        ))
                    }
                }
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
            let window = (t.snd_wnd as usize).max(1);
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
        self.dhcp_timer(now);
        for slot in self.sockets.iter_mut() {
            if let Socket::Tcp(t) = slot
                && let Some(since) = t.orphan_since
            {
                let done = matches!(t.state, TcpState::Closed | TcpState::TimeWait);
                if done || now.saturating_sub(since) > 30_000 {
                    *slot = Socket::Free;
                }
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
                t.error = ETIMEDOUT;
                t.state = TcpState::Closed;
                continue;
            }
            t.rto_ms = (t.rto_ms * 2).min(16_000);
            t.retransmit_at = now + t.rto_ms;
            let una = t.snd_una;
            if matches!(t.state, TcpState::SynSent | TcpState::SynReceived) {
                let flags = if t.state == TcpState::SynSent {
                    0x02
                } else {
                    0x12
                };
                self.tcp_segment(idx, flags, una.wrapping_sub(1), &[]);
            } else if !t.unacked.is_empty() {
                let n = t.unacked.len().min(MSS);
                let chunk: Vec<u8> = t.unacked.iter().take(n).copied().collect();
                self.tcp_segment(idx, 0x18, una, &chunk);
            } else {
                self.tcp_segment(idx, 0x11, una, &[]);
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
        p[28..34].copy_from_slice(&self.dev.mac);
        p[236..240].copy_from_slice(&[99, 130, 83, 99]);
        p.extend_from_slice(&[53, 1, kind]);
        if let Some((ip, server)) = requested {
            p.extend_from_slice(&[50, 4]);
            p.extend_from_slice(&ip);
            p.extend_from_slice(&[54, 4]);
            p.extend_from_slice(&server);
        }
        p.extend_from_slice(&[55, 3, 1, 3, 6, 255]);
        self.udp_send(self.ip, 68, [255; 4], 67, &p);
    }

    fn dhcp_input(&mut self, d: &[u8]) {
        if d.len() < 240 || d[0] != 2 || d[236..240] != [99, 130, 83, 99] {
            return;
        }
        let xid = be32(d, 4);
        let yiaddr: Ip = d[16..20].try_into().unwrap();
        let (mut kind, mut mask, mut router, mut dns, mut server) = (0u8, None, None, None, None);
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
                self.dhcp = Dhcp::Bound;
            }
            _ => {}
        }
    }

    fn dhcp_timer(&mut self, now: u64) {
        match self.dhcp {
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
    let dev = Device::new(transport, hal)?;
    let mac = dev.mac;
    let xid = u32::from_be_bytes([mac[2], mac[3], mac[4], mac[5]]) ^ (now_ms() as u32);
    let mut stack = Stack {
        dev,
        ip: [0; 4],
        mask: [0; 4],
        gateway: [0; 4],
        dns: [0; 4],
        arp: Vec::new(),
        arp_wait: Vec::new(),
        sockets: Vec::new(),
        next_port: 49152 + (now_ms() % 10000) as u16,
        ip_id: 1,
        dhcp: Dhcp::Discovering {
            xid,
            next: 0,
            tries: 0,
        },
        now: now_ms,
        configured: false,
    };
    stack.dhcp_timer(now_ms());
    *NET.lock() = Some(stack);
    Ok(mac)
}

pub fn is_present() -> bool {
    NET.lock().is_some()
}

/// Processes received frames and timers. Called by the network thread and
/// while syscalls wait.
pub fn poll() {
    let mut frames = Vec::new();
    let mut configured_now = None;
    {
        let mut guard = NET.lock();
        let Some(stack) = guard.as_mut() else { return };
        let was = stack.configured;
        stack.dev.receive(&mut frames);
        for f in &frames {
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
    if !frames.is_empty() {
        // Sockets may have become readable: wake poll/ppoll/epoll waiters.
        crate::files::wake_poll();
    }
    if let Some((ip, gw, dns)) = configured_now {
        write_resolv_conf(dns);
        log_config(ip, gw, dns);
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

/// Body of the kernel network thread.
pub fn thread_main(_: usize) {
    loop {
        poll();
        crate::sched::sleep_ms(2);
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

pub fn socket(kind: Kind) -> Result<usize, i64> {
    with_stack(|s| {
        let sock = match kind {
            Kind::Stream => Socket::TcpFresh {
                local_ip: [0; 4],
                local_port: 0,
            },
            Kind::Datagram => {
                let port = s.alloc_port();
                Socket::Udp(Udp {
                    local_ip: [0; 4],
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
pub fn bind(id: usize, ip: Ip, port: u16) -> Result<(), i64> {
    with_stack(|s| {
        if ip != [0; 4] && !is_loopback(ip) && (!s.configured || ip != s.ip) {
            return Err(EADDRNOTAVAIL);
        }
        let tcp = match s.sockets.get(id) {
            Some(Socket::TcpFresh { .. }) => true,
            Some(Socket::Udp(_)) => false,
            Some(Socket::Listener(_)) | Some(Socket::Tcp(_)) => return Err(EINVAL),
            _ => return Err(EBADF),
        };
        let port = if port == 0 { s.alloc_port() } else { port };
        if s.local_conflict(id, ip, port, tcp) {
            return Err(EADDRINUSE);
        }
        match s.sockets.get_mut(id) {
            Some(Socket::TcpFresh {
                local_ip,
                local_port,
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
        let (ip, port) = match s.sockets.get(id) {
            Some(Socket::TcpFresh {
                local_ip,
                local_port,
            }) => (*local_ip, *local_port),
            _ => return Err(EINVAL),
        };
        let port = if port == 0 { s.alloc_port() } else { port };
        if s.local_conflict(id, ip, port, true) {
            return Err(EADDRINUSE);
        }
        s.sockets[id] = Socket::Listener(TcpListener {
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

/// Waits for DHCP (at most a few seconds) before the first connection.
fn wait_configured() -> Result<(), i64> {
    if wait(8000, |s| s.configured)? {
        Ok(())
    } else {
        Err(ENETUNREACH)
    }
}

pub fn connect(id: usize, ip: Ip, port: u16, nonblocking: bool) -> Result<(), i64> {
    let udp = with_stack(|s| match &mut s.sockets.get_mut(id) {
        Some(Socket::Udp(u)) => {
            u.peer = Some((ip, port));
            Ok(true)
        }
        Some(Socket::TcpFresh { .. }) => Ok(false),
        Some(Socket::Tcp(_)) | Some(Socket::Listener(_)) => Err(EISCONN),
        _ => Err(EBADF),
    })??;
    if !is_loopback(ip) {
        wait_configured()?;
    }
    if udp {
        return Ok(());
    }
    with_stack(|s| {
        let (bound_ip, bound_port) = match s.sockets.get(id) {
            Some(Socket::TcpFresh {
                local_ip,
                local_port,
            }) => (*local_ip, *local_port),
            _ => return Err(EBADF),
        };
        let local_port = if bound_port != 0 {
            bound_port
        } else {
            s.alloc_port()
        };
        let local_ip = if is_loopback(ip) {
            LOOPBACK
        } else if bound_ip != [0; 4] {
            bound_ip
        } else {
            s.ip
        };
        let now = (s.now)();
        let iss =
            (now as u32).wrapping_mul(2_654_435_761) ^ ((local_port as u32) << 16) ^ port as u32;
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
    to: Option<(Ip, u16)>,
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
        if !is_loopback(ip) {
            wait_configured()?;
        }
        return with_stack(|s| {
            let Some(Socket::Udp(u)) = s.sockets.get(id) else {
                return Err(EBADF);
            };
            let (port, peer, local_ip) = (u.local_port, u.peer, u.local_ip);
            let (ip, dport) = to.or(peer).ok_or(EDESTADDRREQ)?;
            if data.len() > MTU - 28 {
                return Err(EMSGSIZE);
            }
            let src = if is_loopback(ip) {
                LOOPBACK
            } else if local_ip != [0; 4] {
                local_ip
            } else {
                s.ip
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
) -> Result<(usize, Option<(Ip, u16)>), i64> {
    loop {
        let r = with_stack(|s| -> Result<Option<(usize, Option<(Ip, u16)>)>, i64> {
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

pub fn endpoints(id: usize) -> Option<((Ip, u16), Option<(Ip, u16)>)> {
    with_stack(|s| match s.sockets.get(id) {
        Some(Socket::Tcp(t)) => Some(((t.local_ip, t.local_port), Some((t.remote, t.remote_port)))),
        Some(Socket::Listener(l)) => Some(((l.local_ip, l.local_port), None)),
        Some(Socket::Udp(u)) => Some((
            (
                if u.local_ip == [0; 4] {
                    s.ip
                } else {
                    u.local_ip
                },
                u.local_port,
            ),
            u.peer,
        )),
        Some(Socket::TcpFresh {
            local_ip,
            local_port,
        }) => Some((
            (
                if *local_ip == [0; 4] { s.ip } else { *local_ip },
                *local_port,
            ),
            None,
        )),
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
        Err(message) => log_line(
            log,
            &["[FAIL] VirtIO network initialization: ", message, "\n"],
        ),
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
    match virtio::pci::find_legacy(0x1000) {
        Some(io) => start_net(Transport::Pci { io }, hal, now_ms, log),
        None => log("[INFO] No legacy VirtIO network device found\n"),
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
        None => log("[INFO] No VirtIO-MMIO network device found\n"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn connection() -> Tcp {
        Tcp {
            state: TcpState::Established,
            local_ip: LOOPBACK,
            local_port: 40000,
            remote: [10, 0, 2, 2],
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
            syn_acked: true,
            orphan_since: None,
            listener: None,
        }
    }

    fn received(t: &Tcp) -> Vec<u8> {
        t.received.iter().copied().collect()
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
    fn closed_socket_does_not_accept_data() {
        let mut t = connection();
        t.state = TcpState::Closed;
        assert!(!t.receive_data(100, b"hello"));
        assert!(t.received.is_empty());
    }
}
