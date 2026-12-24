//! Socket descriptors and the socket system calls.

use super::*;

pub(crate) mod unix;

// --- Sockets (H10) -------------------------------------------------------------

/// Owner of a kernel socket slot; releases it when the last descriptor
/// referring to it is closed.
pub struct SocketHandle {
    pub(super) id: usize,
    /// `AF_INET6`: IPv4 peers are shown as `::ffff:a.b.c.d`.
    pub(super) v6: bool,
}

impl Drop for SocketHandle {
    fn drop(&mut self) {
        crate::net::close(self.id);
    }
}

pub(super) const AF_INET: u16 = 2;
pub(super) const AF_INET6: u16 = 10;
pub(super) const AF_NETLINK: u16 = 16;
pub(super) const SOCK_STREAM: u64 = 1;
pub(super) const SOCK_DGRAM: u64 = 2;
pub(super) const SOCK_TYPE_MASK: u64 = 0xf;
pub(super) const SOCK_NONBLOCK: u64 = 0o4000;
pub(super) const SOCK_CLOEXEC: u64 = 0o2000000;

pub(super) fn socket_of(process: &Process, fd: u64) -> Result<(usize, Arc<OpenFile>), i64> {
    let file = process.files.lock().get(fd)?;
    let id = file.socket.as_ref().ok_or(ENOTSOCK)?.id;
    Ok((id, file))
}

fn is_v6(file: &OpenFile) -> bool {
    file.socket.as_ref().is_some_and(|socket| socket.v6)
}

/// Prefix of an IPv4 address written as IPv6 (RFC 4291, `::ffff:a.b.c.d`).
const V4_MAPPED: [u8; 12] = [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0xff, 0xff];

/// Reads a `sockaddr_in` or `sockaddr_in6` from user memory.
pub(super) fn read_sockaddr(
    user: &mut dyn UserSpace,
    address: u64,
    length: u64,
) -> Result<(crate::net::Addr, u16), i64> {
    if length < 8 {
        return Err(EINVAL);
    }
    let mut raw = [0u8; 28];
    let room = (length as usize).min(raw.len());
    if !user.copy_from_user(address, &mut raw[..room]) {
        return Err(EFAULT);
    }
    let port = u16::from_be_bytes([raw[2], raw[3]]);
    match u16::from_le_bytes([raw[0], raw[1]]) {
        AF_INET => Ok((crate::net::Addr::V4([raw[4], raw[5], raw[6], raw[7]]), port)),
        AF_INET6 => {
            // sin6_flowinfo and sin6_scope_id are not needed for `::1`.
            if length < 24 {
                return Err(EINVAL);
            }
            let mut ip: crate::net::Ipv6 = [0; 16];
            ip.copy_from_slice(&raw[8..24]);
            if let Some(v4) = ip.strip_prefix(&V4_MAPPED) {
                return Ok((crate::net::Addr::V4(v4.try_into().unwrap()), port));
            }
            Ok((crate::net::Addr::V6(ip), port))
        }
        _ => Err(EAFNOSUPPORT),
    }
}

/// Writes `sockaddr_in` or `sockaddr_in6` into user memory (the caller passes
/// the buffer size in and gets the real length back). An IPv6 socket (`v6`)
/// sees IPv4 addresses in their mapped form.
pub(super) fn write_sockaddr(
    user: &mut dyn UserSpace,
    address: u64,
    length_address: u64,
    v6: bool,
    addr: crate::net::Addr,
    port: u16,
) -> Result<(), i64> {
    let mut raw = [0u8; 28];
    let size = match addr {
        crate::net::Addr::V4(ip) if v6 => {
            raw[0..2].copy_from_slice(&AF_INET6.to_le_bytes());
            raw[2..4].copy_from_slice(&port.to_be_bytes());
            raw[8..20].copy_from_slice(&V4_MAPPED);
            raw[20..24].copy_from_slice(&ip);
            28usize
        }
        crate::net::Addr::V4(ip) => {
            raw[0..2].copy_from_slice(&AF_INET.to_le_bytes());
            raw[2..4].copy_from_slice(&port.to_be_bytes());
            raw[4..8].copy_from_slice(&ip);
            16usize
        }
        crate::net::Addr::V6(ip) => {
            raw[0..2].copy_from_slice(&AF_INET6.to_le_bytes());
            raw[2..4].copy_from_slice(&port.to_be_bytes());
            // sin6_flowinfo and sin6_scope_id stay zero.
            raw[8..24].copy_from_slice(&ip);
            28usize
        }
    };
    write_name(user, address, length_address, &raw[..size])
}

