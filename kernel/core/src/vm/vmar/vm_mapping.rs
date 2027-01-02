// SPDX-License-Identifier: MPL-2.0

use alloc::{borrow::Cow, format};
use core::{
    cmp::{max, min},
    fmt::{Debug, Formatter, Result as FmtResult},
    num::NonZeroUsize,
    ops::Range,
};

use align_ext::AlignExt;
use aster_util::printer::VmPrinter;
use ostd::{
    io::IoMem,
    mm::{
        CachePolicy, FrameAllocOptions, HasSize, PageFlags, PageProperty, UFrame, VmSpace,
        tlb::TlbFlushOp, vm_space::VmQueriedItem,
    },
    task::disable_preempt,
};

use super::{
    MmapMode, PageFaultInfo, Rmap, RssType, Vmar, interval_set::Interval, util::is_intersected,
    vmar_impls::RssDelta,
};
use crate::{
    fs::{
        file::{FileLike, Mappable, MappedObject},
        vfs::{inode::Inode, path::PathResolver},
    },
    prelude::*,
    process::LockedHeap,
    util,
    vm::{
        page_cache::{CachePage, CachePageExt, Vmo, VmoCommitError, VmoHandle, VmoMapMode},
        perms::VmPerms,
    },
};

/// A memory mapping for a range of virtual addresses in a [`Vmar`].
///
/// A `VmMapping` can be bound with a [`VmoHandle`] which can provide physical pages
/// for the mapping. Such mappings are called VMO-backed mappings. Generally, a
/// VMO-backed mapping is a file-backed mapping. There are also some exceptions
/// where the pages that need to be mapped are not in a file, but the mappings
/// are still considered as VMO-backed, e.g.,
///  - Mappings to the vDSO data.
///  - Shared anonymous mappings, where the mapped pages need to be retained and
///    shared with other processes.
///
/// Otherwise, the mapping may not be backed by a VMO, in which case it will be
/// private and anonymous. Such mappings will map to newly allocated, zeroed
/// physical pages.
///
/// This type controls the actual mapping in the [`VmSpace`]. It is a linear
/// type and cannot be [`Drop`]. To remove a mapping, use [`Self::unmap`].
///
/// [`Vmar`]: crate::vm::vmar::Vmar
pub(crate) struct VmMapping {
    /// The size of mapping, in bytes. The map size can even be larger than the
    /// size of VMO. Those pages outside VMO range cannot be read or write.
    ///
    /// Zero sized mapping is not allowed. So this field is always non-zero.
    map_size: NonZeroUsize,
    /// The base address relative to the VMAR where the VMO is mapped.
    map_to_addr: Vaddr,
    /// The mapped memory object. This field specifies what type of memory is
    /// mapped and provides access to the underlying memory object (VMO, device
    /// memory, or anonymous memory).
    ///
    /// The start of the virtual address maps to the start of the range
    /// specified in the mapped object.
    mapped_mem: MappedMemory,
    /// The file that backs the mapping.
    ///
    /// If the mapping is VMO-backed, the `mapped_mem` field should be the page
    /// cache of the inode referenced by the file's path.
    file: Option<Arc<dyn FileLike>>,
    /// The sharing mode of the mapping.
    ///
    /// The updates to a shared mapping are visible among processes, or carried
    /// through to the underlying file for file-backed shared mappings.
    map_mode: MmapMode,
    /// Whether the mapping needs to handle surrounding pages when handling
    /// page fault.
    handle_page_faults_around: bool,
    /// The permissions of pages in the mapping.
    ///
    /// All pages within the same `VmMapping` have the same permissions.
    perms: VmPerms,
}

impl Debug for VmMapping {
    fn fmt(&self, f: &mut Formatter<'_>) -> FmtResult {
        f.debug_struct("VmMapping")
            .field("map_size", &self.map_size)
            .field("map_to_addr", &self.map_to_addr)
            .field("mapped_mem", &self.mapped_mem)
            .field("file", &self.file.as_ref().map(|file| file.path()))
            .field("map_mode", &self.map_mode)
            .field("handle_page_faults_around", &self.handle_page_faults_around)
            .field("perms", &self.perms)
            .finish()
    }
}

impl Interval<Vaddr> for VmMapping {
    fn range(&self) -> Range<Vaddr> {
        self.map_to_addr..self.map_to_addr + self.map_size.get()
    }
}

/***************************** Basic methods *********************************/

impl VmMapping {
    pub(super) fn new(
        map_size: NonZeroUsize,
        map_to_addr: Vaddr,
        mapped_mem: MappedMemory,
        file: Option<Arc<dyn FileLike>>,
        map_mode: MmapMode,
        handle_page_faults_around: bool,
        perms: VmPerms,
    ) -> Self {
        Self {
            map_size,
            map_to_addr,
            mapped_mem,
            file,
            map_mode,
            handle_page_faults_around,
            perms,
        }
    }

    pub(super) fn new_fork(&self) -> VmMapping {
        VmMapping {
            mapped_mem: self.mapped_mem.dup(),
            file: self.file.clone(),
            ..*self
        }
    }

    pub(super) fn clone_for_remap_at(&self, va: Vaddr) -> VmMapping {
        let mut vm_mapping = self.new_fork();
        vm_mapping.map_to_addr = va;
        vm_mapping
    }

    pub(super) fn clone_range_for_remap_at(&self, range: Range<Vaddr>, va: Vaddr) -> VmMapping {
        let offset_in_mapping = range.start - self.map_to_addr;
        VmMapping {
            map_size: NonZeroUsize::new(range.end - range.start).unwrap(),
            map_to_addr: va,
            mapped_mem: self.mapped_mem.dup_at_offset(offset_in_mapping),
            file: self.file.clone(),
            ..*self
        }
    }

