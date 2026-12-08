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
pub(super) const SOCK_STREAM: u64 = 1;
pub(super) const SOCK_DGRAM: u64 = 2;
pub(super) const SOCK_TYPE_MASK: u64 = 0xf;
pub(super) const SOCK_NONBLOCK: u64 = 0o4000;
pub(super) const SOCK_CLOEXEC: u64 = 0o2000000;

pub(super) fn socket_of(process: &Process, fd: u64) -> Result<(usize, Arc<OpenFile>), i64> {
    let file = process.files.get(fd)?;
    let id = file.socket.as_ref().ok_or(ENOTSOCK)?.id;
    Ok((id, file))
}

pub(super) fn read_sockaddr(
    user: &mut dyn UserSpace,
    address: u64,
    length: u64,
) -> Result<(crate::net::Ip, u16), i64> {
    if length < 8 {
        return Err(EINVAL);
    }
    let mut raw = [0u8; 8];
    if !user.copy_from_user(address, &mut raw) {
        return Err(EFAULT);
    }
    if u16::from_le_bytes([raw[0], raw[1]]) != AF_INET {
        return Err(EAFNOSUPPORT);
    }
    Ok((
        [raw[4], raw[5], raw[6], raw[7]],
        u16::from_be_bytes([raw[2], raw[3]]),
    ))
}

pub(super) fn write_sockaddr(
    user: &mut dyn UserSpace,
    address: u64,
    length_address: u64,
    ip: crate::net::Ip,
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
    let mut raw = [0u8; 16];
    raw[0..2].copy_from_slice(&AF_INET.to_le_bytes());
    raw[2..4].copy_from_slice(&port.to_be_bytes());
    raw[4..8].copy_from_slice(&ip);
    if !user.copy_to_user(address, &raw[..room.min(16)])
        || !user.copy_to_user(length_address, &16u32.to_le_bytes())
    {
        return Err(EFAULT);
    }
    Ok(())
}

/// `socket(AF_INET, SOCK_STREAM | SOCK_DGRAM [| flags], 0)`.
pub fn socket(process: &mut Process, domain: u64, kind: u64, protocol: u64) -> i64 {
    result((|| {
        if domain != AF_INET as u64 {
            return Err(EAFNOSUPPORT);
        }
        let net_kind = match kind & SOCK_TYPE_MASK {
            SOCK_STREAM if protocol == 0 || protocol == 6 => crate::net::Kind::Stream,
            SOCK_DGRAM if protocol == 0 || protocol == 17 => crate::net::Kind::Datagram,
            _ => return Err(EPROTONOSUPPORT),
        };
        if !crate::net::is_present() {
            return Err(ENETDOWN);
        }
        let id = crate::net::socket(net_kind)?;
        let nonblock = if kind & SOCK_NONBLOCK != 0 {
            O_NONBLOCK
        } else {
            0
        };
        let file = Arc::new(OpenFile {
            ino: 0,
            device: None,
            pipe: None,
            pty: None,
            pty_master: false,
            socket: Some(Arc::new(SocketHandle { id })),
            fb: None,
            eventfd: None,
            timerfd: None,
            epoll: None,
            directory: false,
            offset: SpinLock::new(0),
            flags: SpinLock::new(O_RDWR | nonblock),
        });
        process.files.insert(file, kind & SOCK_CLOEXEC != 0, 0)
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

pub fn shutdown(process: &mut Process, fd: u64, how: u64) -> i64 {
    result((|| {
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
        let (id, _) = socket_of(process, fd)?;
        let (local, remote) = crate::net::endpoints(id).ok_or(EBADF)?;
        let (ip, port) = if peer { remote.ok_or(ENOTCONN)? } else { local };
        write_sockaddr(user, address, length_address, ip, port)?;
        Ok(0)
    })())
}

/// `getsockopt`: only `SOL_SOCKET`/`SO_ERROR` and `SO_TYPE` have values.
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
        let (id, _) = socket_of(process, fd)?;
        const SOL_SOCKET: u64 = 1;
        let v: i32 = match (level, name) {
            (SOL_SOCKET, 4) => crate::net::take_error(id) as i32, // SO_ERROR
            (SOL_SOCKET, 3) => match crate::net::endpoints(id) {
                Some(_) => 1,
                None => 0,
            }, // SO_TYPE (approximate: stream)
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
