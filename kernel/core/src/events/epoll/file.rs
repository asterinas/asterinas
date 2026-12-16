// SPDX-License-Identifier: MPL-2.0

use core::{borrow::Borrow, fmt::Display, time::Duration};

use keyable_arc::KeyableWeak;

use super::{
    EpollCtl, EpollEvent, EpollFlags,
    entry::{Entry, EntryKey, ReadySet},
};
use crate::{
    events::IoEvents,
    fs::{
        file::{
            AccessMode, CreationFlags, FileCommon, FileLike, StatusFlags,
            file_table::{FdFlags, FileDesc, get_file_fast},
        },
        pseudofs::AnonInodeFs,
    },
    prelude::*,
    process::{
        posix_thread::ThreadLocal,
        signal::{PollHandle, Pollable},
    },
    util::ioctl::RawIoctl,
};

/// A lock that serializes the insertions of new epoll entries whose files are epoll files.
///
/// Such an insertion adds an edge to the graph of epoll files, where an edge points from a watcher
/// to the watched file. Readiness notifications travel in the opposite direction and can re-enter
/// `ReadySet::push` if the graph has a loop (see [`EpollFile::would_form_loop`]). So the loop check
/// and the insertion must happen atomically with respect to other insertions; otherwise, two
/// concurrent insertions could form a loop behind each other's back.
///
/// Lock order: `EPOLL_GRAPH_LOCK` before any [`EpollFile::interest`] lock.
static EPOLL_GRAPH_LOCK: Mutex<()> = Mutex::new(());

/// A file-like object that provides epoll API.
///
/// Conceptually, we maintain two lists: one consists of all interesting files,
/// which can be managed by the epoll ctl commands; the other are for ready files,
/// which are files that have some events. A epoll wait only needs to iterate the
/// ready list and poll each file to see if the file is ready for the interesting
/// I/O.
///
/// To maintain the ready list, we need to monitor interesting events that happen
/// on the files. To do so, the `EpollFile` registers itself as an `Observer` to
/// the monotored files. Thus, we can add a file to the ready list when an interesting
/// event happens on the file.
pub(crate) struct EpollFile {
    // All interesting entries.
    interest: Mutex<BTreeSet<EntryHolder>>,
    // A set of ready entries.
    //
    // Keep this in a separate `Arc` to avoid dropping `EpollFile` in the observer callback, which
    // may cause deadlocks.
    ready: Arc<ReadySet>,
    /// The common state for this epoll file.
    common: FileCommon,
}

impl EpollFile {
    /// Creates a new epoll file.
    pub(crate) fn new() -> Arc<Self> {
        let pseudo_path = AnonInodeFs::new_path(|_| "anon_inode:[eventpoll]".to_string());

        Arc::new(Self {
            interest: Mutex::new(BTreeSet::new()),
            ready: Arc::new(ReadySet::new()),
            // Reference: <https://elixir.bootlin.com/linux/v7.0/source/fs/eventpoll.c#L2191>.
            common: FileCommon::new(pseudo_path, AccessMode::O_RDWR, StatusFlags::empty()),
        })
    }

    /// Controls the interest list of the epoll file.
    pub(crate) fn control(&self, thread_local: &ThreadLocal, cmd: &EpollCtl) -> Result<()> {
        let fd = match cmd {
            EpollCtl::Add(fd, ..) => *fd,
            EpollCtl::Del(fd) => *fd,
            EpollCtl::Mod(fd, ..) => *fd,
        };

        let mut file_table = thread_local.borrow_file_table_mut();
        let file = get_file_fast!(&mut file_table, fd).into_owned();
        drop(file_table);

        // A deadlock can occur if an epoll file becomes ready, wakes up other epoll files, and then
        // loops back to itself. So we must reject all such loops in advance. Watching the epoll file
        // itself is rejected here; longer loops are rejected in the `Add` arm below.
        if core::ptr::addr_eq(self, file.as_ref()) {
            return Err(errno!(
                EINVAL,
                "the epoll file and the target cannot be the same"
            ));
        }

        match *cmd {
            EpollCtl::Add(fd, ep_event, ep_flags) => {
                // Adding an entry whose file is an epoll file adds an edge to the graph of epoll
                // files. Readiness notifications travel along this graph in the reverse direction,
                // so a loop in the graph would bounce between the looped `ReadySet`s and re-enter
                // `ReadySet::push` while its `entries` lock is held (see `ReadySet::push`). Reject
                // such additions with `ELOOP`, just like Linux does.
                //
                // The graph lock makes the loop check and the insertion atomic with respect to other
                // insertions; otherwise two concurrent insertions could form a loop behind each
                // other's back. Deletions do not take the lock: they can only remove edges.
                let _graph_guard = file
                    .downcast_ref::<EpollFile>()
                    .map(|_| EPOLL_GRAPH_LOCK.lock());

                if self.would_form_loop(&file) {
                    return Err(errno!(
                        ELOOP,
                        "the new entry would create a loop of epoll files"
                    ));
                }

                self.add_interest(fd, file, ep_event, ep_flags)
            }
            EpollCtl::Del(fd) => self.del_interest(fd, Arc::downgrade(&file).into()),
            EpollCtl::Mod(fd, ep_event, ep_flags) => {
                self.mod_interest(fd, file, ep_event, ep_flags)
            }
        }
    }