    /// Returns the mapping's start address.
    pub(crate) fn map_to_addr(&self) -> Vaddr {
        self.map_to_addr
    }

    /// Returns the mapping's end address.
    pub(crate) fn map_end(&self) -> Vaddr {
        self.map_to_addr + self.map_size.get()
    }

    /// Returns the mapping's size.
    pub(crate) fn map_size(&self) -> usize {
        self.map_size.get()
    }

    /// Returns the sharing mode recorded in reverse mappings.
    pub(super) fn map_mode(&self) -> MmapMode {
        self.map_mode
    }

    /// Returns the permissions of pages in the mapping.
    pub(crate) fn perms(&self) -> VmPerms {
        self.perms
    }

    /// Returns the inode of the file that backs the mapping.
    pub(crate) fn inode(&self) -> Option<&Arc<dyn Inode>> {
        self.file.as_ref().map(|file| file.path().inode())
    }

    /// Returns the original file description that backs the mapping, if any.
    pub(crate) fn file(&self) -> Option<&Arc<dyn FileLike>> {
        self.file.as_ref()
    }

    /// Returns whether this mapping is shared.
    pub(crate) fn is_shared(&self) -> bool {
        self.map_mode.is_shared()
    }

    /// Returns a reference to the VMO if this mapping is VMO-backed.
    pub(super) fn vmo(&self) -> Option<&MappedVmo> {
        match &self.mapped_mem {
            MappedMemory::Vmo(vmo) => Some(vmo),
            _ => None,
        }
    }

    /// Returns a reference to the VMO for reverse mappings.
    ///
    /// This method will return `Some(_)` if this mapping is VMO-backed.
    pub(super) fn vmo_for_rmap(&self) -> Option<&VmoHandle> {
        self.vmo().map(|vmo| vmo.vmo())
    }

    /// Locks reverse mappings of [`Self::vmo_for_rmap`].
    pub(super) fn lock_rmap(&self) -> Option<MutexGuard<'_, Rmap>> {
        self.vmo_for_rmap().map(|vmo| vmo.rmap().lock())
    }

    /// Returns the mapping's RSS type.
    pub(crate) fn rss_type(&self) -> RssType {
        match &self.mapped_mem {
            MappedMemory::Anonymous => RssType::Anon,
            MappedMemory::Vmo(_) => RssType::File,
            MappedMemory::Device(_) => MapHandle::DEVICE_RSS_TYPE,
        }
    }

    /// Returns the shared futex backing identity for the address if available.
    pub(crate) fn futex_backing(&self, addr: Vaddr) -> Result<Option<(Weak<Vmo>, usize)>> {
        if !self.map_mode.is_shared() {
            return Ok(None);
        }

        let mapped_vmo = match &self.mapped_mem {
            MappedMemory::Vmo(mapped_vmo) => mapped_vmo,
            MappedMemory::Anonymous => return Ok(None),
            MappedMemory::Device(_) => {
                return Err(errno!(
                    EFAULT,
                    "shared futexes on device mappings are not supported"
                ));
            }
        };

        let offset = mapped_vmo.offset() + (addr - self.map_to_addr);

        Ok(Some((mapped_vmo.vmo().clone_weak(), offset)))
    }

    /// Returns whether this mapping can be expanded.
    ///
    /// Device mappings cannot be expanded as they represent fixed-size MMIO
    /// regions.
    pub(super) fn can_expand(&self) -> bool {
        !matches!(self.mapped_mem, MappedMemory::Device(_))
    }

    /// Prints the mapping information in the format of `/proc/[pid]/maps`.
    ///
    /// Reference: <https://elixir.bootlin.com/linux/v6.16.5/source/fs/proc/task_mmu.c#L304-L359>
    pub(crate) fn print_to_maps(
        &self,
        printer: &mut VmPrinter,
        parent_vmar: &Vmar,
        parent_heap_guard: &LockedHeap,
        path_resolver: &PathResolver,
    ) -> Result<()> {
        let start = self.map_to_addr;
        let end = self.map_end();
        let read_char = if self.perms.contains(VmPerms::READ) {
            'r'
        } else {
            '-'
        };
        let write_char = if self.perms.contains(VmPerms::WRITE) {
            'w'
        } else {
            '-'
        };
        let exec_char = if self.perms.contains(VmPerms::EXEC) {
            'x'
        } else {
            '-'
        };
        let shared_char = if self.map_mode.is_shared() { 's' } else { 'p' };
        let offset = self.vmo().map(|vmo| vmo.offset).unwrap_or(0);
        let (dev_major, dev_minor) = self
            .inode()
            .and_then(|inode| {
                let metadata = inode.metadata().ok()?;
                Some(device_id::decode_device_numbers(
                    metadata.container_dev_id.as_encoded_u64(),
                ))
            })
            .unwrap_or((0, 0));
        let ino = self.inode().map(|inode| inode.ino()).unwrap_or(0);

        let line = format!(
            "{:x}-{:x} {}{}{}{} {:08x} {:02x}:{:02x} {} ",
            start,
            end,
            read_char,
            write_char,
            exec_char,
            shared_char,
            offset,
            dev_major,
            dev_minor,
            ino,
        );

        let name = || {
            let process_vm = parent_vmar.process_vm();
            let user_stack_top = process_vm.init_stack().user_stack_top();
            if self.map_to_addr <= user_stack_top && self.map_end() > user_stack_top {
                return Some(Cow::Borrowed("[stack]"));
            }

            let heap_range = parent_heap_guard.heap_range();
            if self.map_to_addr >= heap_range.start && self.map_end() <= heap_range.end {
                return Some(Cow::Borrowed("[heap]"));
            }

            #[cfg(not(target_arch = "loongarch64"))]
            if let Some(vmo) = self.vmo() {
                use crate::vdso::{VDSO_VMO_LAYOUT, vdso_vmo};

                if let Some(vdso_vmo) = vdso_vmo()
                    && vmo.vmo() == &vdso_vmo
                {
                    let offset = vmo.offset();
                    if offset == VDSO_VMO_LAYOUT.data_segment_offset {
                        return Some(Cow::Borrowed("[vvar]"));
                    } else if offset == VDSO_VMO_LAYOUT.text_segment_offset {
                        return Some(Cow::Borrowed("[vdso]"));
                    }
                }
            }

            if let Some(file) = &self.file {
                return Some(Cow::Owned(
                    path_resolver.make_abs_path(file.path()).into_string(),
                ));
            }

            // Reference: <https://github.com/google/gvisor/blob/38123b53da96ff6983fcc103dfe2a9cc4e0d80c8/test/syscalls/linux/proc.cc#L1158-L1172>
            if matches!(&self.mapped_mem, MappedMemory::Vmo(_)) && self.map_mode.is_shared() {
                return Some(Cow::Borrowed("/dev/zero (deleted)"));
            }

            // Common anonymous mappings do not have names.
            None
        };

        let name = name();

        if let Some(name) = name {
            writeln!(printer, "{:<72} {}", line, name)?;
        } else {
            writeln!(printer, "{}", line)?;
        }

        Ok(())
    }

    /// Returns whether this mapping is a COW mapping.
    ///
    /// Reference: <https://elixir.bootlin.com/linux/v6.16.5/source/include/linux/mm.h#L1470-L1473>
    fn is_cow(&self) -> bool {
        !self.map_mode.is_shared() && self.perms.contains(VmPerms::MAY_WRITE)
    }
}

