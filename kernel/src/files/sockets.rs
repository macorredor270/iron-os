//! Socket descriptors and the socket system calls.

use super::*;

// --- Sockets (H10) -------------------------------------------------------------

/// Owner of a kernel socket slot; releases it when the last descriptor
/// referring to it is closed.
pub struct SocketHandle {
    pub(super) id: usize,
}

impl Drop for SocketHandle {
    fn drop(&mut self) {
        crate::net::close(self.id);
    }
}

pub(super) const AF_INET: u16 = 2;
pub(super) const AF_INET6: u16 = 10;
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
            Ok((crate::net::Addr::V6(ip), port))
        }
        _ => Err(EAFNOSUPPORT),
    }
}

/// Writes `sockaddr_in` or `sockaddr_in6` into user memory (the caller passes
/// the buffer size in and gets the real length back).
pub(super) fn write_sockaddr(
    user: &mut dyn UserSpace,
    address: u64,
    length_address: u64,
    addr: crate::net::Addr,
    port: u16,
) -> Result<(), i64> {
    if address == 0 {
        return Ok(());
    }
    let mut len = [0u8; 4];
    if !user.copy_from_user(length_address, &mut len) {
        return Err(EFAULT);
    }
    let room = u32::from_le_bytes(len) as usize;
    let mut raw = [0u8; 28];
    let size = match addr {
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
    if !user.copy_to_user(address, &raw[..room.min(size)])
        || !user.copy_to_user(length_address, &(size as u32).to_le_bytes())
    {
        return Err(EFAULT);
    }
    Ok(())
}

fn add_socket(process: &mut Process, id: usize, nonblocking: bool, cloexec: bool) -> i64 {
    let file = Arc::new(OpenFile {
        ino: 0,
        device: None,
        pipe: None,
        pty: None,
        pty_master: false,
        duplex: None,
        socket: Some(Arc::new(SocketHandle { id })),
        fb: None,
        eventfd: None,
        timerfd: None,
        epoll: None,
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
        if !crate::net::is_present() {
            return Err(ENETDOWN);
        }
        let id = crate::net::socket(net_kind, family)?;
        Ok(add_socket(
            process,
            id,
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
        let (id, _) = socket_of(process, fd)?;
        let (ip, port) = read_sockaddr(user, address, length)?;
        crate::net::bind(id, ip, port).map(|()| 0)
    })())
}

pub fn listen(process: &mut Process, fd: u64, backlog: u64) -> i64 {
    result((|| {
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
        let (id, file) = socket_of(process, fd)?;
        if flags & !(SOCK_NONBLOCK | SOCK_CLOEXEC) != 0 {
            return Err(EINVAL);
        }
        let nonblocking = file.nonblocking() || flags & SOCK_NONBLOCK != 0;
        let child = crate::net::accept(id, nonblocking)?;
        if address != 0
            && let Some((ip, port)) = crate::net::endpoints(child).and_then(|(_, peer)| peer)
            && write_sockaddr(user, address, length_address, ip, port).is_err()
        {
            crate::net::close(child);
            return Err(EFAULT);
        }
        Ok(add_socket(
            process,
            child,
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
) -> i64 {
    result((|| {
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
) -> i64 {
    result((|| {
        let (id, file) = socket_of(process, fd)?;
        let mut data = vec![0u8; (length as usize).min(MAX_TRANSFER)];
        let (n, from) = crate::net::recv(id, &mut data, file.nonblocking())?;
        if !user.copy_to_user(buffer, &data[..n]) {
            return Err(EFAULT);
        }
        if let Some((ip, port)) = from {
            write_sockaddr(user, address, length_address, ip, port)?;
        }
        Ok(n as i64)
    })())
}

const MSG_OOB: u64 = 1;
const MSG_PEEK: u64 = 2;
const MSG_DONTWAIT: u64 = 0x40;
const IOV_MAX: usize = 1024;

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

/// `sendmsg`: gathers the iovecs and sends them as one datagram or stream
/// write. Ancillary data is not supported yet and is ignored.
pub fn sendmsg(
    process: &mut Process,
    user: &mut dyn UserSpace,
    fd: u64,
    header: u64,
    flags: u64,
) -> i64 {
    result((|| {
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
        if msg.name != 0 {
            if let Some((ip, port)) = from {
                write_sockaddr(user, msg.name, msg.header + MSG_NAMELEN as u64, ip, port)?;
            }
        }
        if msg.control != 0 && msg.controllen != 0 {
            let zero = 0usize.to_le_bytes();
            if !user.copy_to_user(
                msg.header + MSG_CONTROLLEN as u64,
                &zero[..core::mem::size_of::<usize>()],
            ) {
                return Err(EFAULT);
            }
        }
        if !user.copy_to_user(msg.header + MSG_FLAGS as u64, &0i32.to_le_bytes()) {
            return Err(EFAULT);
        }
        Ok(n as i64)
    })())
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
        let (id, _) = socket_of(process, fd)?;
        let (local, remote) = crate::net::endpoints(id).ok_or(EBADF)?;
        let (ip, port) = if peer { remote.ok_or(ENOTCONN)? } else { local };
        write_sockaddr(user, address, length_address, ip, port)?;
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
            (SOL_SOCKET, 39) => crate::net::family(id).unwrap_or(AF_INET) as i32, // SO_DOMAIN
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

/// `setsockopt`: accepted and ignored for common options (no-ops here).
pub fn setsockopt(process: &mut Process, fd: u64) -> i64 {
    result(socket_of(process, fd).map(|_| 0))
}