    /// Returns `true` if watching `target` would create a loop of epoll files.
    ///
    /// Adding `target` to the interest list of `self` creates an edge from `self` to `target` in the
    /// graph of epoll files. Readiness notifications travel along the edges of this graph in the
    /// reverse direction (see [`ReadySet::push`]), so a loop in this graph would bounce between the
    /// looped ready sets and re-enter `ReadySet::push` while its `entries` lock is held.
    ///
    /// Such a loop exists if and only if `self` can be reached from `target` by following the
    /// interest lists of the visited epoll files.
    fn would_form_loop(&self, target: &Arc<dyn FileLike>) -> bool {
        // Only epoll files can watch other files, so a non-epoll target cannot form a loop.
        if target.downcast_ref::<EpollFile>().is_none() {
            return false;
        }

        // Perform a depth-first search from `target`. The visited files are kept alive so that
        // their addresses stay unique for the duration of the search; otherwise a dropped file
        // could be replaced by a new one at the same address and be wrongly considered visited.
        let mut visited: BTreeMap<usize, Arc<dyn FileLike>> = BTreeMap::new();
        let mut pending = vec![target.clone()];

        while let Some(file) = pending.pop() {
            let Some(epoll_file) = file.downcast_ref::<EpollFile>() else {
                // Only epoll files can watch other files, so the search stops here.
                continue;
            };

            if core::ptr::addr_eq(epoll_file, self) {
                return true;
            }

            let addr = epoll_file as *const EpollFile as usize;
            if visited.insert(addr, file.clone()).is_some() {
                continue;
            }

            for entry in epoll_file.interest.lock().iter() {
                if let Some(watched) = entry.0.file()
                    && watched.downcast_ref::<EpollFile>().is_some()
                {
                    pending.push(watched);
                }
            }
        }

        false
    }

    fn add_interest(
        &self,
        fd: FileDesc,
        file: Arc<dyn FileLike>,
        ep_event: EpollEvent,
        ep_flags: EpollFlags,
    ) -> Result<()> {
        self.warn_unsupported_flags(&ep_flags);

        // Add the new entry to the interest list and start monitoring its events
        let ready_entry = {
            let mut interest = self.interest.lock();

            if interest.contains(&EntryKey::from((fd, &file))) {
                return Err(errno!(EEXIST, "the file is already in the interest list"));
            }

            let entry = Entry::new(fd, Arc::downgrade(&file).into(), self.ready.clone());
            let events = entry.update(ep_event, ep_flags);

            let ready_entry = if !events.is_empty() {
                Some(entry.clone())
            } else {
                None
            };

            let inserted = interest.insert(entry.into());
            assert!(inserted);

            ready_entry
        };

        // Add the new entry to the ready list if the file is ready
        if let Some(entry) = ready_entry {
            self.ready.push(entry.observer());
        }

        Ok(())
    }

    fn del_interest(&self, fd: FileDesc, file: KeyableWeak<dyn FileLike>) -> Result<()> {
        // If this epoll entry is in the ready list, then we should delete it.
        // But unfortunately, deleting an entry from the ready list has a
        // complexity of O(N).
        //
        // To optimize performance, we postpone the actual deletion to the time
        // when the ready list is scanned in `EpolFile::wait`. This can be done
        // because the strong reference count will reach zero and `Weak::upgrade`
        // will fail.

        if !self.interest.lock().remove(&EntryKey::from((fd, file))) {
            return Err(errno!(ENOENT, "the file is not in the interest list"));
        }

        Ok(())
    }

    fn mod_interest(
        &self,
        fd: FileDesc,
        file: Arc<dyn FileLike>,
        new_ep_event: EpollEvent,
        new_ep_flags: EpollFlags,
    ) -> Result<()> {
        self.warn_unsupported_flags(&new_ep_flags);

        // Update the epoll entry
        let ready_entry = {
            let interest = self.interest.lock();

            let EntryHolder(entry) = interest
                .get(&EntryKey::from((fd, &file)))
                .ok_or_else(|| errno!(ENOENT, "the file is not in the interest list"))?;
            let events = entry.update(new_ep_event, new_ep_flags);

            if !events.is_empty() {
                Some(entry.clone())
            } else {
                None
            }
        };

        // Add the updated entry to the ready list if the file is ready
        if let Some(entry) = ready_entry {
            self.ready.push(entry.observer());
        }

        Ok(())
    }

