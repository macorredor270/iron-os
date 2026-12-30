//! `AF_UNIX` sockets. A connected stream is the same pair of pipes as
//! `socketpair`; a name is a socket node in the tree, so the usual directory
//! search and write permissions decide who reaches it. After `unlink` the
//! name is gone for new clients and existing connections carry on.
//! shortcut: no abstract namespace, `connect` never blocks on a full backlog
//! and unix sockets cannot be passed with `SCM_RIGHTS` (that rules out
//! reference cycles in flight without a garbage collector).

use super::*;
use crate::cred::W;
use alloc::collections::{BTreeMap, VecDeque};

const AF_UNIX: u16 = 1;
const BACKLOG_MAX: usize = 128;
const DATAGRAMS_MAX: usize = 32;

static BOUND: SpinLock<BTreeMap<u64, Weak<Sock>>> = SpinLock::new(BTreeMap::new());
static NEXT: AtomicU64 = AtomicU64::new(1);

/// `struct ucred`: pid, uid, gid.
type PeerCred = [u32; 3];

#[derive(Default)]
struct State {
    /// The name given to `bind`.
    path: String,
    node: u64,
    connected: bool,
    /// `Some` once listening.
    backlog: Option<usize>,
    pending: VecDeque<Arc<OpenFile>>,
    /// Writer of this stream's receive pipe, until a peer takes it.
    inbox: Option<PipeEnd>,
    /// Datagrams with their sender's name and descriptors.
    datagrams: VecDeque<(Vec<u8>, String, pipe::Rights)>,
    /// Default destination of a connected datagram socket.
    destination: u64,
    peer: Option<PeerCred>,
}

pub struct Sock {
    stream: bool,
    state: SpinLock<State>,
}

impl Drop for Sock {
    fn drop(&mut self) {
        let node = self.state.lock().node;
        if node != 0 {
            BOUND.lock().remove(&node);
        }
    }
}

impl Sock {
    fn new(stream: bool, state: State) -> Arc<Self> {
        Arc::new(Self {
            stream,
            state: SpinLock::new(state),
        })
    }

    pub(in crate::files) fn is_datagram(&self) -> bool {
        !self.stream
    }

    /// A stream that has no peer yet cannot be read.
    pub(in crate::files) fn unconnected(&self) -> bool {
        self.stream && !self.state.lock().connected
    }

    fn channel(&self) -> usize {
        self as *const Self as usize
    }

    fn notify(&self) {
        sched::wake(self.channel());
        wake_poll();
    }

    /// Readiness, or `None` for a connected stream (its pipes know).
    pub(in crate::files) fn poll(&self, requested: u16) -> Option<u16> {
        let state = self.state.lock();
        Some(if state.backlog.is_some() {
            if state.pending.is_empty() {
                0
            } else {
                requested & POLLIN
            }
        } else if !self.stream {
            let input = if state.datagrams.is_empty() {
                0
            } else {
                POLLIN
            };
            requested & (POLLOUT | input)
        } else if !state.connected {
            (requested & POLLOUT) | POLLHUP
        } else {
            return None;
        })
    }

    /// Blocks until `ready`, or fails as a non-blocking call would.
    fn wait(&self, nonblocking: bool, ready: impl Fn(&State) -> bool) -> Result<(), i64> {
        if ready(&self.state.lock()) {
            return Ok(());
        }
        if nonblocking || !sched::is_initialized() {
            return Err(EAGAIN);
        }
        let resumed = sched::wait_until_interruptible(
            self.channel(),
            || ready(&self.state.lock()),
            crate::process::current_has_unblocked_signal,
        );
        if resumed { Ok(()) } else { Err(EINTR) }
    }

    fn receive(&self, nonblocking: bool) -> Result<(Vec<u8>, String, pipe::Rights), i64> {
        loop {
            self.wait(nonblocking, |state| !state.datagrams.is_empty())?;
            let next = self.state.lock().datagrams.pop_front();
            if let Some(datagram) = next {
                self.notify();
                return Ok(datagram);
            }
        }
    }

    pub(in crate::files) fn read(&self, nonblocking: bool, length: usize) -> Result<Vec<u8>, i64> {
        let (mut data, _, _) = self.receive(nonblocking)?;
        data.truncate(length);
        Ok(data)
    }
}

