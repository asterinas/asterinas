// SPDX-License-Identifier: MPL-2.0

//! The Linux 64-bit Boot Protocol supporting module.
//!

use linux_boot_params::{BootParams, E820Type, EfiInfo, LINUX_BOOT_HEADER_MAGIC};

use super::ToEarlyBootInfo;
use crate::{
    arch::if_tdx_enabled,
    boot::{
        BootloaderAcpiArg, BootloaderFramebufferArg,
        memory_region::{MemoryRegion, MemoryRegionArray, MemoryRegionType},
    },
    mm::kspace::paddr_to_vaddr,
};

fn is_efi_boot(boot_params: &BootParams) -> bool {
    const EFI32_LOADER_SIGNATURE: u32 = u32::from_le_bytes(*b"EL32");
    const EFI64_LOADER_SIGNATURE: u32 = u32::from_le_bytes(*b"EL64");

    let efi_info = boot_params.efi_info;
    matches!(
        efi_info.efi_loader_signature,
        EFI32_LOADER_SIGNATURE | EFI64_LOADER_SIGNATURE | EfiInfo::TDX_LOADER_SIGNATURE
    )
}

impl From<E820Type> for MemoryRegionType {
    fn from(value: E820Type) -> Self {
        match value {
            E820Type::RAM => Self::Usable,
            E820Type::RESERVED => Self::Reserved,
            E820Type::ACPI => Self::Reclaimable,
            E820Type::NVS => Self::NonVolatileSleep,
            E820Type::UNUSABLE => Self::BadMemory,
            // All other memory regions are reserved.
            _ => Self::Reserved,
        }
    }
}

impl ToEarlyBootInfo for BootParams {
    fn bootloader_name(&self) -> &'static str {
        // The bootloaders have assigned IDs in Linux, see
        // https://www.kernel.org/doc/Documentation/x86/boot.txt
        // for details.
        const EXTENDED_LOADER_MARKER: u8 = 0xE;
        const EXTENDED_LOADER_ID_BASE: u16 = 0x10;

        // The high nibble encodes the loader type. The low nibble is part of the version.
        let type_of_loader = self.hdr.type_of_loader;
        let loader_id = match type_of_loader >> 4 {
            EXTENDED_LOADER_MARKER => EXTENDED_LOADER_ID_BASE + u16::from(self.hdr.ext_loader_type),
            id => u16::from(id),
        };