    /// Waits for interesting events happen on the files in the interest list
    /// of the epoll file.
    ///
    /// This method blocks until either some interesting events happen or
    /// the timeout expires or a signal arrives. The first case returns
    /// `Ok(events)`, where `events` is a `Vec` containing at most `max_events`
    /// number of `EpollEvent`s. The second and third case returns errors.
    ///
    /// When `max_events` equals to zero, the method returns when the timeout
    /// expires or a signal arrives.
    pub(crate) fn wait(
        &self,
        max_events: usize,
        timeout: Option<&Duration>,
    ) -> Result<Vec<EpollEvent>> {
        let mut ep_events = Vec::new();

        self.wait_events(IoEvents::IN, timeout, || {
            self.pop_multi_ready(max_events, &mut ep_events);

            if ep_events.is_empty() {
                return Err(errno!(EAGAIN, "there are no available events"));
            }

            Ok(())
        })?;

        Ok(ep_events)
    }

    fn pop_multi_ready(&self, max_events: usize, ep_events: &mut Vec<EpollEvent>) {
        let mut pop_iter = self.ready.lock_pop();

        loop {
            if ep_events.len() >= max_events {
                break;
            }

            // Since we're holding `pop_guard` (in `pop_iter`), no one else can pop the entries
            // from the ready list. This guarantees that `next` will pop the ready entries we see
            // when `pop_multi_ready` starts executing, so that such entries are never duplicated.
            let Some(entry) = pop_iter.next() else {
                break;
            };

            // Poll the events. If the file is dead, we will remove the entry.
            let Some((ep_event, is_still_ready)) = entry.poll() else {
                // We're removing entries whose files are dead. This can only fail if user programs
                // remove the entry at the same time, and we run into some race conditions.
                //
                // However, this has very limited impact because we will never remove a wrong entry. So
                // the error can be silently ignored.
                let _ = self.del_interest(entry.fd(), entry.file_weak().clone());
                continue;
            };

            // Save the event in the output vector, if any.
            if let Some(event) = ep_event {
                ep_events.push(event);
            }

            // Add the entry back to the ready list, if necessary.
            if is_still_ready {
                self.ready.push(entry.observer());
            }
        }
    }

    fn warn_unsupported_flags(&self, flags: &EpollFlags) {
        if flags.intersects(EpollFlags::EXCLUSIVE | EpollFlags::WAKE_UP) {
            warn!("{:?} contains unsupported flags", flags);
        }
    }
}

impl Pollable for EpollFile {
    fn poll(&self, mask: IoEvents, poller: Option<&mut PollHandle>) -> IoEvents {
        self.ready.poll(mask, poller)
    }
}

// Implement the common methods required by FileHandle
impl FileLike for EpollFile {
    fn ioctl(&self, _raw_ioctl: RawIoctl) -> Result<i32> {
        Err(errno!(ENOTTY, "epoll files do not support ioctl"))
    }

    fn common(&self) -> &FileCommon {
        &self.common
    }

    fn dump_proc_fdinfo(self: Arc<Self>, fd_flags: FdFlags) -> Box<dyn Display> {
        struct FdInfo {
            inner: Arc<EpollFile>,
            fd_flags: FdFlags,
        }

        impl Display for FdInfo {
            fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
                let mut flags = self.inner.common.status_flags().bits()
                    | self.inner.common.access_mode() as u32;
                if self.fd_flags.contains(FdFlags::CLOEXEC) {
                    flags |= CreationFlags::O_CLOEXEC.bits();
                }

                writeln!(f, "pos:\t{}", 0)?;
                writeln!(f, "flags:\t0{:o}", flags)?;
                writeln!(f, "mnt_id:\t{}", AnonInodeFs::mount_node().id())?;
                writeln!(f, "ino:\t{}", AnonInodeFs::shared_inode().ino())?;
                for entry in self.inner.interest.lock().iter() {
                    writeln!(f, "{}", entry.0)?;
                }

                Ok(())
            }
        }

        Box::new(FdInfo {
            inner: self,
            fd_flags,
        })
    }
}

struct EntryHolder(Arc<Entry>);

impl PartialOrd for EntryHolder {
    fn partial_cmp(&self, other: &Self) -> Option<core::cmp::Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for EntryHolder {
    fn cmp(&self, other: &Self) -> core::cmp::Ordering {
        self.0.key().cmp(other.0.key())
    }
}
impl PartialEq for EntryHolder {
    fn eq(&self, other: &Self) -> bool {
        self.0.key().eq(other.0.key())
    }
}
impl Eq for EntryHolder {}

impl Borrow<EntryKey> for EntryHolder {
    fn borrow(&self) -> &EntryKey {
        self.0.key()
    }
}

impl From<Arc<Entry>> for EntryHolder {
    fn from(value: Arc<Entry>) -> Self {
        Self(value)
    }
}

impl Drop for EntryHolder {
    fn drop(&mut self) {
        self.0.shutdown();
    }
}