/// Copies a socket name out, cut to the caller's buffer, and its real length.
pub(super) fn write_name(
    user: &mut dyn UserSpace,
    address: u64,
    length_address: u64,
    name: &[u8],
) -> Result<(), i64> {
    if address == 0 {
        return Ok(());
    }
    let mut len = [0u8; 4];
    if !user.copy_from_user(length_address, &mut len) {
        return Err(EFAULT);
    }
    let room = u32::from_le_bytes(len) as usize;
    if !user.copy_to_user(address, &name[..room.min(name.len())])
        || !user.copy_to_user(length_address, &(name.len() as u32).to_le_bytes())
    {
        return Err(EFAULT);
    }
    Ok(())
}

fn add_socket(process: &mut Process, id: usize, v6: bool, nonblocking: bool, cloexec: bool) -> i64 {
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
        socket: Some(Arc::new(SocketHandle { id, v6 })),
        fb: None,
        eventfd: None,
        timerfd: None,
        epoll: None,
        inotify: None,
        netlink: None,
        directory: false,
        offset: SpinLock::new(0),
        flags: SpinLock::new(O_RDWR | if nonblocking { O_NONBLOCK } else { 0 }),
    });
    match process.files.lock().insert(file, cloexec, 0) {
        Ok(fd) => fd,
        Err(error) => error,
    }
}

/// `socket(AF_INET | AF_INET6, SOCK_STREAM | SOCK_DGRAM [| flags], 0)`.
pub fn socket(process: &mut Process, domain: u64, kind: u64, protocol: u64) -> i64 {
    result((|| {
        if domain == 1 {
            return unix::socket(process, kind, protocol);
        }
        if domain == AF_NETLINK as u64 {
            return netlink::socket(process, kind, protocol);
        }
        let family = match domain {
            d if d == AF_INET as u64 => AF_INET,
            d if d == AF_INET6 as u64 => AF_INET6,
            _ => return Err(EAFNOSUPPORT),
        };
        let net_kind = match kind & SOCK_TYPE_MASK {
            SOCK_STREAM if protocol == 0 || protocol == 6 => crate::net::Kind::Stream,
            SOCK_DGRAM if protocol == 0 || protocol == 17 => crate::net::Kind::Datagram,
            _ => return Err(EPROTONOSUPPORT),
        };
        let id = crate::net::socket(net_kind, family)?;
        Ok(add_socket(
            process,
            id,
            family == AF_INET6,
            kind & SOCK_NONBLOCK != 0,
            kind & SOCK_CLOEXEC != 0,
        ))
    })())
}

pub fn bind(
    process: &mut Process,
    user: &mut dyn UserSpace,
    fd: u64,
    address: u64,
    length: u64,
) -> i64 {
    result((|| {
        let local = process.files.lock().get(fd)?;
        if let Some(sock) = &local.unix {
            return unix::bind(process, user, sock, address, length);
        }
        if local.netlink.is_some() {
            return Ok(0); // the port was chosen when it was created
        }
        let (id, _) = socket_of(process, fd)?;
        let (ip, port) = read_sockaddr(user, address, length)?;
        // Ports below 1024 are root's (0 asks for any free one).
        if (1..1024).contains(&port) && !process.cred.is_root() {
            return Err(EACCES);
        }
        crate::net::bind(id, ip, port).map(|()| 0)
    })())
}

pub fn listen(process: &mut Process, fd: u64, backlog: u64) -> i64 {
    result((|| {
        let local = process.files.lock().get(fd)?;
        if let Some(sock) = &local.unix {
            return unix::listen(process, sock, backlog);
        }
        let (id, _) = socket_of(process, fd)?;
        crate::net::listen(id, backlog as usize).map(|()| 0)
    })())
}

/// `accept`/`accept4`: takes one completed connection from a listener and
/// installs it as a new descriptor.
pub fn accept(
    process: &mut Process,
    user: &mut dyn UserSpace,
    fd: u64,
    address: u64,
    length_address: u64,
    flags: u64,
) -> i64 {
    result((|| {
        let local = process.files.lock().get(fd)?;
        if let Some(sock) = &local.unix {
            if flags & !(SOCK_NONBLOCK | SOCK_CLOEXEC) != 0 {
                return Err(EINVAL);
            }
            let nonblocking = local.nonblocking();
            return unix::accept(
                process,
                user,
                sock,
                nonblocking,
                address,
                length_address,
                flags,
            );
        }
        let (id, file) = socket_of(process, fd)?;
        if flags & !(SOCK_NONBLOCK | SOCK_CLOEXEC) != 0 {
            return Err(EINVAL);
        }
        let nonblocking = file.nonblocking() || flags & SOCK_NONBLOCK != 0;
        let child = crate::net::accept(id, nonblocking)?;
        if address != 0
            && let Some((ip, port)) = crate::net::endpoints(child).and_then(|(_, peer)| peer)
            && write_sockaddr(user, address, length_address, is_v6(&file), ip, port).is_err()
        {
            crate::net::close(child);
            return Err(EFAULT);
        }
        Ok(add_socket(
            process,
            child,
            is_v6(&file),
            nonblocking,
            flags & SOCK_CLOEXEC != 0,
        ))
    })())
}