/****************************** Page faults **********************************/

impl VmMapping {
    /// Handles a page fault.
    pub(super) fn handle_page_fault(
        &self,
        vm_space: &VmSpace,
        page_fault_info: &PageFaultInfo,
        rss_delta: &mut RssDelta,
    ) -> Result<()> {
        self.check_perms_for_page_fault(page_fault_info)?;

        let page_aligned_addr = page_fault_info.address.align_down(PAGE_SIZE);
        let is_write = page_fault_info.required_perms.contains(VmPerms::WRITE);

        self.readahead_on_fault(vm_space, page_aligned_addr)?;

        if !is_write
            && matches!(&self.mapped_mem, MappedMemory::Vmo(_))
            && self.handle_page_faults_around
        {
            return self.handle_page_faults_around(
                vm_space,
                page_aligned_addr,
                page_fault_info.required_perms,
                rss_delta,
            );
        } else if let MappedMemory::Device(ref mapped_obj) = self.mapped_mem {
            let handle = MapHandle {
                vm_mapping: self,
                vm_space,
                rss_delta,
            };

            let res = mapped_obj.handle_page_fault(page_aligned_addr - self.map_to_addr(), handle);

            return res;
        }

        self.handle_single_page_fault(
            vm_space,
            page_aligned_addr,
            page_fault_info.required_perms,
            rss_delta,
        )
    }

    fn readahead_on_fault(&self, vm_space: &VmSpace, page_aligned_addr: Vaddr) -> Result<()> {
        let Some(vmo) = self.vmo() else {
            return Ok(());
        };
        let Some(readahead) = self.file.as_ref().and_then(|file| file.readahead()) else {
            return Ok(());
        };

        let is_mapped = {
            let preempt_guard = disable_preempt();
            let mut cursor = vm_space.cursor(
                &preempt_guard,
                &(page_aligned_addr..page_aligned_addr + PAGE_SIZE),
            )?;
            cursor.query().unwrap().1.is_some()
        };
        if is_mapped {
            return Ok(());
        }

        let page_offset = page_aligned_addr - self.map_to_addr;
        let page_idx = (vmo.offset() + page_offset) / PAGE_SIZE;
        readahead.on_fault(vmo.vmo(), page_idx);
        Ok(())
    }

    fn check_perms_for_page_fault(&self, page_fault_info: &PageFaultInfo) -> Result<()> {
        debug!(
            "self.perms {:?}, page_fault_info.required_perms {:?}, self.range {:?}",
            self.perms,
            page_fault_info.required_perms,
            self.range()
        );

        let mut perms = self.perms;

        // Reference: <https://elixir.bootlin.com/linux/v6.16.5/source/mm/gup.c#L1282-L1311>
        if page_fault_info.is_forced() {
            if perms.contains(VmPerms::MAY_READ) {
                perms.insert(VmPerms::READ);
            }
            if self.is_cow() {
                perms.insert(VmPerms::WRITE);
            }
        }

        if !perms.contains(page_fault_info.required_perms) {
            return Err(errno!(
                EACCES,
                "the mapping does not have the required permissions"
            ));
        }

        Ok(())
    }

