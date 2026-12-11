//! Linux bzImage parsing and boot parameter setup.
//!
//! Reference: Documentation/x86/boot.rst (boot protocol 2.15).

use alloc::string::String;

pub const BOOT_PARAMS_ADDR: u64 = 0x10000;
pub const CMDLINE_ADDR: u64 = 0x20000;

/// Fields we need out of the setup header.
pub struct Header {
    pub version: u16,
    pub setup_sects: u8,
    pub loadflags: u8,
    pub code32_start: u32,
    pub heap_end_ptr: u16,
    pub initrd_addr_max: u32,
    pub kernel_alignment: u32,
    pub relocatable: bool,
    pub xloadflags: u16,
    pub cmdline_size: u32,
    pub pref_address: u64,
    pub init_size: u32,
}

/// Offset of the protected-mode kernel inside the bzImage.
pub fn protected_kernel_offset(h: &Header) -> usize {
    ((h.setup_sects as usize) + 1) * 512
}

fn ru16(b: &[u8], off: usize) -> u16 {
    u16::from_le_bytes([b[off], b[off + 1]])
}

fn ru32(b: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([b[off], b[off + 1], b[off + 2], b[off + 3]])
}

fn ru64(b: &[u8], off: usize) -> u64 {
    u64::from_le_bytes([
        b[off],
        b[off + 1],
        b[off + 2],
        b[off + 3],
        b[off + 4],
        b[off + 5],
        b[off + 6],
        b[off + 7],
    ])
}

pub fn parse(img: &[u8]) -> Result<Header, String> {
    if img.len() < 0x270 {
        return Err(alloc::format!("image too small ({} bytes)", img.len()));
    }
    if &img[0x202..0x206] != b"HdrS" {
        return Err("missing HdrS magic (not a bzImage?)".into());
    }
    let setup_sects = img[0x1f1];
    let version = ru16(img, 0x206);
    if version < 0x020b {
        return Err(alloc::format!("boot protocol {version:#x} is too old (need 2.11+)"));
    }
    let loadflags = img[0x211];
    let hdr = Header {
        version,
        setup_sects,
        loadflags,
        code32_start: ru32(img, 0x214),
        heap_end_ptr: ru16(img, 0x224),
        initrd_addr_max: ru32(img, 0x22c),
        kernel_alignment: ru32(img, 0x230),
        relocatable: img[0x234] != 0,
        xloadflags: ru16(img, 0x236),
        cmdline_size: ru32(img, 0x238),
        pref_address: if version >= 0x020e { ru64(img, 0x258) } else { 0 },
        init_size: ru32(img, 0x260),
    };
    Ok(hdr)
}

impl Header {
    pub fn is_64bit(&self) -> bool {
        self.xloadflags & 0x0001 != 0
    }

    /// Where to place the protected-mode kernel payload.
    pub fn load_addr(&self) -> u64 {
        if self.pref_address != 0 {
            self.pref_address
        } else {
            self.code32_start as u64
        }
    }

    pub fn summary(&self, img_len: usize) -> String {
        alloc::format!(
            "proto {:#x} setup_sects={} loadflags={:#x} kern_off={:#x} load={:#x} init_size={:#x} \
align={:#x} reloc={} xload={:#x} 64bit={} cmdline_max={} img={}",
            self.version,
            self.setup_sects,
            self.loadflags,
            protected_kernel_offset(self),
            self.load_addr(),
            self.init_size,
            self.kernel_alignment,
            self.relocatable,
            self.xloadflags,
            self.is_64bit(),
            self.cmdline_size,
            img_len
        )
    }
}