pub fn connect(
    process: &mut Process,
    user: &mut dyn UserSpace,
    fd: u64,
    address: u64,
    length: u64,
) -> i64 {
    result((|| {
        let local = process.files.lock().get(fd)?;
        if let Some(sock) = &local.unix {
            return unix::connect(process, user, &local, sock, address, length);
        }
        let (id, file) = socket_of(process, fd)?;
        let (ip, port) = read_sockaddr(user, address, length)?;
        crate::net::connect(id, ip, port, file.nonblocking()).map(|()| 0)
    })())
}

pub fn sendto(
    process: &mut Process,
    user: &mut dyn UserSpace,
    fd: u64,
    buffer: u64,
    length: u64,
    address: u64,
    address_length: u64,
    flags: u64,
) -> i64 {
    result((|| {
        let local = process.files.lock().get(fd)?;
        if let Some(sock) = &local.unix
            && sock.is_datagram()
        {
            let mut data = vec![0u8; (length as usize).min(MAX_TRANSFER)];
            if !user.copy_from_user(buffer, &mut data) {
                return Err(EFAULT);
            }
            let to = if address != 0 {
                Some(unix::read_name(user, address, address_length)?)
            } else {
                None
            };
            let nonblocking = local.nonblocking() || flags & MSG_DONTWAIT != 0;
            return unix::send(process, sock, data, Default::default(), to, nonblocking);
        }
        let pair = process.files.lock().get(fd)?;
        if let Some(send) = &pair.duplex {
            if address != 0 {
                return Err(EISCONN);
            }
            let mut data = vec![0u8; (length as usize).min(MAX_TRANSFER)];
            if !user.copy_from_user(buffer, &mut data) {
                return Err(EFAULT);
            }
            let pipe = send.lock().as_ref().map(|end| end.pipe().clone());
            let nonblocking = pair.nonblocking() || flags & MSG_DONTWAIT != 0;
            return pipe
                .ok_or(EPIPE)?
                .write(&data, nonblocking)
                .map(|n| n as i64);
        }
        if let Some(netlink) = &local.netlink {
            let mut data = vec![0u8; (length as usize).min(MAX_TRANSFER)];
            if !user.copy_from_user(buffer, &mut data) {
                return Err(EFAULT);
            }
            return netlink.lock().request(&data).map(|n| n as i64);
        }
        let (id, file) = socket_of(process, fd)?;
        let to = if address != 0 {
            Some(read_sockaddr(user, address, address_length)?)
        } else {
            None
        };
        let mut data = vec![0u8; (length as usize).min(MAX_TRANSFER)];
        if !user.copy_from_user(buffer, &mut data) {
            return Err(EFAULT);
        }
        crate::net::send(id, &data, to, file.nonblocking()).map(|n| n as i64)
    })())
}

pub fn recvfrom(
    process: &mut Process,
    user: &mut dyn UserSpace,
    fd: u64,
    buffer: u64,
    length: u64,
    address: u64,
    length_address: u64,
    flags: u64,
) -> i64 {
    result((|| {
        let local = process.files.lock().get(fd)?;
        if let Some(sock) = &local.unix {
            if sock.unconnected() {
                return Err(ENOTCONN);
            }
            if sock.is_datagram() {
                let nonblocking = local.nonblocking() || flags & MSG_DONTWAIT != 0;
                let (data, _) = unix::receive(user, sock, address, length_address, nonblocking)?;
                let count = data.len().min(length as usize);
                return if user.copy_to_user(buffer, &data[..count]) {
                    Ok(count as i64)
                } else {
                    Err(EFAULT)
                };
            }
        }
        let pair = process.files.lock().get(fd)?;
        if pair.duplex.is_some() {
            if flags & (MSG_OOB | MSG_PEEK) != 0 {
                return Err(EOPNOTSUPP);
            }
            let Some(pipe::PipeEnd::Read(receive)) = &pair.pipe else {
                return Err(EBADF);
            };
            let mut data = vec![0u8; (length as usize).min(pipe::CAPACITY)];
            let nonblocking = pair.nonblocking() || flags & MSG_DONTWAIT != 0;
            let n = receive.read(&mut data, nonblocking)?;
            if !user.copy_to_user(buffer, &data[..n]) {
                return Err(EFAULT);
            }
            // The peer is unnamed: no address to report.
            if address != 0 && !user.copy_to_user(length_address, &0u32.to_le_bytes()) {
                return Err(EFAULT);
            }
            return Ok(n as i64);
        }
        if let Some(netlink) = &local.netlink {
            let data = netlink.lock().receive(flags & MSG_PEEK != 0)?;
            let count = data.len().min(length as usize);
            if !user.copy_to_user(buffer, &data[..count]) {
                return Err(EFAULT);
            }
            write_name(user, address, length_address, &netlink::KERNEL)?;
            return Ok(if flags & MSG_TRUNC != 0 {
                data.len()
            } else {
                count
            } as i64);
        }
        let (id, file) = socket_of(process, fd)?;
        let mut data = vec![0u8; (length as usize).min(MAX_TRANSFER)];
        let (n, from) = crate::net::recv(id, &mut data, file.nonblocking())?;
        if !user.copy_to_user(buffer, &data[..n]) {
            return Err(EFAULT);
        }
        if let Some((ip, port)) = from {
            write_sockaddr(user, address, length_address, is_v6(&file), ip, port)?;
        }
        Ok(n as i64)
    })())
}

