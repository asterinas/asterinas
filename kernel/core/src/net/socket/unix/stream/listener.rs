// SPDX-License-Identifier: MPL-2.0

use core::{
    sync::atomic::{AtomicBool, AtomicUsize, Ordering},
    time::Duration,
};

use aster_rights::ReadDupOp;
use ostd::sync::WaitQueue;

use super::{
    UnixStreamSocket,
    connected::Connected,
    init::Init,
    socket::{SHUT_READ_EVENTS, SHUT_WRITE_EVENTS},
};
use crate::{
    events::IoEvents,
    fs::file::FileLike,
    net::socket::{
        SocketAddr,
        unix::{
            addr::{UnixSocketAddrBound, UnixSocketAddrKey},
            cred::SocketCred,
            stream::socket::OptionSet,
        },
        util::SockShutdownCmd,
    },
    prelude::*,
    process::signal::Pollee,
    util::net::SockType,
};

pub(super) struct Listener {
    backlog: Arc<Backlog>,
    is_write_shutdown: AtomicBool,
}

impl Listener {
    pub(super) fn new(
        addr: UnixSocketAddrBound,
        backlog: usize,
        is_read_shutdown: bool,
        is_write_shutdown: bool,
        pollee: Pollee,
        is_seqpacket: bool,
    ) -> Self {
        let backlog = BACKLOG_TABLE
            .add_backlog(addr, pollee, backlog, is_read_shutdown, is_seqpacket)
            .unwrap();

        Self {
            backlog,
            is_write_shutdown: AtomicBool::new(is_write_shutdown),
        }
    }

    pub(super) fn addr(&self) -> &UnixSocketAddrBound {
        self.backlog.addr()
    }

    pub(super) fn try_accept(
        &self,
        socket_type: SockType,
        is_nonblocking: bool,
    ) -> Result<(Arc<dyn FileLike>, SocketAddr)> {
        debug_assert!(
            socket_type == SockType::SOCK_STREAM || socket_type == SockType::SOCK_SEQPACKET
        );

        let connected = self.backlog.pop_incoming()?;

        let peer_addr = connected.peer_addr().into();
        let options = OptionSet::new_accepted(connected.is_pass_cred());

        let socket =
            UnixStreamSocket::new_connected(connected, options, is_nonblocking, socket_type);
        Ok((socket, peer_addr))
    }

    pub(super) fn listen(&self, backlog: usize) {
        self.backlog.set_backlog(backlog);
    }

    pub(super) fn shutdown(&self, cmd: SockShutdownCmd, pollee: &Pollee) {
        if cmd.shut_read() {
            self.backlog.shutdown();
        }

        if cmd.shut_write() {
            self.is_write_shutdown.store(true, Ordering::Relaxed);
            pollee.notify(SHUT_WRITE_EVENTS);
        }
    }

    pub(super) fn is_read_shutdown(&self) -> bool {
        self.backlog.is_shutdown()
    }

    pub(super) fn is_write_shutdown(&self) -> bool {
        self.is_write_shutdown.load(Ordering::Relaxed)
    }

    pub(super) fn set_pass_cred(&self, is_pass_cred: bool) {
        self.backlog
            .is_pass_cred
            .store(is_pass_cred, Ordering::Relaxed);
    }

    pub(super) fn check_io_events(&self) -> IoEvents {
        self.backlog.check_io_events()
    }

    pub(super) fn cred(&self) -> &SocketCred<ReadDupOp> {
        &self.backlog.listener_cred
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        self.backlog.shutdown();

        BACKLOG_TABLE.remove_backlog(&self.backlog.addr().to_key());
    }
}

static BACKLOG_TABLE: BacklogTable = BacklogTable::new();

struct BacklogTable {
    backlog_sockets: RwLock<BTreeMap<UnixSocketAddrKey, Arc<Backlog>>>,
}

impl BacklogTable {
    const fn new() -> Self {
        Self {
            backlog_sockets: RwLock::new(BTreeMap::new()),
        }
    }

    fn add_backlog(
        &self,
        addr: UnixSocketAddrBound,
        pollee: Pollee,
        backlog: usize,
        is_shutdown: bool,
        is_seqpacket: bool,
    ) -> Option<Arc<Backlog>> {
        let addr_key = addr.to_key();

        let mut backlog_sockets = self.backlog_sockets.write();

        if backlog_sockets.contains_key(&addr_key) {
            return None;
        }

        let new_backlog = Arc::new(Backlog::new(
            addr,
            pollee,
            backlog,
            is_shutdown,
            is_seqpacket,
        ));
        let old_backlog = backlog_sockets.insert(addr_key, new_backlog.clone());
        debug_assert!(old_backlog.is_none());

        Some(new_backlog)
    }

    fn get_backlog(&self, addr_key: &UnixSocketAddrKey) -> Option<Arc<Backlog>> {
        self.backlog_sockets.read().get(addr_key).cloned()
    }

    fn remove_backlog(&self, addr_key: &UnixSocketAddrKey) {
        let old_backlog = self.backlog_sockets.write().remove(addr_key);
        debug_assert!(old_backlog.is_some());
    }
}

pub(super) struct Backlog {
    addr: UnixSocketAddrBound,
    pollee: Pollee,
    backlog: AtomicUsize,
    incoming_conns: SpinLock<Option<VecDeque<Connected>>>,
    connect_wait_queue: WaitQueue,
    listener_cred: SocketCred<ReadDupOp>,
    is_pass_cred: AtomicBool,
    is_seqpacket: bool,
}