    fn handle_single_page_fault(
        &self,
        vm_space: &VmSpace,
        page_aligned_addr: Vaddr,
        required_perms: VmPerms,
        rss_delta: &mut RssDelta,
    ) -> Result<()> {
        let is_write = required_perms.contains(VmPerms::WRITE);
        let prepare_inode = if self.map_mode.is_shared() && is_write {
            self.inode()
                .filter(|inode| inode.needs_shared_write_preparation())
        } else {
            None
        };

        // Request `SharedRead` to avoid dirtying a clean page before the inode
        // prepares it. An already dirty page still grants SharedWrite.
        let vmo_mode = if prepare_inode.is_some() {
            VmoMapMode::SharedRead
        } else {
            self.vmo_map_mode_from_is_write(is_write)
        };

        let prepare_page_fn = || self.prepare_page(page_aligned_addr, is_write, vmo_mode);

        // Both operations can sleep. Run each without the page-table lock
        // and retry the lookup under the lock. After I/O, only a page that
        // is still clean needs the inode's help with a shared write.
        let handle_pending_fn = |err| match err {
            FaultError::NeedIo { index } => self.vmo().unwrap().commit_on(index, vmo_mode),
            FaultError::NeedPrepare(page) => prepare_inode
                .expect("shared write preparation requires an inode")
                .prepare_shared_write(&page),
            FaultError::Err(err) => Err(err),
        };

        'retry: loop {
            let preempt_guard = disable_preempt();
            let mut cursor = vm_space.cursor_mut(
                &preempt_guard,
                &(page_aligned_addr..page_aligned_addr + PAGE_SIZE),
            )?;

            let (va, item) = cursor.query().unwrap();
            match item {
                Some(VmQueriedItem::MappedRam { frame, mut prop }) => {
                    if VmPerms::from(prop.flags).contains(required_perms) {
                        // The page fault is already handled maybe by other threads.
                        // Just flush the TLB and return.
                        TlbFlushOp::for_range(va).perform_on_current();
                        return Ok(());
                    }
                    if !is_write {
                        // Forced reads (e.g., via `ptrace`) can reach here on unreadable pages
                        // (e.g., `PROT_NONE`). The page is present, which is all they need.
                        return Ok(());
                    }

                    // For shared mappings, ensure that the VMO allows the page to be written.
                    if self.map_mode.is_shared()
                        && self.vmo().is_some()
                        && let Err(err) = prepare_page_fn()
                    {
                        drop(cursor);
                        drop(preempt_guard);
                        handle_pending_fn(err)?;
                        continue 'retry;
                    }

                    // If the forked child or parent immediately unmaps the page after
                    // the fork without accessing it, we are the only reference to the
                    // frame. We can directly map the frame as writable without copying.
                    let only_reference = frame.reference_count() == 1;

                    // Forced writes (e.g., via `ptrace`) can reach here on non-writable mappings.
                    // They break COW but must not make the page writable to the user.
                    //
                    // Reference: <https://elixir.bootlin.com/linux/v6.16.5/source/mm/memory.c#L3625>
                    let mut new_flags = PageFlags::ACCESSED | PageFlags::DIRTY;
                    if self.perms.contains(VmPerms::WRITE) {
                        new_flags |= PageFlags::W;
                    }

                    if self.map_mode.is_shared() || only_reference {
                        cursor.protect_next(PAGE_SIZE, |flags, _cache| {
                            *flags |= new_flags;
                        });
                        cursor.flusher().issue_tlb_flush(TlbFlushOp::for_range(va));
                        cursor.flusher().dispatch_tlb_flush();
                    } else {
                        // Perform COW if it is a write access to a private mapping.
                        let new_frame = util::duplicate_frame(&frame)?;
                        prop.flags |= new_flags;
                        cursor.unmap(PAGE_SIZE);
                        cursor.jump(va.start).unwrap();
                        cursor.map(new_frame, prop);
                        // FIXME: Linux re-classifies the page from `File` to `Anon` in RSS,
                        // when a COW on a file-backed mapping happens.
                        // We currently do not support this re-classification,
                        // since it will introduce some complexity when unmapping this page.
                    }
                    cursor.flusher().sync_tlb_flush();
                }
                Some(VmQueriedItem::MappedIoMem { .. }) => {
                    // The page of I/O memory is populated when the memory
                    // mapping is created.
                    return Err(errno!(
                        EFAULT,
                        "device memory page faults cannot be resolved"
                    ));
                }
                None => {
                    // Map a new frame to the page fault address.
                    let (frame, is_readonly) = match prepare_page_fn() {
                        Ok((frame, is_readonly)) => (frame, is_readonly),
                        Err(err) => {
                            drop(cursor);
                            drop(preempt_guard);
                            handle_pending_fn(err)?;
                            continue 'retry;
                        }
                    };

                    let vm_perms = {
                        let mut perms = self.perms;
                        if is_readonly {
                            // COW pages are forced to be read-only.
                            perms -= VmPerms::WRITE;
                        }
                        perms
                    };

                    let mut page_flags = vm_perms.into();
                    page_flags |= PageFlags::ACCESSED;
                    if is_write {
                        page_flags |= PageFlags::DIRTY;
                    }
                    let map_prop = PageProperty::new_user(page_flags, CachePolicy::Writeback);

                    cursor.map(frame, map_prop);
                    rss_delta.add(self.rss_type(), 1);
                }
            }
            break 'retry;
        }