const MSG_OOB: u64 = 1;
const MSG_PEEK: u64 = 2;
const MSG_TRUNC: u64 = 0x20;
const MSG_DONTWAIT: u64 = 0x40;
const IOV_MAX: usize = 1024;
const MSG_CTRUNC: i32 = 8;
const MSG_CMSG_CLOEXEC: u64 = 0x4000_0000;
const SOL_SOCKET_LEVEL: u32 = 1;
const SCM_RIGHTS: u32 = 1;
/// Linux `SCM_MAX_FD`.
const SCM_MAX_FD: usize = 253;
const WORD: usize = core::mem::size_of::<usize>();
/// `struct cmsghdr`: `size_t` length, level and type.
const CMSG_HEADER: usize = WORD + 8;

// `struct msghdr` and `struct iovec` are the kernel ABI of each architecture.
#[cfg(target_pointer_width = "64")]
const MSGHDR_SIZE: usize = 56;
#[cfg(target_pointer_width = "64")]
const MSG_NAME: usize = 0;
#[cfg(target_pointer_width = "64")]
const MSG_NAMELEN: usize = 8;
#[cfg(target_pointer_width = "64")]
const MSG_IOV: usize = 16;
#[cfg(target_pointer_width = "64")]
const MSG_IOVLEN: usize = 24;
#[cfg(target_pointer_width = "64")]
const MSG_CONTROL: usize = 32;
#[cfg(target_pointer_width = "64")]
const MSG_CONTROLLEN: usize = 40;
#[cfg(target_pointer_width = "64")]
const MSG_FLAGS: usize = 48;
#[cfg(target_pointer_width = "64")]
const IOV_SIZE: usize = 16;

#[cfg(target_pointer_width = "32")]
const MSGHDR_SIZE: usize = 28;
#[cfg(target_pointer_width = "32")]
const MSG_NAME: usize = 0;
#[cfg(target_pointer_width = "32")]
const MSG_NAMELEN: usize = 4;
#[cfg(target_pointer_width = "32")]
const MSG_IOV: usize = 8;
#[cfg(target_pointer_width = "32")]
const MSG_IOVLEN: usize = 12;
#[cfg(target_pointer_width = "32")]
const MSG_CONTROL: usize = 16;
#[cfg(target_pointer_width = "32")]
const MSG_CONTROLLEN: usize = 20;
#[cfg(target_pointer_width = "32")]
const MSG_FLAGS: usize = 24;
#[cfg(target_pointer_width = "32")]
const IOV_SIZE: usize = 8;

struct MsgHdr {
    header: u64,
    name: u64,
    namelen: u32,
    iov: u64,
    iovlen: usize,
    control: u64,
    controllen: usize,
}

fn pointer_field(raw: &[u8], offset: usize) -> u64 {
    #[cfg(target_pointer_width = "64")]
    {
        u64::from_le_bytes(raw[offset..offset + 8].try_into().unwrap())
    }
    #[cfg(target_pointer_width = "32")]
    {
        u32::from_le_bytes(raw[offset..offset + 4].try_into().unwrap()) as u64
    }
}

fn length_field(raw: &[u8], offset: usize) -> usize {
    pointer_field(raw, offset) as usize
}

fn read_msghdr(user: &mut dyn UserSpace, address: u64) -> Result<MsgHdr, i64> {
    if address == 0 {
        return Err(EFAULT);
    }
    let mut raw = [0u8; 56];
    if !user.copy_from_user(address, &mut raw[..MSGHDR_SIZE]) {
        return Err(EFAULT);
    }
    Ok(MsgHdr {
        header: address,
        name: pointer_field(&raw, MSG_NAME),
        namelen: u32::from_le_bytes(raw[MSG_NAMELEN..MSG_NAMELEN + 4].try_into().unwrap()),
        iov: pointer_field(&raw, MSG_IOV),
        iovlen: length_field(&raw, MSG_IOVLEN),
        control: pointer_field(&raw, MSG_CONTROL),
        controllen: length_field(&raw, MSG_CONTROLLEN),
    })
}