fn peer_of(process: &Process) -> PeerCred {
    [process.tgid, process.cred.euid, process.cred.egid]
}

/// The state of one end of a `socketpair`.
pub(in crate::files) fn pair_end(process: &Process) -> Arc<Sock> {
    Sock::new(
        true,
        State {
            connected: true,
            peer: Some(peer_of(process)),
            ..State::default()
        },
    )
}

fn open_file(
    owner: (u32, u32),
    sock: Arc<Sock>,
    pipe: Option<PipeEnd>,
    send: Option<PipeEnd>,
    nonblocking: bool,
) -> Arc<OpenFile> {
    Arc::new(OpenFile {
        owner,
        ino: 0,
        device: None,
        duplex: sock.stream.then(|| SpinLock::new(send)),
        unix: Some(sock),
        pipe,
        pty: None,
        pty_master: false,
        snapshot: None,
        socket: None,
        fb: None,
        eventfd: None,
        timerfd: None,
        epoll: None,
        inotify: None,
        netlink: None,
        directory: false,
        offset: SpinLock::new(0),
        flags: SpinLock::new(O_RDWR | if nonblocking { O_NONBLOCK } else { 0 }),
    })
}

fn install(process: &Process, file: Arc<OpenFile>, cloexec: bool) -> Result<i64, i64> {
    process.files.lock().insert(file, cloexec, 0)
}

pub(super) fn socket(process: &Process, kind: u64, protocol: u64) -> Result<i64, i64> {
    let stream = match kind & SOCK_TYPE_MASK {
        SOCK_STREAM => true,
        SOCK_DGRAM => false,
        _ => return Err(EPROTONOSUPPORT),
    };
    if protocol > 1 {
        return Err(EPROTONOSUPPORT);
    }
    let (receive, inbox) = if stream {
        let (read, write) = Pipe::pair();
        (Some(read), Some(write))
    } else {
        (None, None)
    };
    let sock = Sock::new(
        stream,
        State {
            inbox,
            ..State::default()
        },
    );
    let owner = (process.cred.fsuid, process.cred.fsgid);
    let file = open_file(owner, sock, receive, None, kind & SOCK_NONBLOCK != 0);
    install(process, file, kind & SOCK_CLOEXEC != 0)
}

/// The path in a `sockaddr_un`.
pub(super) fn read_name(
    user: &mut dyn UserSpace,
    address: u64,
    length: u64,
) -> Result<String, i64> {
    if !(3..=110).contains(&length) {
        return Err(EINVAL);
    }
    let mut raw = vec![0u8; length as usize];
    if !user.copy_from_user(address, &mut raw) {
        return Err(EFAULT);
    }
    if u16::from_le_bytes([raw[0], raw[1]]) != AF_UNIX {
        return Err(EINVAL);
    }
    let path = raw[2..].split(|&byte| byte == 0).next().unwrap_or_default();
    if path.is_empty() {
        return Err(EINVAL);
    }
    core::str::from_utf8(path)
        .map(String::from)
        .map_err(|_| EINVAL)
}

/// Writes a `sockaddr_un`, truncated to the caller's length, which receives
/// the full size.
fn write_name(
    user: &mut dyn UserSpace,
    address: u64,
    length_address: u64,
    path: &str,
) -> Result<(), i64> {
    let mut raw = AF_UNIX.to_le_bytes().to_vec();
    if !path.is_empty() {
        raw.extend_from_slice(path.as_bytes());
        raw.push(0);
    }
    let mut room = [0u8; 4];
    if !user.copy_from_user(length_address, &mut room) {
        return Err(EFAULT);
    }
    let count = raw.len().min(u32::from_le_bytes(room) as usize);
    if user.copy_to_user(address, &raw[..count])
        && user.copy_to_user(length_address, &(raw.len() as u32).to_le_bytes())
    {
        Ok(())
    } else {
        Err(EFAULT)
    }
}

/// The socket behind a name, if the caller may write to it.
fn lookup(process: &Process, path: &str) -> Result<Arc<Sock>, i64> {
    // A sandbox declares file prefixes, not sockets: fail closed.
    if process.sandbox.is_active() {
        return Err(EPERM);
    }
    let start = cwd(process);
    let node = with_fs(&process.cred, |fs| {
        let ino = fs.lookup(start, path, true)?;
        fs.access(ino, W)?;
        match fs.inode(ino)?.node {
            Node::Socket(id) => Ok(id),
            _ => Err(ECONNREFUSED),
        }
    })?;
    by_node(node)
}