        Ok(())
    }

    fn prepare_page(
        &self,
        page_aligned_addr: Vaddr,
        is_write: bool,
        vmo_mode: VmoMapMode,
    ) -> Result<(UFrame, bool), FaultError> {
        let mut is_readonly = false;

        let vmo = match &self.mapped_mem {
            MappedMemory::Vmo(vmo) => vmo,
            MappedMemory::Anonymous => {
                // Anonymous mapping. Allocate a new frame.
                return Ok((FrameAllocOptions::new().alloc_frame()?.into(), is_readonly));
            }
            MappedMemory::Device(_) => {
                // Device memory is populated when the memory mapping is created.
                return Err(FaultError::Err(errno!(
                    EFAULT,
                    "device memory page faults cannot be resolved",
                )));
            }
        };

        let page_offset = page_aligned_addr - self.map_to_addr;
        if !self.map_mode.is_shared() && page_offset >= vmo.valid_size() {
            // The page index is outside the VMO. This is only allowed in private mapping.
            return Ok((FrameAllocOptions::new().alloc_frame()?.into(), is_readonly));
        }

        let (page, mode) = match vmo.get_committed_frame(page_offset, vmo_mode) {
            Ok(result) => result,
            Err(VmoCommitError::NeedIo { index }) => return Err(FaultError::NeedIo { index }),
            Err(VmoCommitError::Err(err)) => return Err(FaultError::Err(err)),
        };
        if self.map_mode.is_shared() && is_write && mode != VmoMapMode::SharedWrite {
            return Err(FaultError::NeedPrepare(page));
        }

        if !self.map_mode.is_shared() && is_write {
            // Write access to private VMO-backed mapping. Performs COW directly.
            Ok((util::duplicate_frame(&page)?, is_readonly))
        } else {
            // Operations to shared mapping or read access to private VMO-backed mapping.
            // If read access to private VMO-backed mapping triggers a page fault,
            // the map should be readonly. If user next tries to write to the frame,
            // another page fault will be triggered which will performs a COW (Copy-On-Write).
            is_readonly = !self.map_mode.is_shared() || mode != VmoMapMode::SharedWrite;
            Ok((page.into(), is_readonly))
        }
    }

    fn vmo_map_mode_from_is_write(&self, is_write: bool) -> VmoMapMode {
        if !self.map_mode.is_shared() {
            VmoMapMode::Private
        } else if !is_write {
            VmoMapMode::SharedRead
        } else {
            VmoMapMode::SharedWrite
        }
    }

    /// Handles a page fault and maps additional surrounding pages.
    ///
    /// This function does not guarantee that all surrounding pages are mapped successfully.
    /// When this function returns `Ok`, it indicates that at least the current faulting page
    /// has been mapped successfully.
    fn handle_page_faults_around(
        &self,
        vm_space: &VmSpace,
        page_aligned_addr: Vaddr,
        required_perms: VmPerms,
        rss_delta: &mut RssDelta,
    ) -> Result<()> {
        const SURROUNDING_PAGE_NUM: usize = 16;
        const SURROUNDING_PAGE_ADDR_MASK: usize = !(SURROUNDING_PAGE_NUM * PAGE_SIZE - 1);

        let vmo = self.vmo().unwrap();
        let around_page_addr = page_aligned_addr & SURROUNDING_PAGE_ADDR_MASK;
        let size = min(vmo.valid_size(), self.map_size.get());
        let start_addr = max(around_page_addr, self.map_to_addr);
        let end_addr = min(
            start_addr + SURROUNDING_PAGE_NUM * PAGE_SIZE,
            self.map_to_addr + size,
        );

        // The page fault address falls outside the VMO bounds.
        // Only a single page fault is handled in this situation.
        if end_addr <= page_aligned_addr {
            return self.handle_single_page_fault(
                vm_space,
                page_aligned_addr,
                required_perms,
                rss_delta,
            );
        }

        let vm_perms = self.perms - VmPerms::WRITE;
        let mode = if !self.map_mode.is_shared() {
            VmoMapMode::Private
        } else {
            VmoMapMode::SharedRead
        };

        let preempt_guard = disable_preempt();
        let mut cursor = vm_space.cursor_mut(&preempt_guard, &(start_addr..end_addr))?;

        // We regard all the surrounding pages as accessed, no matter
        // if it is really so. Then the hardware won't bother to update
        // the accessed bit of the page table on following accesses.
        let page_flags = PageFlags::from(vm_perms) | PageFlags::ACCESSED;
        let page_prop = PageProperty::new_user(page_flags, CachePolicy::Writeback);
        let operate_fn =
            |commit_fn: &mut dyn FnMut() -> Result<(usize, CachePage), VmoCommitError>| {
                if cursor.query().unwrap().1.is_none()
                    && let Ok((_, page)) = commit_fn()
                    && (cursor.virt_addr() == page_aligned_addr || !page.has_readahead_marker())
                {
                    cursor.map(page.into(), page_prop);
                    rss_delta.add(self.rss_type(), 1);
                    return Ok(());
                }
                let next_addr = cursor.virt_addr() + PAGE_SIZE;
                if next_addr < end_addr {
                    let _ = cursor.jump(next_addr);
                }
                Ok(())
            };

        let start_offset = start_addr - self.map_to_addr;
        let end_offset = end_addr - self.map_to_addr;

        // Readahead may have already submitted backend reads for these pages.
        // Ignore speculative commit failures here and retry the faulting page
        // through the demand path below.
        let _ = vmo.try_operate_on_range(&(start_offset..end_offset), operate_fn, mode);

        cursor.jump(page_aligned_addr)?;
        if cursor.query().unwrap().1.is_some() {
            return Ok(());
        }

        drop(cursor);
        drop(preempt_guard);
        self.handle_single_page_fault(vm_space, page_aligned_addr, required_perms, rss_delta)
    }
}

/**************************** Transformations ********************************/

impl VmMapping {
    /// Enlarges the mapping by `extra_size` bytes to the high end.
    pub(crate) fn enlarge(self, extra_size: usize) -> Self {
        Self {
            map_size: NonZeroUsize::new(self.map_size.get() + extra_size).unwrap(),
            ..self
        }
    }