fn iov_len(user: &mut dyn UserSpace, iov: u64, count: usize) -> Result<usize, i64> {
    if count > IOV_MAX {
        return Err(EINVAL);
    }
    let mut total = 0usize;
    for index in 0..count {
        let mut raw = [0u8; 16];
        if !user.copy_from_user(iov + (index * IOV_SIZE) as u64, &mut raw[..IOV_SIZE]) {
            return Err(EFAULT);
        }
        let len = length_field(&raw, IOV_SIZE / 2);
        total = total.checked_add(len).ok_or(EMSGSIZE)?;
        if total > MAX_TRANSFER {
            return Err(EMSGSIZE);
        }
    }
    Ok(total)
}

fn gather_iov(user: &mut dyn UserSpace, iov: u64, count: usize) -> Result<Vec<u8>, i64> {
    let total = iov_len(user, iov, count)?;
    let mut data = vec![0u8; total];
    let mut offset = 0;
    for index in 0..count {
        let mut raw = [0u8; 16];
        if !user.copy_from_user(iov + (index * IOV_SIZE) as u64, &mut raw[..IOV_SIZE]) {
            return Err(EFAULT);
        }
        let base = pointer_field(&raw, 0);
        let len = length_field(&raw, IOV_SIZE / 2);
        if len != 0 && !user.copy_from_user(base, &mut data[offset..offset + len]) {
            return Err(EFAULT);
        }
        offset += len;
    }
    Ok(data)
}

fn scatter_iov(user: &mut dyn UserSpace, iov: u64, count: usize, data: &[u8]) -> Result<(), i64> {
    let mut offset = 0;
    for index in 0..count {
        if offset == data.len() {
            break;
        }
        let mut raw = [0u8; 16];
        if !user.copy_from_user(iov + (index * IOV_SIZE) as u64, &mut raw[..IOV_SIZE]) {
            return Err(EFAULT);
        }
        let base = pointer_field(&raw, 0);
        let len = length_field(&raw, IOV_SIZE / 2);
        let take = len.min(data.len() - offset);
        if take != 0 && !user.copy_to_user(base, &data[offset..offset + take]) {
            return Err(EFAULT);
        }
        offset += take;
    }
    Ok(())
}

/// Parses the `SCM_RIGHTS` control messages of a `sendmsg` into open files.
fn read_rights(
    process: &Process,
    user: &mut dyn UserSpace,
    msg: &MsgHdr,
) -> Result<pipe::Rights, i64> {
    let mut rights = pipe::Rights::new();
    if msg.control == 0 || msg.controllen == 0 {
        return Ok(rights);
    }
    // Room for one full message of SCM_MAX_FD descriptors and a few headers.
    if msg.controllen > 2048 {
        return Err(EINVAL);
    }
    let mut control = vec![0u8; msg.controllen];
    if !user.copy_from_user(msg.control, &mut control) {
        return Err(EFAULT);
    }
    let mut offset = 0;
    while offset + CMSG_HEADER <= control.len() {
        let header = &control[offset..];
        let length = length_field(header, 0);
        let word = |at: usize| u32::from_le_bytes(header[at..at + 4].try_into().unwrap());
        if length < CMSG_HEADER
            || length > header.len()
            || word(WORD) != SOL_SOCKET_LEVEL
            || word(WORD + 4) != SCM_RIGHTS
        {
            return Err(EINVAL);
        }
        for raw in header[CMSG_HEADER..length].as_chunks::<4>().0 {
            let fd = u32::from_le_bytes(*raw);
            let file = process.files.lock().get(fd as u64)?;
            // shortcut: a socket pair end cannot be passed, which rules out
            // reference cycles without a garbage collector.
            if rights.len() == SCM_MAX_FD || file.unix.is_some() {
                return Err(EINVAL);
            }
            rights.push(file);
        }
        offset += length.next_multiple_of(WORD);
    }
    Ok(rights)
}

