// SPDX-License-Identifier: MPL-2.0

//! State shared by all references to a file description.

use core::sync::atomic::Ordering;

use super::{AccessMode, AtomicStatusFlags, FileLike, StatusFlags, file_handle::StatusFlagsUpdate};
use crate::{
    events::{IoEvents, Observer},
    fs::vfs::{notify, path::Path},
    prelude::*,
    process::{
        self, Pid, Process, Uid,
        posix_thread::AsPosixThread,
        signal::{PollAdaptor, constants::SIGIO},
    },
};

/// Common fields for a file description.
///
/// This type is intended to collect state that belongs to the file description rather than to a
/// specific file descriptor.
pub(crate) struct FileCommon {
    path: Path,
    access_mode: AccessMode,
    status_flags: AtomicStatusFlags,
    owner: FileOwner,
}

impl FileCommon {
    /// Creates common state for a file description.
    pub(crate) fn new(path: Path, access_mode: AccessMode, status_flags: StatusFlags) -> Self {
        Self {
            path,
            access_mode,
            status_flags: AtomicStatusFlags::new(status_flags),
            owner: FileOwner::new(),
        }
    }

    /// Returns the path associated with the file description.
    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    /// Returns the access mode of the file description.
    pub(crate) fn access_mode(&self) -> AccessMode {
        self.access_mode
    }

    /// Returns the current file status flags.
    pub(crate) fn status_flags(&self) -> StatusFlags {
        self.status_flags.load(Ordering::Relaxed)
    }

    /// Returns whether the file description is in non-blocking mode.
    pub(crate) fn is_nonblocking(&self) -> bool {
        self.status_flags().contains(StatusFlags::O_NONBLOCK)
    }

    /// Atomically updates the file status flags.
    pub(super) fn update_status_flags(&self, file: &dyn FileLike, update: StatusFlagsUpdate) {
        if !update.affects(StatusFlags::O_ASYNC) {
            self.apply_status_flags(update);
            return;
        }

        let mut owner_guard = self.owner.inner.lock();
        if let Some(owner) = owner_guard.as_mut() {
            if update.flags().contains(StatusFlags::O_ASYNC) {
                owner.register_observer(file);
            } else {
                owner.unregister_observer();
            }
        }
        self.apply_status_flags(update);
    }

    fn apply_status_flags(&self, update: StatusFlagsUpdate) {
        self.status_flags
            .update(Ordering::Relaxed, Ordering::Relaxed, |status_flags| {
                update.apply(status_flags)
            });
    }

    /// Returns the asynchronous I/O signal owner.
    pub(crate) fn owner(&self) -> &FileOwner {
        &self.owner
    }
}

impl Drop for FileCommon {
    fn drop(&mut self) {
        notify::on_close(self);
    }
}

/// The process that receives asynchronous I/O signals for a file description.
pub(crate) struct FileOwner {
    inner: Mutex<Option<Owner>>,
}

impl FileOwner {
    /// Creates an owner state with no process assigned.
    pub(crate) fn new() -> Self {
        Self {
            inner: Mutex::new(None),
        }
    }

    /// Returns the process ID of the current owner.
    pub(crate) fn pid(&self) -> Option<Pid> {
        self.inner.lock().as_ref().map(|owner| owner.pid)
    }

    pub(super) fn set(&self, file: &dyn FileLike, owner: Option<&Arc<Process>>, ctx: &Context) {
        let mut owner_guard = self.inner.lock();
        *owner_guard = None;

        let Some(process) = owner else {
            return;
        };

        let mut owner = Owner::new(process, ctx);
        if file.status_flags().contains(StatusFlags::O_ASYNC) {
            owner.register_observer(file);
        }
        *owner_guard = Some(owner);
    }
}

impl Default for FileOwner {
    fn default() -> Self {
        Self::new()
    }
}

struct Owner {
    pid: Pid,
    process: Weak<Process>,
    setter_cred: SetterCred,
    poller: Option<PollAdaptor<OwnerObserver>>,
}

impl Owner {
    fn new(process: &Arc<Process>, ctx: &Context) -> Self {
        let setter_credentials = ctx.posix_thread.credentials();
        Self {
            pid: process.pid(),
            process: Arc::downgrade(process),
            setter_cred: SetterCred {
                ruid: setter_credentials.ruid(),
                euid: setter_credentials.euid(),
            },
            poller: None,
        }
    }

    fn register_observer(&mut self, file: &dyn FileLike) {
        if self.poller.is_some() {
            return;
        }

        let mut poller =
            PollAdaptor::with_observer(OwnerObserver::new(self.process.clone(), self.setter_cred));
        file.poll(IoEvents::IN | IoEvents::OUT, Some(poller.as_handle_mut()));
        self.poller = Some(poller);
    }

    fn unregister_observer(&mut self) {
        self.poller = None;
    }
}

struct OwnerObserver {
    owner: Weak<Process>,
    setter_cred: SetterCred,
}

impl OwnerObserver {
    fn new(owner: Weak<Process>, setter_cred: SetterCred) -> Self {
        Self { owner, setter_cred }
    }
}

impl Observer<IoEvents> for OwnerObserver {
    fn on_events(&self, _events: &IoEvents) {
        let setter_cred = self.setter_cred;
        process::enqueue_signal_async_if(self.owner.clone(), SIGIO, move |owner| {
            setter_cred.can_signal(owner)
        });
    }
}

/// The UIDs of the thread that called `F_SETOWN`, captured at that time.
///
/// These are not necessarily the credentials of the owner process receiving `SIGIO`:
/// a thread can designate another process as the owner.
#[derive(Clone, Copy)]
struct SetterCred {
    ruid: Uid,
    euid: Uid,
}

impl SetterCred {
    fn can_signal(&self, target: &Process) -> bool {
        let main_thread = target.main_thread();
        let target_credentials = main_thread.as_posix_thread().unwrap().credentials();
        let target_ruid = target_credentials.ruid();
        let target_suid = target_credentials.suid();

        // Reference: <https://elixir.bootlin.com/linux/v6.17/source/fs/fcntl.c#L836>.
        self.euid.is_root()
            || self.euid == target_ruid
            || self.euid == target_suid
            || self.ruid == target_ruid
            || self.ruid == target_suid
    }
}
