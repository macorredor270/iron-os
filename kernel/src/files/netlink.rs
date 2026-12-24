//! `NETLINK_ROUTE` sockets: the interface and address lists behind
//! `getifaddrs`. Requests are answered at once into the queue of the socket.

use super::sockets::{AF_INET, AF_INET6, AF_NETLINK, SOCK_CLOEXEC, SOCK_DGRAM, SOCK_NONBLOCK};
use super::*;
use crate::net::{Addr, LOOPBACK6};
use alloc::collections::VecDeque;

const NLMSG_ERROR: u16 = 2;
const NLMSG_DONE: u16 = 3;
const NLM_F_MULTI: u16 = 2;
const RTM_NEWLINK: u16 = 16;
const RTM_GETLINK: u16 = 18;
const RTM_NEWADDR: u16 = 20;
const RTM_GETADDR: u16 = 22;
const HEADER: usize = 16;
/// Answers waiting to be read before new requests are refused.
const MAX_QUEUE: usize = 16;

/// `sockaddr_nl` of the kernel, the sender of every answer.
pub(super) const KERNEL: [u8; 12] = [AF_NETLINK as u8, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];

pub(super) struct Netlink {
    port: u32,
    queue: VecDeque<Vec<u8>>,
}

struct Interface {
    index: u32,
    name: &'static str,
    kind: u16,
    flags: u32,
    mtu: u32,
    mac: [u8; 6],
    broadcast: [u8; 6],
    addresses: Vec<(Addr, u8)>,
}

fn interfaces() -> Vec<Interface> {
    let mut list = vec![Interface {
        index: 1,
        name: "lo",
        kind: 772,       // ARPHRD_LOOPBACK
        flags: 0x1_0049, // UP, LOOPBACK, RUNNING, LOWER_UP
        mtu: 65536,
        mac: [0; 6],
        broadcast: [0; 6],
        addresses: vec![(Addr::V4([127, 0, 0, 1]), 8), (Addr::V6(LOOPBACK6), 128)],
    }];
    if let Some((mac, addresses)) = crate::net::card() {
        list.push(Interface {
            index: 2,
            name: "eth0",
            kind: 1,         // ARPHRD_ETHER
            flags: 0x1_1043, // UP, BROADCAST, RUNNING, MULTICAST, LOWER_UP
            mtu: 1500,
            mac,
            broadcast: [0xff; 6],
            addresses,
        });
    }
    list
}

fn attribute(out: &mut Vec<u8>, kind: u16, data: &[u8]) {
    out.extend_from_slice(&(4 + data.len() as u16).to_le_bytes());
    out.extend_from_slice(&kind.to_le_bytes());
    out.extend_from_slice(data);
    out.resize(out.len().next_multiple_of(4), 0);
}

fn link(interface: &Interface) -> Vec<u8> {
    let mut body = vec![0u8; 2];
    body.extend_from_slice(&interface.kind.to_le_bytes());
    body.extend_from_slice(&interface.index.to_le_bytes());
    body.extend_from_slice(&interface.flags.to_le_bytes());
    body.extend_from_slice(&[0; 4]);
    attribute(&mut body, 1, &interface.mac);
    attribute(&mut body, 2, &interface.broadcast);
    attribute(&mut body, 3, &[interface.name.as_bytes(), b"\0"].concat());
    attribute(&mut body, 4, &interface.mtu.to_le_bytes());
    body
}

fn address(interface: &Interface, address: Addr, prefix: u8) -> Vec<u8> {
    const PERMANENT: u8 = 0x80;
    let (family, scope) = match address {
        Addr::V4(_) => (AF_INET, 0),
        Addr::V6([0xfe, 0x80, ..]) => (AF_INET6, 253),
        Addr::V6(_) => (AF_INET6, 0),
    };
    let scope = if address.is_loopback() { 254 } else { scope };
    let mut body = vec![family as u8, prefix, PERMANENT, scope];
    body.extend_from_slice(&interface.index.to_le_bytes());
    match address {
        Addr::V4(ip) => {
            attribute(&mut body, 1, &ip);
            attribute(&mut body, 2, &ip);
            attribute(&mut body, 3, &[interface.name.as_bytes(), b"\0"].concat());
            if interface.index != 1 {
                let hosts = u32::MAX.checked_shr(prefix as u32).unwrap_or(0);
                let broadcast = u32::from_be_bytes(ip) | hosts;
                attribute(&mut body, 4, &broadcast.to_be_bytes());
            }
        }
        Addr::V6(ip) => attribute(&mut body, 1, &ip),
    }
    body
}