/// Installs received descriptors and writes the control message. Returns
/// `msg_flags`; whatever does not fit is closed.
fn write_rights(
    process: &mut Process,
    user: &mut dyn UserSpace,
    msg: &MsgHdr,
    rights: pipe::Rights,
    cloexec: bool,
) -> Result<i32, i64> {
    let room = if msg.control == 0 {
        0
    } else {
        msg.controllen.saturating_sub(CMSG_HEADER) / 4
    };
    let mut flags = if rights.len() > room { MSG_CTRUNC } else { 0 };
    let mut installed = Vec::new();
    for file in rights.into_iter().take(room) {
        match process.files.lock().insert(file, cloexec, 0) {
            Ok(fd) => installed.push(fd as i32),
            Err(_) => {
                flags = MSG_CTRUNC;
                break;
            }
        }
    }
    let mut used = 0;
    let mut copied = true;
    if !installed.is_empty() {
        let length = CMSG_HEADER + 4 * installed.len();
        let mut control = vec![0u8; length];
        control[..WORD].copy_from_slice(&length.to_le_bytes());
        control[WORD..WORD + 4].copy_from_slice(&SOL_SOCKET_LEVEL.to_le_bytes());
        control[WORD + 4..CMSG_HEADER].copy_from_slice(&SCM_RIGHTS.to_le_bytes());
        for (index, fd) in installed.iter().enumerate() {
            let at = CMSG_HEADER + 4 * index;
            control[at..at + 4].copy_from_slice(&fd.to_le_bytes());
        }
        used = length.next_multiple_of(WORD).min(msg.controllen);
        copied = user.copy_to_user(msg.control, &control);
    }
    copied = copied
        && user.copy_to_user(msg.header + MSG_CONTROLLEN as u64, &used.to_le_bytes())
        && user.copy_to_user(msg.header + MSG_FLAGS as u64, &flags.to_le_bytes());
    if !copied {
        for fd in installed {
            let _ = process.files.lock().close(fd as u64);
        }
        return Err(EFAULT);
    }
    Ok(flags)
}

/// `sendmsg`: gathers the iovecs and sends them as one datagram or stream
/// write. Only `AF_UNIX` pairs take ancillary data.
pub fn sendmsg(
    process: &mut Process,
    user: &mut dyn UserSpace,
    fd: u64,
    header: u64,
    flags: u64,
) -> i64 {
    result((|| {
        let local = process.files.lock().get(fd)?;
        if let Some(sock) = &local.unix
            && sock.is_datagram()
        {
            let msg = read_msghdr(user, header)?;
            let data = gather_iov(user, msg.iov, msg.iovlen)?;
            let rights = read_rights(process, user, &msg)?;
            let to = if msg.name != 0 {
                Some(unix::read_name(user, msg.name, msg.namelen as u64)?)
            } else {
                None
            };
            let nonblocking = local.nonblocking() || flags & MSG_DONTWAIT != 0;
            return unix::send(process, sock, data, rights, to, nonblocking);
        }
        let file = process.files.lock().get(fd)?;
        if let Some(send) = &file.duplex {
            if flags & MSG_OOB != 0 {
                return Err(EOPNOTSUPP);
            }
            let msg = read_msghdr(user, header)?;
            let data = gather_iov(user, msg.iov, msg.iovlen)?;
            let mut rights = read_rights(process, user, &msg)?;
            let pipe = send.lock().as_ref().map(|end| end.pipe().clone());
            let nonblocking = file.nonblocking() || flags & MSG_DONTWAIT != 0;
            return pipe
                .ok_or(EPIPE)?
                .write_with(&data, nonblocking, &mut rights)
                .map(|n| n as i64);
        }
        if let Some(netlink) = &file.netlink {
            let msg = read_msghdr(user, header)?;
            let data = gather_iov(user, msg.iov, msg.iovlen)?;
            return netlink.lock().request(&data).map(|n| n as i64);
        }
        let (id, file) = socket_of(process, fd)?;
        if flags & MSG_OOB != 0 {
            return Err(EOPNOTSUPP);
        }
        let msg = read_msghdr(user, header)?;
        let data = gather_iov(user, msg.iov, msg.iovlen)?;
        let to = if msg.name != 0 {
            Some(read_sockaddr(user, msg.name, msg.namelen as u64)?)
        } else {
            None
        };
        let nonblocking = file.nonblocking() || flags & MSG_DONTWAIT != 0;
        crate::net::send(id, &data, to, nonblocking).map(|n| n as i64)
    })())
}