        match loader_id {
            0x0 if type_of_loader != 0x00 => "LILO", // (0x00 reserved for pre-2.00 bootloader)
            0x1 => "Loadlin",
            0x2 if type_of_loader == 0x20 => "bootsect-loader", // (0x20, all other values reserved)
            0x2 => "Reserved",
            0x3 => "Syslinux",
            0x4 => "Etherboot/gPXE/iPXE",
            0x5 => "ELILO",
            0x7 => "GRUB",
            0x8 => "U-Boot",
            0x9 => "Xen",
            0xA => "Gujin",
            0xB => "Qemu",
            0xC => "Arcturus Networks uCbootloader",
            0xD => "kexec-tools",
            0xF if type_of_loader != 0xFF => "Special", // (0xFF = undefined)
            EXTENDED_LOADER_ID_BASE => "Reserved",
            0x11 => "Minimal Linux Bootloader <http://sebastian-plotz.blogspot.de>",
            0x12 => "OVMF UEFI virtualization stack",
            0x13 => "barebox",
            _ => "Unknown Linux Loader",
        }
    }

    fn kernel_commandline(&self) -> Option<&'static str> {
        if self.ext_cmd_line_ptr != 0 {
            // TODO: We can support the above 4GiB command line after setting up
            // linear mappings. By far, we cannot log the error because the serial is
            // not up. Proceed as if there was no command line.
            return None;
        }

        if self.hdr.cmd_line_ptr == 0 || self.hdr.cmdline_size == 0 {
            return None;
        }

        let cmdline_ptr = paddr_to_vaddr(self.hdr.cmd_line_ptr as usize) as *const u8;
        let cmdline_max_len = self.hdr.cmdline_size as usize;

        let mut len = 0;
        while len < cmdline_max_len {
            // SAFETY: By the contract with the loader, the command line terminates at the first nul
            // byte or after `cmdline_max_len` bytes, whichever comes first. `len` is within the
            // bounds, so the byte is safe to read.
            if unsafe { cmdline_ptr.add(len).read() } == 0 {
                break;
            }
            len += 1;
        }

        // SAFETY:
        // 1. The command line is safe to read because of the contract with the loader.
        // 2. We reserve the command-line region in `finish_memory_regions`, so it will live as an
        //    immutable reference for `'static`.
        let cmdline = unsafe { core::slice::from_raw_parts(cmdline_ptr, len) };

        // Now, unfortunately, there are silent errors because the serial is not up.
        core::str::from_utf8(cmdline).ok()
    }

    fn initramfs(&self) -> Option<&'static [u8]> {
        if self.ext_ramdisk_image != 0 || self.ext_ramdisk_size != 0 {
            // See the explanation in `kernel_commandline`.
            return None;
        }

        if self.hdr.ramdisk_image == 0 || self.hdr.ramdisk_size == 0 {
            return None;
        }

        let initramfs_ptr = paddr_to_vaddr(self.hdr.ramdisk_image as usize);
        let initramfs_len = self.hdr.ramdisk_size as usize;
        // SAFETY:
        // 1. The initramfs is safe to read because of the contract with the loader.
        // 2. We reserve the initramfs region in `memory_regions`, so it will live as an immutable
        //    reference for `'static`.
        let initramfs =
            unsafe { core::slice::from_raw_parts(initramfs_ptr as *const u8, initramfs_len) };

        Some(initramfs)
    }

    fn acpi_arg(&self) -> BootloaderAcpiArg {
        let rsdp = self.acpi_rsdp_addr;

        if rsdp == 0 {
            if is_efi_boot(self) {
                BootloaderAcpiArg::NotProvided
            } else {
                BootloaderAcpiArg::ScanBios
            }
        } else {
            BootloaderAcpiArg::Rsdp(rsdp.try_into().expect("RSDP address overflowed!"))
        }
    }

    fn framebuffer_arg(&self) -> Option<BootloaderFramebufferArg> {
        let screen_info = self.screen_info;

        let address = screen_info.lfb_base as usize | ((screen_info.ext_lfb_base as usize) << 32);
        if address == 0 {
            return None;
        }

        Some(BootloaderFramebufferArg {
            address,
            width: screen_info.lfb_width as usize,
            height: screen_info.lfb_height as usize,
            bpp: screen_info.lfb_depth as usize,
        })
    }

    fn memory_regions(
        &self,
        initramfs: Option<&'static [u8]>,
        kernel_cmdline: Option<&'static str>,
        framebuffer_arg: Option<BootloaderFramebufferArg>,
    ) -> MemoryRegionArray {
        let mut regions = MemoryRegionArray::new();

        // Add regions from E820.
        let num_entries = self.e820_entries as usize;
        for e820_entry in &self.e820_table[0..num_entries] {
            regions
                .push(MemoryRegion::new(
                    e820_entry.addr.try_into().unwrap(),
                    e820_entry.size.try_into().unwrap(),
                    e820_entry.typ.into(),
                ))
                .unwrap();
        }

        if_tdx_enabled!({
            if let Some(range) = crate::mm::frame::unaccepted::table_memory_range() {
                regions
                    .push(MemoryRegion::new(
                        range.start,
                        range.len(),
                        MemoryRegionType::Reserved,
                    ))
                    .unwrap();
            }
        });

        // FIXME: Early versions of TDVF did not correctly report the location of AP's page tables as
        // EfiACPIMemoryNVS. We need to manually reserve this memory region to prevent them from being
        // corrupted. TDVF has now been upstreamed to OVMF, and this issue has been fixed in OVMF
        // stable-202411 or later. See the commit for details:
        // <https://github.com/tianocore/edk2/commit/383f729ac096b8deb279933fce86e83a5f7f5ec7>.
        if_tdx_enabled!({
            // The definition of these constants can be found in:
            // <https://github.com/tianocore/edk2/blob/a7ab45ace25c4b987994158687d04de07ed20a96/OvmfPkg/IntelTdx/IntelTdxX64.fdf#L64-L71>
            // <https://github.com/tianocore/edk2/blob/a7ab45ace25c4b987994158687d04de07ed20a96/OvmfPkg/Include/Fdf/OvmfPkgDefines.fdf.inc#L106>
            regions
                .push(MemoryRegion::new(
                    // PcdOvmfSecPageTablesBase = $(MEMFD_BASE_ADDRESS) + 0x000000 = 0x800000
                    0x800000,
                    // PcdOvmfSecPageTablesSize = 0x006000
                    0x006000,
                    // EfiACPIMemoryNVS
                    MemoryRegionType::NonVolatileSleep,
                ))
                .unwrap();
        });

        super::finish_memory_regions(regions, framebuffer_arg, initramfs, kernel_cmdline)
    }
}

/// The entry point of the Rust code portion of Asterinas (with Linux boot parameters).
///
/// # Safety
///
/// - This function must be called only once at a proper timing in the BSP's boot assembly code.
/// - The caller must follow C calling conventions and put the right arguments in registers.
/// - If this function is called, entry points of other boot protocols must never be called.
// SAFETY: The name does not collide with other symbols.
#[unsafe(no_mangle)]
unsafe extern "sysv64" fn __linux_boot(params_ptr: *const BootParams) -> ! {
    let params = unsafe { &*params_ptr };
    assert_eq!({ params.hdr.header }, LINUX_BOOT_HEADER_MAGIC);

    use crate::boot::{EARLY_INFO, start_kernel};

    #[cfg(feature = "cvm_guest")]
    {
        // SAFETY: This is called only once because the caller calls us only once. The early boot
        // information is initialized below. The caller ensures that the parameters are correct.
        unsafe { crate::arch::init_cvm_guest(params) };
    }

    EARLY_INFO.call_once(|| params.to_early_boot_info());

    // SAFETY: This is called only once because the caller calls us only once. The early boot
    // information is initialized above. The boot assembly code has activated the boot page table.
    // It does not enable local IRQs, boot APs, or use CPU-local storage, and neither do we.
    unsafe { start_kernel() };
}
