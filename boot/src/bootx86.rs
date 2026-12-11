//! Load a Linux bzImage and jump to its 64-bit entry point.
//!
//! Follows Documentation/x86/boot.rst: build a boot_params zero page, an e820
//! map and identity page tables, exit boot services, then jump with
//! %rsi = boot_params.

use crate::linux;
use alloc::string::String;
use core::arch::global_asm;
use uefi::boot::{self, AllocateType, MemoryType};
use uefi::mem::memory_map::{MemoryMap, MemoryType as MapType};

const BOOT_PARAMS_ADDR: u64 = 0x10000;
const CMDLINE_ADDR: u64 = 0x20000;
const CMDLINE_SIZE: u32 = 2048;

const E820_ENTRIES_OFF: usize = 0x1e8;
const E820_TABLE_OFF: usize = 0x2d0;
const E820_MAX: usize = 128;

/// 64 KiB of stack, used after we leave boot services.
static mut STACK: [u8; 64 * 1024] = [0; 64 * 1024];

global_asm!(
    ".section .text",
    ".global polaris_jump64",
    "polaris_jump64:",
    "cli",
    "mov rsp, rdx",
    "jmp rcx",
    ".global polaris_probe",
    "polaris_probe:",
    "cli",
    "mov dx, 0x3f8",
    "mov al, 0x41",
    "out dx, al",
    "mov rax, cr3",
    "mov cr3, rax",
    "mov al, 0x43",
    "out dx, al",
    "mov cr3, rdi",
    "mov al, 0x42",
    "out dx, al",
    "mov al, 0x0a",
    "out dx, al",
    "1: hlt",
    "jmp 1b",
);

extern "C" {
    fn polaris_jump64(pml4: u64, boot_params: u64, stack: u64, entry: u64) -> !;
    fn polaris_probe(pml4: u64) -> !;
}

unsafe fn serial(ch: u8) {
    core::arch::asm!("out dx, al", in("dx") 0x3f8u16, in("al") ch, options(nomem, nostack, preserves_flags));
}

unsafe fn w8(p: *mut u8, off: usize, v: u8) {
    p.add(off).write_volatile(v);
}
unsafe fn w16(p: *mut u8, off: usize, v: u16) {
    (p.add(off) as *mut u16).write_volatile(v);
}
unsafe fn w32(p: *mut u8, off: usize, v: u32) {
    (p.add(off) as *mut u32).write_volatile(v);
}
unsafe fn w64(p: *mut u8, off: usize, v: u64) {
    (p.add(off) as *mut u64).write_volatile(v);
}

fn alloc_at(addr: u64, pages: usize) -> Result<*mut u8, String> {
    boot::allocate_pages(
        AllocateType::Address(addr),
        MemoryType::LOADER_DATA,
        pages,
    )
    .map(|p| p.as_ptr())
    .map_err(|e| alloc::format!("cannot allocate {pages} pages at {addr:#x}: {e:?}"))
}

fn alloc_any(pages: usize) -> Result<*mut u8, String> {
    boot::allocate_pages(AllocateType::AnyPages, MemoryType::LOADER_DATA, pages)
        .map(|p| p.as_ptr())
        .map_err(|e| alloc::format!("cannot allocate {pages} pages: {e:?}"))
}

fn e820_type(mt: MapType) -> u32 {
    match mt {
        MapType::CONVENTIONAL => 1,          // usable RAM
        MapType::ACPI_RECLAIM => 3,
        MapType::ACPI_NON_VOLATILE => 4,
        MapType::PERSISTENT_MEMORY => 7,
        _ => 2,                              // reserved
    }
}

struct E820 {
    entries: [(u64, u64, u32); E820_MAX],
    len: usize,
}

impl E820 {
    fn push(&mut self, addr: u64, size: u64, ty: u32) {
        if size == 0 || self.len >= E820_MAX {
            return;
        }
        if self.len > 0 {
            let last = &mut self.entries[self.len - 1];
            if last.2 == ty && last.0 + last.1 == addr {
                last.1 += size;
                return;
            }
        }
        self.entries[self.len] = (addr, size, ty);
        self.len += 1;
    }
}