/// `recvmsg`: receives into the iovecs and, when requested, writes the peer
/// address and clears `msg_flags`/`msg_controllen`.
pub fn recvmsg(
    process: &mut Process,
    user: &mut dyn UserSpace,
    fd: u64,
    header: u64,
    flags: u64,
) -> i64 {
    result((|| {
        let local = process.files.lock().get(fd)?;
        if let Some(sock) = &local.unix {
            if sock.unconnected() {
                return Err(ENOTCONN);
            }
            if sock.is_datagram() {
                let msg = read_msghdr(user, header)?;
                let nonblocking = local.nonblocking() || flags & MSG_DONTWAIT != 0;
                let length_address = msg.header + MSG_NAMELEN as u64;
                let (data, rights) =
                    unix::receive(user, sock, msg.name, length_address, nonblocking)?;
                let count = data.len().min(iov_len(user, msg.iov, msg.iovlen)?);
                scatter_iov(user, msg.iov, msg.iovlen, &data[..count])?;
                write_rights(process, user, &msg, rights, flags & MSG_CMSG_CLOEXEC != 0)?;
                return Ok(count as i64);
            }
        }
        let file = process.files.lock().get(fd)?;
        if file.duplex.is_some() {
            if flags & (MSG_OOB | MSG_PEEK) != 0 {
                return Err(EOPNOTSUPP);
            }
            let msg = read_msghdr(user, header)?;
            let total = iov_len(user, msg.iov, msg.iovlen)?;
            let Some(pipe::PipeEnd::Read(receive)) = &file.pipe else {
                return Err(EBADF);
            };
            let mut data = vec![0u8; total.min(pipe::CAPACITY)];
            let nonblocking = file.nonblocking() || flags & MSG_DONTWAIT != 0;
            let (n, rights) = receive.read_with(&mut data, nonblocking)?;
            scatter_iov(user, msg.iov, msg.iovlen, &data[..n])?;
            write_rights(process, user, &msg, rights, flags & MSG_CMSG_CLOEXEC != 0)?;
            return Ok(n as i64);
        }
        if let Some(netlink) = &file.netlink {
            let msg = read_msghdr(user, header)?;
            let data = netlink.lock().receive(flags & MSG_PEEK != 0)?;
            let count = data.len().min(iov_len(user, msg.iov, msg.iovlen)?);
            scatter_iov(user, msg.iov, msg.iovlen, &data[..count])?;
            write_name(
                user,
                msg.name,
                msg.header + MSG_NAMELEN as u64,
                &netlink::KERNEL,
            )?;
            let cut = count < data.len();
            finish_msghdr(user, &msg, if cut { MSG_TRUNC as i32 } else { 0 })?;
            return Ok(if flags & MSG_TRUNC != 0 {
                data.len()
            } else {
                count
            } as i64);
        }
        let (id, file) = socket_of(process, fd)?;
        if flags & (MSG_OOB | MSG_PEEK) != 0 {
            return Err(EOPNOTSUPP);
        }
        let msg = read_msghdr(user, header)?;
        let total = iov_len(user, msg.iov, msg.iovlen)?;
        if total == 0 {
            return Ok(0);
        }
        let mut data = vec![0u8; total];
        let nonblocking = file.nonblocking() || flags & MSG_DONTWAIT != 0;
        let (n, from) = crate::net::recv(id, &mut data, nonblocking)?;
        scatter_iov(user, msg.iov, msg.iovlen, &data[..n])?;
        if msg.name != 0
            && let Some((ip, port)) = from
        {
            let length_address = msg.header + MSG_NAMELEN as u64;
            write_sockaddr(user, msg.name, length_address, is_v6(&file), ip, port)?;
        }
        finish_msghdr(user, &msg, 0)?;
        Ok(n as i64)
    })())
}

/// Completes a received `msghdr` that carries no ancillary data.
fn finish_msghdr(user: &mut dyn UserSpace, msg: &MsgHdr, flags: i32) -> Result<(), i64> {
    if msg.control != 0
        && msg.controllen != 0
        && !user.copy_to_user(msg.header + MSG_CONTROLLEN as u64, &0usize.to_le_bytes())
    {
        return Err(EFAULT);
    }
    if !user.copy_to_user(msg.header + MSG_FLAGS as u64, &flags.to_le_bytes()) {
        return Err(EFAULT);
    }
    Ok(())
}

/// `sendmmsg`: sends up to `count` messages, writing the length of each. An
/// error is only reported when nothing was sent.
pub fn sendmmsg(
    process: &mut Process,
    user: &mut dyn UserSpace,
    fd: u64,
    headers: u64,
    count: u64,
    flags: u64,
) -> i64 {
    // `struct mmsghdr` is a msghdr and an int, padded to a word.
    const STRIDE: u64 = MSGHDR_SIZE as u64 + core::mem::size_of::<usize>() as u64;
    let mut sent = 0;
    for index in 0..(count as u32 as u64).min(IOV_MAX as u64) {
        let header = headers + index * STRIDE;
        let length = sendmsg(process, user, fd, header, flags);
        let failed = if length < 0 {
            length
        } else if !user.copy_to_user(header + MSGHDR_SIZE as u64, &(length as u32).to_le_bytes()) {
            -EFAULT
        } else {
            sent += 1;
            continue;
        };
        return if sent > 0 { sent } else { failed };
    }
    sent
}

pub fn shutdown(process: &mut Process, fd: u64, how: u64) -> i64 {
    result((|| {
        let file = process.files.lock().get(fd)?;
        if let Some(send) = &file.duplex {
            if how == 1 || how == 2 {
                send.lock().take();
                wake_poll();
            }
            return Ok(0);
        }
        let (id, _) = socket_of(process, fd)?;
        if how == 1 || how == 2 {
            crate::net::shutdown_write(id);
        }
        Ok(0)
    })())
}