    /// Splits the mapping at the specified address.
    ///
    /// The address must be within the mapping and page-aligned. The address
    /// must not be either the start or the end of the mapping.
    pub(crate) fn split(self, at: Vaddr) -> (Self, Self) {
        debug_assert!(self.map_to_addr < at && at < self.map_end());
        debug_assert!(at.is_multiple_of(PAGE_SIZE));

        let left_size = at - self.map_to_addr;
        let right_size = self.map_size.get() - left_size;

        let r_mapped_mem = self.mapped_mem.dup_at_offset(left_size);
        let l_mapped_mem = self.mapped_mem;

        let left = Self {
            map_size: NonZeroUsize::new(left_size).unwrap(),
            map_to_addr: self.map_to_addr,
            mapped_mem: l_mapped_mem,
            file: self.file.clone(),
            ..self
        };
        let right = Self {
            map_size: NonZeroUsize::new(right_size).unwrap(),
            map_to_addr: at,
            mapped_mem: r_mapped_mem,
            ..self
        };

        (left, right)
    }

    /// Splits the mapping at the specified address.
    ///
    /// There are four conditions:
    /// 1. |-outside `range`-| + |------------within `range`------------|
    /// 2. |------------within `range`------------| + |-outside `range`-|
    /// 3. |-outside `range`-| + |-within `range`-| + |-outside `range`-|
    /// 4. |----------------------within `range` -----------------------|
    ///
    /// Returns (left outside, within, right outside) if successful.
    ///
    /// # Panics
    ///
    /// Panics if the mapping does not contain the range, or if the start or
    /// end of the range is not page-aligned.
    pub(crate) fn split_range(self, range: &Range<Vaddr>) -> (Option<Self>, Self, Option<Self>) {
        let mapping_range = self.range();
        if range.start <= mapping_range.start && mapping_range.end <= range.end {
            // Condition 4.
            (None, self, None)
        } else if mapping_range.start < range.start {
            let (left, within) = self.split(range.start);
            if range.end < mapping_range.end {
                // Condition 3.
                let (within, right) = within.split(range.end);
                (Some(left), within, Some(right))
            } else {
                // Condition 1.
                (Some(left), within, None)
            }
        } else if mapping_range.contains(&range.end) {
            // Condition 2.
            let (within, right) = self.split(range.end);
            (None, within, Some(right))
        } else {
            panic!("The mapping does not contain the splitting range");
        }
    }

    /// Attempts to merge `self` with the given `vm_mapping` if they are
    /// adjacent and compatible.
    ///
    /// Two mappings are considered *adjacent* if the end address of `self`
    /// equals to the start address of `vm_mapping`, or vice versa.
    ///
    /// Two mappings are considered *compatible* if all of the following
    /// conditions are met:
    /// - They have the same access permissions.
    /// - They are both anonymous or share the same backing file.
    /// - Their file offsets are contiguous if file-backed.
    /// - Other attributes (e.g., shared/private flags, whether need to handle
    ///   page faults around, etc.) must also match.
    ///
    /// This method returns:
    /// - the merged mapping along with the address of the mapping
    ///   to be removed if successful.
    /// - the original `self` and a `None` otherwise.
    pub(crate) fn try_merge_with(self, vm_mapping: &VmMapping) -> (Self, Option<Vaddr>) {
        debug_assert!(!is_intersected(&self.range(), &vm_mapping.range()));

        let (left, right) = if self.map_to_addr < vm_mapping.map_to_addr {
            (&self, vm_mapping)
        } else {
            (vm_mapping, &self)
        };

        if let Some(merged) = try_merge(left, right) {
            (merged, Some(vm_mapping.map_to_addr))
        } else {
            (self, None)
        }
    }
}

/************************** VM Space operations ******************************/

impl VmMapping {
    /// Unmaps the mapping from the VM space.
    ///
    /// Returns the number of unmapped pages.
    pub(super) fn unmap(&self, vm_space: &VmSpace) -> usize {
        let preempt_guard = disable_preempt();
        let range = self.range();
        let mut cursor = vm_space.cursor_mut(&preempt_guard, &range).unwrap();

        let num_unmapped = cursor.unmap(range.len());
        cursor.flusher().dispatch_tlb_flush();
        cursor.flusher().sync_tlb_flush();

        num_unmapped
    }

    /// Change the perms of the mapping.
    pub(super) fn protect(self, vm_space: &VmSpace, perms: VmPerms) -> Self {
        // For device mappings, they're shared as we have checked that when
        // creating the mapping. Additionally, we need to keep the page flags
        // in sync with the mapping to avoid handling a write page fault on a
        // read-only page, which is not yet supported.
        //
        // Otherwise, we should never convert a page to a writable page:
        //  - For private mappings, we may need to perform Copy-On-Write (COW)
        //    before doing so.
        //  - For shared mappings, the page may need to be marked as a dirty
        //    page in the page cache.
        let new_flags = if matches!(self.mapped_mem, MappedMemory::Device(_)) {
            PageFlags::from(perms)
        } else {
            PageFlags::from(perms) - PageFlags::W
        };

        let preempt_guard = disable_preempt();
        let range = self.range();
        let mut cursor = vm_space.cursor_mut(&preempt_guard, &range).unwrap();

        let op = |flags: &mut PageFlags, _cache: &mut CachePolicy| *flags = new_flags;
        while cursor.virt_addr() < range.end {
            if let Some(va) = cursor.protect_next(range.end - cursor.virt_addr(), op) {
                cursor.flusher().issue_tlb_flush(TlbFlushOp::for_range(va));
            } else {
                break;
            }
        }
        cursor.flusher().dispatch_tlb_flush();
        cursor.flusher().sync_tlb_flush();

        Self { perms, ..self }
    }
}