fn by_node(node: u64) -> Result<Arc<Sock>, i64> {
    let found = BOUND.lock().get(&node).and_then(Weak::upgrade);
    found.ok_or(ECONNREFUSED)
}

pub(super) fn bind(
    process: &Process,
    user: &mut dyn UserSpace,
    sock: &Arc<Sock>,
    address: u64,
    length: u64,
) -> Result<i64, i64> {
    let path = read_name(user, address, length)?;
    if process.sandbox.is_active() {
        return Err(EPERM);
    }
    if sock.state.lock().node != 0 {
        return Err(EINVAL);
    }
    let node = NEXT.fetch_add(1, Ordering::Relaxed);
    let umask = process.fs.lock().umask;
    let (start, mode) = (cwd(process), 0o777 & !umask);
    with_fs(&process.cred, |fs| {
        fs.create(start, &path, Node::Socket(node), mode)
    })
    .map_err(|error| if error == EEXIST { EADDRINUSE } else { error })?;
    BOUND.lock().insert(node, Arc::downgrade(sock));
    let mut state = sock.state.lock();
    (state.path, state.node) = (path, node);
    Ok(0)
}

pub(super) fn listen(process: &Process, sock: &Sock, backlog: u64) -> Result<i64, i64> {
    let peer = peer_of(process);
    let mut state = sock.state.lock();
    if !sock.stream {
        return Err(EOPNOTSUPP);
    }
    if state.node == 0 || state.connected {
        return Err(EINVAL);
    }
    state.backlog = Some((backlog as u32 as usize).min(BACKLOG_MAX));
    state.peer = Some(peer);
    Ok(0)
}

pub(super) fn connect(
    process: &Process,
    user: &mut dyn UserSpace,
    file: &OpenFile,
    sock: &Arc<Sock>,
    address: u64,
    length: u64,
) -> Result<i64, i64> {
    let path = read_name(user, address, length)?;
    let target = lookup(process, &path)?;
    if target.stream != sock.stream {
        return Err(EPROTOTYPE);
    }
    if !sock.stream {
        let node = target.state.lock().node;
        sock.state.lock().destination = node;
        return Ok(0);
    }
    let inbox = {
        let mut state = sock.state.lock();
        if state.connected {
            return Err(EISCONN);
        }
        if state.backlog.is_some() {
            return Err(EINVAL);
        }
        state.inbox.take().ok_or(EINVAL)?
    };
    let connector = peer_of(process);
    let name = sock.state.lock().path.clone();
    let owner = (process.cred.fsuid, process.cred.fsgid);
    let mut listener = target.state.lock();
    let room = listener.backlog.ok_or(ECONNREFUSED).and_then(|backlog| {
        if listener.pending.len() > backlog {
            Err(EAGAIN)
        } else {
            Ok(())
        }
    });
    if let Err(error) = room {
        drop(listener);
        sock.state.lock().inbox = Some(inbox);
        return Err(error);
    }
    let (receive, send) = Pipe::pair();
    let server = Sock::new(
        true,
        State {
            path: listener.path.clone(),
            connected: true,
            peer: Some(connector),
            ..State::default()
        },
    );
    listener
        .pending
        .push_back(open_file(owner, server, Some(receive), Some(inbox), false));
    let listener_cred = listener.peer;
    drop(listener);
    if let Some(slot) = &file.duplex {
        *slot.lock() = Some(send);
    }
    let mut state = sock.state.lock();
    (state.connected, state.peer, state.path) = (true, listener_cred, name);
    drop(state);
    target.notify();
    sock.notify();
    Ok(0)
}