pub fn boot(image: &[u8], initrd: &[u8], cmdline: &str) -> Result<(), String> {
    let h = linux::parse(image)?;
    if !h.is_64bit() {
        return Err("kernel does not provide a 64-bit entry point".into());
    }

    let payload_off = linux::protected_kernel_offset(&h);
    let payload = &image[payload_off..];
    let load = h.load_addr();
    let need = core::cmp::max(h.init_size as usize, payload.len());
    let kpages = (need + 0xfff) / 0x1000;
    // A relocatable kernel must sit on a kernel_alignment boundary (2 MiB for
    // modern kernels); UEFI only guarantees page alignment, so over-allocate
    // and round up.
    let align = core::cmp::max(h.kernel_alignment as usize, 0x20_0000).max(0x1000);
    let kptr: *mut u8 = match alloc_at(load, kpages) {
        Ok(p) => p,
        Err(_) => {
            let raw = alloc_any(kpages + align / 0x1000)?;
            let aligned = (raw as usize + align - 1) & !(align - 1);
            aligned as *mut u8
        }
    };
    unsafe {
        core::ptr::write_bytes(kptr, 0, kpages * 0x1000);
        core::ptr::copy_nonoverlapping(payload.as_ptr(), kptr, payload.len());
    }
    let load = kptr as u64;

    let ipages = (initrd.len() + 0xfff) / 0x1000;
    let iptr = alloc_any(ipages)?;
    unsafe { core::ptr::copy_nonoverlapping(initrd.as_ptr(), iptr, initrd.len()) };
    let initrd_addr = iptr as u64;
    let initrd_max = h.initrd_addr_max as u64;
    if initrd_max != 0 && initrd_addr + initrd.len() as u64 > initrd_max {
        return Err(alloc::format!(
            "initrd at {initrd_addr:#x} exceeds initrd_addr_max {initrd_max:#x}"
        ));
    }

    let bp = alloc_at(BOOT_PARAMS_ADDR, 1)?;
    let cl = alloc_at(CMDLINE_ADDR, 1)?;

    unsafe {
        core::ptr::write_bytes(bp, 0, 0x1000);
        core::ptr::write_bytes(cl, 0, 0x1000);

        // Copy the setup header verbatim into boot_params.hdr.
        core::ptr::copy_nonoverlapping(image.as_ptr().add(0x1f1), bp.add(0x1f1), 0x270 - 0x1f1);

        w8(bp, 0x210, 0xff); // type_of_loader: undefined
        w8(bp, 0x211, h.loadflags | 0x01); // LOADED_HIGH
        w32(bp, 0x214, load as u32); // code32_start
        w32(bp, 0x218, initrd_addr as u32); // ramdisk_image
        w32(bp, 0x21c, initrd.len() as u32); // ramdisk_size
        w32(bp, 0x228, CMDLINE_ADDR as u32); // cmd_line_ptr
        w32(bp, 0x238, CMDLINE_SIZE); // cmdline_size

        // Command line.
        let bytes = cmdline.as_bytes();
        let n = core::cmp::min(bytes.len(), CMDLINE_SIZE as usize - 1);
        core::ptr::copy_nonoverlapping(bytes.as_ptr(), cl, n);
        *cl.add(n) = 0;
    }

    // Identity mapping for the first 4 GiB using 1 GiB pages: PML4 -> PDPT
    // with four large-page entries.
    let cr4: u64;
    unsafe { core::arch::asm!("mov {}, cr4", out(reg) cr4, options(nomem, nostack, preserves_flags)) };
    let la57 = cr4 & (1 << 12) != 0;
    let pages = if la57 { 3 } else { 2 };
    let pt = alloc_any(pages)?;
    let pml5 = pt as u64;
    let pml4 = if la57 { pml5 + 0x1000 } else { pml5 };
    let pdpt = pml4 + 0x1000;
    unsafe {
        core::ptr::write_bytes(pt, 0, pages * 0x1000);
        if la57 {
            (pml5 as *mut u64).write_volatile(pml4 | 0x3);
        }
        (pml4 as *mut u64).write_volatile(pdpt | 0x3);
        let pdpte = pdpt as *mut u64;
        // Map 0..64 GiB: the firmware may have placed our own image or stack
        // above the 4 GiB boundary.
        for i in 0..64u64 {
            pdpte.add(i as usize).write_volatile((i * 0x4000_0000) | 0x83);
        }
    }
    let cr3 = if la57 { pml5 } else { pml4 };
    let _ = uefi::println!(
        "bootx86: la57={} cr3={:#x} entry={:#x} bp={:#x} initrd={:#x} len={:#x}",
        la57,
        cr3,
        load + 0x200,
        bp as u64,
        initrd_addr,
        initrd.len()
    );

    // Everything is in place; leave boot services and build the final e820 map.
    let map = unsafe { boot::exit_boot_services(MemoryType::LOADER_DATA) };
    unsafe { serial(b'X') };

    let mut e820 = E820 {
        entries: [(0, 0, 0); E820_MAX],
        len: 0,
    };
    for d in map.entries() {
        let start = d.phys_start;
        let size = d.page_count.saturating_mul(0x1000);
        if start >= (1u64 << 32) {
            continue;
        }
        e820.push(start, size, e820_type(d.ty));
    }

    unsafe {
        w8(bp, E820_ENTRIES_OFF, e820.len as u8);
        for (i, (addr, size, ty)) in e820.entries[..e820.len].iter().enumerate() {
            let off = E820_TABLE_OFF + i * 20;
            w64(bp, off, *addr);
            w64(bp, off + 8, *size);
            w32(bp, off + 16, *ty);
        }
    }

    if core::option_env!("POLARIS_PROBE") == Some("1") {
        unsafe { polaris_probe(cr3) }
    }

    let stack_top = unsafe {
        let s = &raw const STACK as *const u8 as u64;
        (s + 64 * 1024 - 16) & !0xf
    };
    let entry = load + 0x200;

    if core::option_env!("POLARIS_PROBE") == Some("1") {
        unsafe { polaris_probe(cr3) }
    }
    unsafe {
        polaris_jump64(cr3, bp as u64, stack_top, entry);
    }
}