impl Backlog {
    fn new(
        addr: UnixSocketAddrBound,
        pollee: Pollee,
        backlog: usize,
        is_shutdown: bool,
        is_seqpacket: bool,
    ) -> Self {
        let incoming_sockets = if is_shutdown {
            None
        } else {
            Some(VecDeque::with_capacity(backlog))
        };

        Self {
            addr,
            pollee,
            backlog: AtomicUsize::new(backlog),
            incoming_conns: SpinLock::new(incoming_sockets),
            connect_wait_queue: WaitQueue::new(),
            listener_cred: SocketCred::<ReadDupOp>::new_current(),
            is_pass_cred: AtomicBool::new(false),
            is_seqpacket,
        }
    }

    fn addr(&self) -> &UnixSocketAddrBound {
        &self.addr
    }

    fn pop_incoming(&self) -> Result<Connected> {
        let mut locked_incoming_conns = self.incoming_conns.lock();

        let Some(incoming_conns) = &mut *locked_incoming_conns else {
            return Err(errno!(EINVAL, "the socket is shut down for reading"));
        };
        let conn = incoming_conns.pop_front();

        drop(locked_incoming_conns);

        if conn.is_some() {
            self.pollee.invalidate();
            self.connect_wait_queue.wake_one();
        }

        conn.ok_or_else(|| errno!(EAGAIN, "no pending connection is available"))
    }

    fn set_backlog(&self, backlog: usize) {
        let old_backlog = self.backlog.swap(backlog, Ordering::Relaxed);

        if old_backlog < backlog {
            self.connect_wait_queue.wake_all();
        }
    }

    fn shutdown(&self) {
        let old_conns = self.incoming_conns.lock().take();

        self.pollee.notify(SHUT_READ_EVENTS);
        self.connect_wait_queue.wake_all();

        // Drop pending connections after releasing the lock, since dropping them may release
        // the last references to files queued with `SCM_RIGHTS`.
        drop(old_conns);
    }

    fn is_shutdown(&self) -> bool {
        self.incoming_conns.lock().is_none()
    }

    fn check_io_events(&self) -> IoEvents {
        if self
            .incoming_conns
            .lock()
            .as_ref()
            .is_some_and(|conns| !conns.is_empty())
        {
            IoEvents::IN
        } else {
            IoEvents::empty()
        }
    }
}

impl Backlog {
    pub(super) fn push_incoming(
        &self,
        init: Init,
        pollee: Pollee,
        options: &OptionSet,
        is_seqpacket: bool,
    ) -> Result<Connected, (Error, Init)> {
        if is_seqpacket != self.is_seqpacket {
            // FIXME: According to the Linux implementation, we should avoid this error by
            // maintaining two socket tables for SOCK_STREAM sockets and SOCK_SEQPACKET sockets
            // separately.
            return Err((
                errno!(
                    ECONNREFUSED,
                    "the listening socket has a different socket type",
                ),
                init,
            ));
        }

        let mut locked_incoming_conns = self.incoming_conns.lock();

        let Some(incoming_conns) = &mut *locked_incoming_conns else {
            return Err((
                errno!(
                    ECONNREFUSED,
                    "the listening socket is shut down for reading",
                ),
                init,
            ));
        };

        if incoming_conns.len() >= self.backlog.load(Ordering::Relaxed) {
            return Err((
                errno!(
                    EAGAIN,
                    "the pending connection queue on the listening socket is full",
                ),
                init,
            ));
        }

        let (client_conn, server_conn) = init.into_connected(
            self.addr.clone(),
            pollee,
            self.listener_cred.dup().restrict(),
        );
        options.apply_to_connected(&client_conn);
        if self.is_pass_cred.load(Ordering::Relaxed) {
            server_conn.set_pass_cred(true);
        }

        incoming_conns.push_back(server_conn);
        self.pollee.notify(IoEvents::IN);

        Ok(client_conn)
    }

    /// Blocks until the backlogs are free and the `try_connect` succeeds, or until interrupted.
    pub(super) fn block_connect<F>(
        &self,
        timeout: Option<Duration>,
        mut try_connect: F,
    ) -> Result<()>
    where
        F: FnMut() -> Result<()>,
    {
        self.connect_wait_queue
            .pause_until_or_timeout(
                || match try_connect() {
                    Err(err) if err.error() == Errno::EAGAIN => None,
                    result => Some(result),
                },
                timeout.as_ref(),
            )
            .map_err(|err| match err.error() {
                Errno::ERESTARTSYS if timeout.is_some() => {
                    errno!(EINTR, "the socket operation is interrupted by a signal")
                }
                Errno::ETIME => errno!(EAGAIN, "the socket timeout expired"),
                _ => err,
            })?
    }
}

/// Returns whether a stream socket is listening at the address.
pub(in crate::net::socket::unix) fn is_listening_at(server_key: &UnixSocketAddrKey) -> bool {
    BACKLOG_TABLE.get_backlog(server_key).is_some()
}

pub(super) fn get_backlog(server_key: &UnixSocketAddrKey) -> Result<Arc<Backlog>> {
    BACKLOG_TABLE
        .get_backlog(server_key)
        .ok_or_else(|| errno!(ECONNREFUSED, "no socket is listening at the remote address",))
}