impl Netlink {
    fn message(&self, out: &mut Vec<u8>, kind: u16, flags: u16, sequence: [u8; 4], body: &[u8]) {
        out.extend_from_slice(&((HEADER + body.len()) as u32).to_le_bytes());
        out.extend_from_slice(&kind.to_le_bytes());
        out.extend_from_slice(&flags.to_le_bytes());
        out.extend_from_slice(&sequence);
        out.extend_from_slice(&self.port.to_le_bytes());
        out.extend_from_slice(body);
        out.resize(out.len().next_multiple_of(4), 0);
    }

    /// Answers the request in `data` and returns its length as sent.
    /// shortcut: a lookup of one interface gets the whole list, like a dump;
    /// upgrade when a program asks for one.
    pub(super) fn request(&mut self, data: &[u8]) -> Result<usize, i64> {
        if data.len() < HEADER {
            return Err(EINVAL);
        }
        if self.queue.len() >= MAX_QUEUE {
            return Err(ENOBUFS);
        }
        let kind = u16::from_le_bytes([data[4], data[5]]);
        let sequence = data[8..12].try_into().unwrap();
        let family = data.get(HEADER).copied().unwrap_or(0) as u16;
        let mut answer = Vec::new();
        match kind {
            RTM_GETLINK => {
                for interface in interfaces() {
                    let body = link(&interface);
                    self.message(&mut answer, RTM_NEWLINK, NLM_F_MULTI, sequence, &body);
                }
            }
            RTM_GETADDR => {
                for interface in interfaces() {
                    for &(ip, prefix) in &interface.addresses {
                        if family == 0 || family == ip.family() {
                            let body = address(&interface, ip, prefix);
                            self.message(&mut answer, RTM_NEWADDR, NLM_F_MULTI, sequence, &body);
                        }
                    }
                }
            }
            _ => {
                let mut body = (-(EOPNOTSUPP as i32)).to_le_bytes().to_vec();
                body.extend_from_slice(&data[..HEADER]);
                self.message(&mut answer, NLMSG_ERROR, 0, sequence, &body);
            }
        }
        if kind == RTM_GETLINK || kind == RTM_GETADDR {
            self.message(&mut answer, NLMSG_DONE, NLM_F_MULTI, sequence, &[0; 4]);
        }
        self.queue.push_back(answer);
        wake_poll();
        Ok(data.len())
    }

    /// shortcut: never blocks, as nothing but a request brings an answer;
    /// upgrade when address changes are announced.
    pub(super) fn receive(&mut self, peek: bool) -> Result<Vec<u8>, i64> {
        if peek {
            self.queue.front().cloned()
        } else {
            self.queue.pop_front()
        }
        .ok_or(EAGAIN)
    }

    pub(super) fn pending(&self) -> bool {
        !self.queue.is_empty()
    }

    pub(super) fn name(&self) -> [u8; 12] {
        let mut name = KERNEL;
        name[4..8].copy_from_slice(&self.port.to_le_bytes());
        name
    }
}

/// `socket(AF_NETLINK, SOCK_RAW | SOCK_DGRAM [| flags], NETLINK_ROUTE)`.
pub(super) fn socket(process: &mut Process, kind: u64, protocol: u64) -> Result<i64, i64> {
    const SOCK_RAW: u64 = 3;
    if protocol != 0 {
        return Err(EPROTONOSUPPORT);
    }
    if !matches!(
        kind & !(SOCK_NONBLOCK | SOCK_CLOEXEC),
        SOCK_DGRAM | SOCK_RAW
    ) {
        return Err(ESOCKTNOSUPPORT);
    }
    let nonblocking = kind & SOCK_NONBLOCK != 0;
    let file = Arc::new(OpenFile {
        owner: (process.cred.fsuid, process.cred.fsgid),
        ino: 0,
        device: None,
        pipe: None,
        pty: None,
        pty_master: false,
        duplex: None,
        unix: None,
        snapshot: None,
        socket: None,
        fb: None,
        eventfd: None,
        timerfd: None,
        epoll: None,
        inotify: None,
        netlink: Some(SpinLock::new(Netlink {
            port: process.pid as u32,
            queue: VecDeque::new(),
        })),
        directory: false,
        offset: SpinLock::new(0),
        flags: SpinLock::new(O_RDWR | if nonblocking { O_NONBLOCK } else { 0 }),
    });
    process
        .files
        .lock()
        .insert(file, kind & SOCK_CLOEXEC != 0, 0)
}