/// Memory mapped by a [`VmMapping`].
#[derive(Debug)]
pub(super) enum MappedMemory {
    /// Anonymous memory.
    ///
    /// These pages are not associated with any files. On-demand population is possible by enabling
    /// page fault handlers to allocate zeroed pages.
    Anonymous,
    /// Memory in a [`Vmo`].
    ///
    /// These pages are associated with regular files that are backed by the page cache. On-demand
    /// population is possible by enabling page fault handlers to allocate pages and read the page
    /// content from the disk.
    Vmo(MappedVmo),
    /// Device memory.
    ///
    /// These pages are associated with special files (typically device memory). They are populated
    /// when the memory mapping is created via mmap, instead of occurring at page faults.
    Device(Box<dyn MappedObject>),
}

impl MappedMemory {
    /// Duplicates the mapped memory capability.
    pub(super) fn dup(&self) -> Self {
        match self {
            MappedMemory::Anonymous => MappedMemory::Anonymous,
            MappedMemory::Vmo(v) => MappedMemory::Vmo(v.dup()),
            MappedMemory::Device(o) => MappedMemory::Device(o.dup()),
        }
    }

    /// Duplicates the mapped memory capability for a sub-range.
    ///
    /// The `offset` is relative to the start of the mapping, and must be
    /// page-aligned.
    fn dup_at_offset(&self, offset: usize) -> Self {
        debug_assert!(offset.is_multiple_of(PAGE_SIZE));

        match self {
            MappedMemory::Anonymous => MappedMemory::Anonymous,
            MappedMemory::Vmo(vmo) => {
                let new_offset = offset + vmo.offset();
                MappedMemory::Vmo(vmo.dup_at_offset(new_offset))
            }
            MappedMemory::Device(mapped_obj) => {
                MappedMemory::Device(mapped_obj.dup_at_offset(offset))
            }
        }
    }
}

/// A wrapper that represents a mapped [`VmoHandle`] and provide required functionalities
/// that need to be provided to mappings from the VMO.
#[derive(Debug)]
pub(super) struct MappedVmo {
    vmo: VmoHandle,
    /// Represents the mapped offset in the VMO for the mapping.
    offset: usize,
    /// Whether the VMO's writable mappings need to be tracked, and the
    /// mapping is writable to the VMO.
    is_writable_tracked: bool,
}

impl MappedVmo {
    /// Creates a `MappedVmo` used for the mapping.
    pub(super) fn new(vmo: VmoHandle, offset: usize, is_writable_tracked: bool) -> Result<Self> {
        if is_writable_tracked {
            vmo.writable_mapping_status().map()?;
        }

        Ok(Self {
            vmo,
            offset,
            is_writable_tracked,
        })
    }

    /// Returns the **valid** size of the `MappedVmo`.
    ///
    /// The **valid** size of a `MappedVmo` is the size of its accessible range
    /// that actually falls within the bounds of the underlying VMO.
    fn valid_size(&self) -> usize {
        let vmo_size = self.vmo.size();
        (self.offset..vmo_size).len()
    }

    /// Gets the committed frame at the input offset in the mapped VMO.
    ///
    /// If the VMO has not committed a frame at this index, it will commit
    /// one first and return it. If the commit operation needs to perform I/O,
    /// it will return a [`VmoCommitError::NeedIo`].
    fn get_committed_frame(
        &self,
        page_offset: usize,
        map_mode: VmoMapMode,
    ) -> Result<(CachePage, VmoMapMode), VmoCommitError> {
        debug_assert!(page_offset.is_multiple_of(PAGE_SIZE));
        self.vmo
            .try_commit_page(self.offset + page_offset, map_mode)
    }

    /// Commits a page at a specific page index.
    ///
    /// This method may involve I/O operations if the VMO needs to fetch
    /// a page from the underlying page cache.
    fn commit_on(&self, page_idx: usize, map_mode: VmoMapMode) -> Result<()> {
        self.vmo.commit_on(page_idx, map_mode)
    }

    /// Traverses the indices within a specified range of a VMO sequentially.
    ///
    /// For each index position, you have the option to commit the page as well as
    /// perform other operations.
    ///
    /// Once a commit operation needs to perform I/O, it will return a
    /// [`VmoCommitError::NeedIo`].
    fn try_operate_on_range<F>(
        &self,
        range: &Range<usize>,
        operate: F,
        map_mode: VmoMapMode,
    ) -> Result<(), VmoCommitError>
    where
        F: FnMut(
            &mut dyn FnMut() -> Result<(usize, CachePage), VmoCommitError>,
        ) -> Result<(), VmoCommitError>,
    {
        let range = self.offset + range.start..self.offset + range.end;
        self.vmo.try_operate_on_range(&range, operate, map_mode)
    }

    /// Gets a reference to the underlying VMO.
    pub(crate) fn vmo(&self) -> &VmoHandle {
        &self.vmo
    }

    /// Gets the offset for the mappings.
    pub(crate) fn offset(&self) -> usize {
        self.offset
    }

    /// Duplicates the capability.
    pub(crate) fn dup(&self) -> Self {
        self.dup_at_offset(self.offset)
    }

    /// Duplicates the capability at a specific offset.
    fn dup_at_offset(&self, offset: usize) -> Self {
        if self.is_writable_tracked {
            self.vmo.writable_mapping_status().increment();
        }

        Self {
            vmo: self.vmo.clone_handle(),
            offset,
            is_writable_tracked: self.is_writable_tracked,
        }
    }
}

impl Drop for MappedVmo {
    fn drop(&mut self) {
        if self.is_writable_tracked {
            self.vmo.writable_mapping_status().decrement();
        }
    }
}

/// An error or pending operation encountered while preparing a page.
enum FaultError {
    Err(Error),
    NeedIo { index: usize },
    NeedPrepare(CachePage),
}