pub(super) fn accept(
    process: &Process,
    user: &mut dyn UserSpace,
    sock: &Sock,
    nonblocking: bool,
    address: u64,
    length_address: u64,
    flags: u64,
) -> Result<i64, i64> {
    if sock.state.lock().backlog.is_none() {
        return Err(EINVAL);
    }
    let file = loop {
        sock.wait(nonblocking, |state| !state.pending.is_empty())?;
        let next = sock.state.lock().pending.pop_front();
        if let Some(file) = next {
            break file;
        }
    };
    // The client's name is not recorded: it reads as unnamed.
    if address != 0 {
        write_name(user, address, length_address, "")?;
    }
    if flags & SOCK_NONBLOCK != 0 {
        *file.flags.lock() |= O_NONBLOCK;
    }
    install(process, file, flags & SOCK_CLOEXEC != 0)
}

/// Sends one datagram to `address`, or to the connected destination.
pub(in crate::files) fn send(
    process: &Process,
    sock: &Sock,
    data: Vec<u8>,
    rights: pipe::Rights,
    to: Option<String>,
    nonblocking: bool,
) -> Result<i64, i64> {
    let target = if let Some(path) = to {
        lookup(process, &path)?
    } else {
        let destination = sock.state.lock().destination;
        if destination == 0 {
            return Err(ENOTCONN);
        }
        by_node(destination)?
    };
    if target.stream {
        return Err(EPROTOTYPE);
    }
    if data.len() > pipe::CAPACITY {
        return Err(EMSGSIZE);
    }
    let from = sock.state.lock().path.clone();
    let count = data.len() as i64;
    let mut datagram = Some((data, from, rights));
    loop {
        target.wait(nonblocking, |state| state.datagrams.len() < DATAGRAMS_MAX)?;
        let mut state = target.state.lock();
        if state.datagrams.len() < DATAGRAMS_MAX {
            state.datagrams.extend(datagram.take());
            break;
        }
    }
    target.notify();
    Ok(count)
}

/// Takes one datagram: its bytes, the sender's address and descriptors.
pub(super) fn receive(
    user: &mut dyn UserSpace,
    sock: &Sock,
    address: u64,
    length_address: u64,
    nonblocking: bool,
) -> Result<(Vec<u8>, pipe::Rights), i64> {
    let (data, from, rights) = sock.receive(nonblocking)?;
    if address != 0 {
        write_name(user, address, length_address, &from)?;
    }
    Ok((data, rights))
}

pub(super) fn name(
    user: &mut dyn UserSpace,
    sock: &Sock,
    address: u64,
    length_address: u64,
    peer: bool,
) -> Result<i64, i64> {
    let path = if !peer {
        sock.state.lock().path.clone()
    } else {
        let (connected, destination) = {
            let state = sock.state.lock();
            (state.connected, state.destination)
        };
        match by_node(destination) {
            Ok(other) => other.state.lock().path.clone(),
            // A stream's peer name is only known to be unnamed or its own.
            Err(_) if connected => String::new(),
            Err(_) => return Err(ENOTCONN),
        }
    };
    write_name(user, address, length_address, &path)?;
    Ok(0)
}

pub(super) fn option(
    user: &mut dyn UserSpace,
    sock: &Sock,
    level: u64,
    name: u64,
    value: u64,
    length_address: u64,
) -> Result<i64, i64> {
    const SOL_SOCKET: u64 = 1;
    let (listening, peer) = {
        let state = sock.state.lock();
        (state.backlog.is_some(), state.peer)
    };
    let words: Vec<u32> = match (level, name) {
        (SOL_SOCKET, 3) => vec![if sock.stream { 1 } else { 2 }], // SO_TYPE
        (SOL_SOCKET, 39) => vec![AF_UNIX.into()],                 // SO_DOMAIN
        (SOL_SOCKET, 30) => vec![listening.into()],               // SO_ACCEPTCONN
        (SOL_SOCKET, 4 | 38) => vec![0],                          // SO_ERROR, SO_PROTOCOL
        // SO_PEERCRED; without a peer Linux reports pid 0 and ids -1.
        (SOL_SOCKET, 17) => peer.unwrap_or([0, u32::MAX, u32::MAX]).to_vec(),
        _ => return Err(ENOPROTOOPT),
    };
    let bytes: Vec<u8> = words.iter().flat_map(|word| word.to_le_bytes()).collect();
    if user.copy_to_user(value, &bytes)
        && user.copy_to_user(length_address, &(bytes.len() as u32).to_le_bytes())
    {
        Ok(0)
    } else {
        Err(EFAULT)
    }
}