/// Socket name (`peer` = false) or peer name.
pub fn socket_name(
    process: &mut Process,
    user: &mut dyn UserSpace,
    fd: u64,
    address: u64,
    length_address: u64,
    peer: bool,
) -> i64 {
    result((|| {
        let local = process.files.lock().get(fd)?;
        if let Some(sock) = &local.unix {
            return unix::name(user, sock, address, length_address, peer);
        }
        if process.files.lock().get(fd)?.duplex.is_some() {
            // An unnamed AF_UNIX socket is just its family.
            return if user.copy_to_user(address, &1u16.to_le_bytes())
                && user.copy_to_user(length_address, &2u32.to_le_bytes())
            {
                Ok(0)
            } else {
                Err(EFAULT)
            };
        }
        if let Some(netlink) = &local.netlink {
            let name = netlink.lock().name();
            write_name(user, address, length_address, &name)?;
            return Ok(0);
        }
        let (id, file) = socket_of(process, fd)?;
        let (local, remote) = crate::net::endpoints(id).ok_or(EBADF)?;
        let (ip, port) = if peer { remote.ok_or(ENOTCONN)? } else { local };
        write_sockaddr(user, address, length_address, is_v6(&file), ip, port)?;
        Ok(0)
    })())
}

/// `getsockopt`: only `SOL_SOCKET` options have values.
pub fn getsockopt(
    process: &mut Process,
    user: &mut dyn UserSpace,
    fd: u64,
    level: u64,
    name: u64,
    value: u64,
    length_address: u64,
) -> i64 {
    result((|| {
        let local = process.files.lock().get(fd)?;
        if let Some(sock) = &local.unix {
            return unix::option(user, sock, level, name, value, length_address);
        }
        const SOL_SOCKET: u64 = 1;
        if process.files.lock().get(fd)?.duplex.is_some() {
            let v: i32 = match (level, name) {
                (SOL_SOCKET, 3 | 39) => 1, // SO_TYPE stream, SO_DOMAIN unix
                (SOL_SOCKET, 4 | 30 | 38) => 0,
                _ => return Err(ENOPROTOOPT),
            };
            return if user.copy_to_user(value, &v.to_le_bytes())
                && user.copy_to_user(length_address, &4u32.to_le_bytes())
            {
                Ok(0)
            } else {
                Err(EFAULT)
            };
        }
        let (id, _) = socket_of(process, fd)?;
        let kind = crate::net::kind(id).ok_or(EBADF)?;
        let v: i32 = match (level, name) {
            (IPPROTO_IPV6, IPV6_V6ONLY) if is_v6(&local) => crate::net::v6only(id) as i32,
            (SOL_SOCKET, 7 | 8) => 256 * 1024, // SO_SNDBUF, SO_RCVBUF
            (SOL_SOCKET, 4) => crate::net::take_error(id) as i32, // SO_ERROR
            (SOL_SOCKET, 3) => match kind {
                crate::net::Kind::Stream => 1,
                crate::net::Kind::Datagram => 2,
            }, // SO_TYPE
            (SOL_SOCKET, 30) => {
                if crate::net::is_listening(id) {
                    1
                } else {
                    0
                }
            } // SO_ACCEPTCONN
            (SOL_SOCKET, 38) => match kind {
                crate::net::Kind::Stream => 6,
                crate::net::Kind::Datagram => 17,
            }, // SO_PROTOCOL
            (SOL_SOCKET, 39) => (if is_v6(&local) { AF_INET6 } else { AF_INET }) as i32, // SO_DOMAIN
            _ => return Err(ENOPROTOOPT),
        };
        if !user.copy_to_user(value, &v.to_le_bytes())
            || !user.copy_to_user(length_address, &4u32.to_le_bytes())
        {
            return Err(EFAULT);
        }
        Ok(0)
    })())
}

const IPPROTO_IPV6: u64 = 41;
const IPV6_V6ONLY: u64 = 26;

/// `setsockopt`: `IPV6_V6ONLY` has an effect; the rest is accepted and ignored.
pub fn setsockopt(
    process: &mut Process,
    user: &mut dyn UserSpace,
    fd: u64,
    level: u64,
    name: u64,
    value: u64,
) -> i64 {
    result((|| {
        let file = process.files.lock().get(fd)?;
        if file.unix.is_some() || file.duplex.is_some() || file.netlink.is_some() {
            return Ok(0);
        }
        let (id, _) = socket_of(process, fd)?;
        if (level, name) == (IPPROTO_IPV6, IPV6_V6ONLY) {
            let mut on = [0u8; 4];
            if !user.copy_from_user(value, &mut on) {
                return Err(EFAULT);
            }
            crate::net::set_v6only(id, on != [0; 4])?;
        }
        Ok(0)
    })())
}