impl From<Error> for FaultError {
    fn from(err: Error) -> Self {
        Self::Err(err)
    }
}

impl From<ostd::Error> for FaultError {
    #[track_caller]
    fn from(err: ostd::Error) -> Self {
        Self::Err(err.into())
    }
}

/// Attempts to merge two [`VmMapping`]s into a single mapping if they are
/// adjacent and compatible.
///
/// - Returns the merged [`VmMapping`] if successful. The caller should
///   remove the original mappings before inserting the merged mapping
///   into the [`Vmar`].
/// - Returns `None` otherwise.
///
/// [`Vmar`]: crate::vm::vmar::Vmar
fn try_merge(left: &VmMapping, right: &VmMapping) -> Option<VmMapping> {
    let is_adjacent = left.map_end() == right.map_to_addr();
    let is_type_equal = left.map_mode == right.map_mode
        && left.handle_page_faults_around == right.handle_page_faults_around
        && left.perms == right.perms
        && match (&left.file, &right.file) {
            (Some(left_file), Some(right_file)) => Arc::ptr_eq(left_file, right_file),
            (None, None) => true,
            _ => false,
        };

    if !is_adjacent || !is_type_equal {
        return None;
    }

    let mapped_mem = match (&left.mapped_mem, &right.mapped_mem) {
        (MappedMemory::Anonymous, MappedMemory::Anonymous) => {
            // Anonymous memory mappings can be merged if they are adjacent
            MappedMemory::Anonymous
        }
        (MappedMemory::Vmo(l_vmo_obj), MappedMemory::Vmo(r_vmo_obj)) => {
            let l_vmo = l_vmo_obj.vmo();
            let r_vmo = r_vmo_obj.vmo();

            if l_vmo == r_vmo {
                let is_offset_contiguous =
                    l_vmo_obj.offset() + left.map_size() == r_vmo_obj.offset();
                if !is_offset_contiguous {
                    return None;
                }
                MappedMemory::Vmo(l_vmo_obj.dup())
            } else {
                return None;
            }
        }
        // Device memory and other types cannot be merged
        _ => return None,
    };

    let map_size = NonZeroUsize::new(left.map_size() + right.map_size()).unwrap();

    Some(VmMapping {
        map_size,
        mapped_mem,
        file: left.file.clone(),
        ..*left
    })
}

/**************************** Device mappings ********************************/

/// The handle used in [`Mappable::map`].
pub struct MapHandle<'a, 'b, 'c> {
    vm_mapping: &'a VmMapping,
    vm_space: &'a VmSpace,
    rss_delta: &'c mut RssDelta<'b>,
}

impl MapHandle<'_, '_, '_> {
    pub(super) const DEVICE_RSS_TYPE: RssType = RssType::File;

    /// Returns the size of the target mapping in bytes.
    pub fn size(&self) -> usize {
        self.vm_mapping.map_size.get()
    }

    /// Maps a [`UFrame`].
    ///
    /// `offset` specifies the virtual address offset (from the start of the memory region).
    pub fn map_frame(&mut self, offset: usize, frame: UFrame) {
        let map_size = self.size();
        if offset >= map_size {
            return;
        }

        let map_addr = self.vm_mapping.map_to_addr + offset;
        let map_len = PAGE_SIZE;
        let map_range = map_addr..(map_addr + map_len);

        let page_prop = PageProperty::new_user(
            PageFlags::from(self.vm_mapping.perms),
            CachePolicy::Writeback,
        );

        let preempt_guard = disable_preempt();
        let mut cursor = self
            .vm_space
            .cursor_mut(&preempt_guard, &map_range)
            .unwrap();
        if cursor.query().unwrap().1.is_some() {
            // We assume this is a race condition because the page fault has already been handled.
            // Therefore, no action is required.
            return;
        }
        cursor.map(frame, page_prop);
        self.rss_delta.add(Self::DEVICE_RSS_TYPE, 1);
    }

    /// Maps an [`IoMem`].
    ///
    /// `offset` specifies the virtual address offset (from the start of the memory region).
    pub fn map_iomem(&mut self, offset: usize, io_mem: IoMem) {
        let map_size = self.size();
        if offset >= map_size {
            return;
        }

        let map_addr = self.vm_mapping.map_to_addr + offset;
        let map_len = io_mem.size().min(map_size - offset);
        let map_range = map_addr..(map_addr + map_len);

        let page_prop = PageProperty::new_user(
            PageFlags::from(self.vm_mapping.perms),
            io_mem.cache_policy(),
        );

        let preempt_guard = disable_preempt();
        let mut cursor = self
            .vm_space
            .cursor_mut(&preempt_guard, &map_range)
            .unwrap();
        if cursor.query().unwrap().1.is_some() {
            // We assume this is a race condition because the page fault has already been handled.
            // Therefore, no action is required.
            return;
        }
        cursor.map_iomem(io_mem, page_prop, map_len, 0);
    }
}

impl VmMapping {
    /// Populates device memory for this mapping.
    ///
    /// This method should only be called for device memory mappings. It maps
    /// the provided I/O memory region into the virtual address space.
    pub(super) fn populate_device(
        &mut self,
        vm_space: &VmSpace,
        mappable: &dyn Mappable,
        vmo_offset: usize,
        rss_delta: &mut RssDelta,
    ) -> Result<()> {
        debug_assert!(matches!(self.mapped_mem, MappedMemory::Anonymous));

        let handle = MapHandle {
            vm_mapping: self,
            vm_space,
            rss_delta,
        };
        let mapped_obj = mappable.map(vmo_offset, handle)?;

        self.mapped_mem = MappedMemory::Device(mapped_obj);
        Ok(())
    }
}
