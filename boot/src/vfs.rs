//! A tiny read-only in-memory filesystem exposed through
//! EFI_SIMPLE_FILE_SYSTEM_PROTOCOL.
//!
//! Windows' `bootmgfw.efi` reads BCD, boot.sdi and boot.wim from "the device it
//! was loaded from" via SimpleFileSystem, so booting Windows without wimboot
//! means giving it a device that answers those reads. The layout here is our own
//! (no FAT parsing): we build the tree from downloaded buffers and serve bytes
//! straight out of them.

use alloc::boxed::Box;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::ffi::c_void;
use core::ptr;
use uefi::boot;
use uefi::prelude::*;
use uefi::proto::BootPolicy;
use uefi::Identify;
use uefi::{guid, Guid};

pub const SIMPLE_FS_GUID: Guid = guid!("964e5b22-6459-11d2-8e39-00a0c969723b");
pub const FILE_INFO_GUID: Guid = guid!("09576e92-6d3f-11d2-8e39-00a0c969723b");
const VFS_DEVICE_GUID: Guid = guid!("3f7a1c62-9d2b-4b1e-8f0a-6b1d2e3c4a51");

const MODE_READ: u64 = 0x1;
const ATTR_DIRECTORY: u64 = 0x10;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct EfiTime {
    year: u16,
    month: u8,
    day: u8,
    hour: u8,
    minute: u8,
    second: u8,
    pad1: u8,
    nanosecond: u32,
    timezone: i16,
    daylight: u8,
    pad2: u8,
}

#[repr(C)]
struct FileInfoHeader {
    size: u64,
    file_size: u64,
    physical_size: u64,
    create_time: EfiTime,
    access_time: EfiTime,
    modify_time: EfiTime,
    attribute: u64,
}

struct Entry {
    /// Normalised path, e.g. `\boot\bcd`.
    path: String,
    data: Option<Vec<u8>>,
}

pub struct Vfs {
    entries: Vec<Entry>,
}

impl Vfs {
    pub fn new() -> Self {
        Vfs { entries: Vec::new() }
    }

    pub fn add(&mut self, path: &str, data: Vec<u8>) {
        let p = normalise(path);
        self.entries.retain(|e| e.path != p);
        self.entries.push(Entry { path: p, data: Some(data) });
    }

    /// Register every missing parent directory so lookups can walk down.
    pub fn seal(&mut self) {
        let mut dirs: Vec<String> = Vec::new();
        for e in &self.entries {
            let mut cur = String::new();
            for part in e.path.split('\\').filter(|s| !s.is_empty()) {
                cur.push('\\');
                cur.push_str(part);
                if !self.entries.iter().any(|x| x.path == cur && x.data.is_none())
                    && !self.entries.iter().any(|x| x.path == cur && x.data.is_some())
                {
                    dirs.push(cur.clone());
                }
            }
        }
        for d in dirs {
            self.entries.push(Entry { path: d, data: None });
        }
        self.entries.sort_by(|a, b| a.path.cmp(&b.path));
    }

    fn find(&self, path: &str) -> Option<&Entry> {
        self.entries.iter().find(|e| e.path.eq_ignore_ascii_case(path))
    }

    fn children(&self, dir: &str) -> Vec<&Entry> {
        let mut out = Vec::new();
        for e in &self.entries {
            if e.path.len() > dir.len() + 1 && e.path.starts_with(dir) {
                let rest = &e.path[dir.len()..];
                if rest.starts_with('\\') && !rest[1..].contains('\\') {
                    out.push(e);
                }
            }
        }
        out.sort_by(|a, b| a.path.cmp(&b.path));
        out
    }
}

fn normalise(path: &str) -> String {
    let mut out = String::new();
    for part in path.split(['\\', '/']) {
        if part.is_empty() || part == "." {
            continue;
        }
        out.push('\\');
        out.push_str(part);
    }
    if out.is_empty() {
        out.push('\\');
    }
    out
}

fn join(base: &str, rel: &str) -> String {
    if rel.starts_with('\\') || rel.starts_with('/') {
        normalise(rel)
    } else {
        let mut p = base.to_string();
        if !p.ends_with('\\') {
            p.push('\\');
        }
        p.push_str(rel);
        normalise(&p)
    }
}

fn parent_of(path: &str) -> String {
    match path.rfind('\\') {
        Some(0) | None => "\\".to_string(),
        Some(i) => path[..i].to_string(),
    }
}

fn base_name(path: &str) -> &str {
    path.rsplit('\\').next().unwrap_or(path)
}

#[repr(C)]
pub struct SimpleFileSystem {
    revision: u64,
    open_volume: unsafe extern "efiapi" fn(*mut Self, *mut *mut FileProtocol) -> Status,
}

#[repr(C)]
pub struct FileProtocol {
    revision: u64,
    open: unsafe extern "efiapi" fn(*mut Self, *mut *mut FileProtocol, *const u16, u64, u64) -> Status,
    close: unsafe extern "efiapi" fn(*mut Self) -> Status,
    delete: unsafe extern "efiapi" fn(*mut Self) -> Status,
    read: unsafe extern "efiapi" fn(*mut Self, *mut usize, *mut c_void) -> Status,
    write: unsafe extern "efiapi" fn(*mut Self, *mut usize, *const c_void) -> Status,
    get_position: unsafe extern "efiapi" fn(*mut Self, *mut u64) -> Status,
    set_position: unsafe extern "efiapi" fn(*mut Self, u64) -> Status,
    get_info: unsafe extern "efiapi" fn(*mut Self, *const Guid, *mut usize, *mut c_void) -> Status,
    set_info: unsafe extern "efiapi" fn(*mut Self, *const Guid, usize, *mut c_void) -> Status,
    flush: unsafe extern "efiapi" fn(*mut Self) -> Status,
}

struct FileState {
    path: String,
    pos: u64,
    is_dir: bool,
}

fn state<'a>(f: *mut FileProtocol) -> &'a mut FileState {
    unsafe { &mut *((*f).revision as *mut FileState) }
}

unsafe extern "efiapi" fn open_volume(
    this: *mut SimpleFileSystem,
    out: *mut *mut FileProtocol,
) -> Status {
    let fs = unsafe { &*this };
    let root = Box::new(FileState {
        path: "\\".to_string(),
        pos: 0,
        is_dir: true,
    });
    let state_ptr = Box::into_raw(root);
    let file = Box::new(FileProtocol {
        revision: state_ptr as u64,
        open: do_open,
        close: do_close,
        delete: do_delete,
        read: do_read,
        write: do_write,
        get_position: do_get_position,
        set_position: do_set_position,
        get_info: do_get_info,
        set_info: do_set_info,
        flush: do_flush,
    });
    let _ = fs;
    unsafe { *out = Box::into_raw(file) };
    Status::SUCCESS
}

/// The VFS is kept alive in a static so the handlers can reach it.
static mut VFS_PTR: *const Vfs = ptr::null();

unsafe extern "efiapi" fn do_open(
    this: *mut FileProtocol,
    out: *mut *mut FileProtocol,
    name: *const u16,
    mode: u64,
    _attr: u64,
) -> Status {
    if mode & MODE_READ == 0 {
        return Status::ACCESS_DENIED;
    }
    let st = state(this);
    let mut len = 0usize;
    while unsafe { *name.add(len) } != 0 {
        len += 1;
    }
    let raw = unsafe { core::slice::from_raw_parts(name, len) };
    let Ok(rel) = String::from_utf16(raw) else {
        return Status::INVALID_PARAMETER;
    };
    let full = join(&st.path, &rel);
    let _ = uefi::println!("vfs: open base={} rel={} -> {}", st.path, rel, full);
    let vfs = unsafe { &*VFS_PTR };
    match vfs.find(&full) {
        Some(e) => {
            let ns = Box::new(FileState {
                path: e.path.clone(),
                pos: 0,
                is_dir: e.data.is_none(),
            });
            let file = Box::new(FileProtocol {
                revision: Box::into_raw(ns) as u64,
                open: do_open,
                close: do_close,
                delete: do_delete,
                read: do_read,
                write: do_write,
                get_position: do_get_position,
                set_position: do_set_position,
                get_info: do_get_info,
                set_info: do_set_info,
                flush: do_flush,
            });
            unsafe { *out = Box::into_raw(file) };
            Status::SUCCESS
        }
        None => Status::NOT_FOUND,
    }
}

unsafe extern "efiapi" fn do_close(this: *mut FileProtocol) -> Status {
    unsafe {
        let st = (*this).revision as *mut FileState;
        if !st.is_null() {
            drop(Box::from_raw(st));
        }
        drop(Box::from_raw(this));
    }
    Status::SUCCESS
}

unsafe extern "efiapi" fn do_delete(_this: *mut FileProtocol) -> Status {
    Status::UNSUPPORTED
}

unsafe extern "efiapi" fn do_read(
    this: *mut FileProtocol,
    size: *mut usize,
    buf: *mut c_void,
) -> Status {
    let st = state(this);
    let want = unsafe { *size };
    let vfs = unsafe { &*VFS_PTR };

    if st.is_dir {
        let kids = vfs.children(&st.path);
        let idx = st.pos as usize;
        if idx >= kids.len() {
            unsafe { *size = 0 };
            return Status::SUCCESS;
        }
        let e = kids[idx];
        let name_w: Vec<u16> = base_name(&e.path).encode_utf16().collect();
        let info_size = core::mem::size_of::<FileInfoHeader>() + (name_w.len() + 1) * 2;
        if want < info_size {
            return Status::BUFFER_TOO_SMALL;
        }
        unsafe {
            let hdr = buf as *mut FileInfoHeader;
            ptr::write(
                hdr,
                FileInfoHeader {
                    size: info_size as u64,
                    file_size: 0,
                    physical_size: 0,
                    create_time: EfiTime::default(),
                    access_time: EfiTime::default(),
                    modify_time: EfiTime::default(),
                    attribute: if e.data.is_none() { ATTR_DIRECTORY } else { 0x20 },
                },
            );
            let name_ptr = (buf as *mut u8).add(core::mem::size_of::<FileInfoHeader>()) as *mut u16;
            for (i, c) in name_w.iter().enumerate() {
                name_ptr.add(i).write_volatile(*c);
            }
            name_ptr.add(name_w.len()).write_volatile(0);
            *size = info_size;
        }
        st.pos += 1;
        return Status::SUCCESS;
    }

    let Some(e) = vfs.find(&st.path) else {
        return Status::NOT_FOUND;
    };
    let Some(data) = &e.data else {
        return Status::NOT_FOUND;
    };
    let remaining = data.len().saturating_sub(st.pos as usize);
    let n = core::cmp::min(want, remaining);
    unsafe {
        ptr::copy_nonoverlapping(data.as_ptr().add(st.pos as usize), buf as *mut u8, n);
        *size = n;
    }
    st.pos += n as u64;
    Status::SUCCESS
}

unsafe extern "efiapi" fn do_write(
    _this: *mut FileProtocol,
    _size: *mut usize,
    _buf: *const c_void,
) -> Status {
    Status::ACCESS_DENIED
}

unsafe extern "efiapi" fn do_get_position(this: *mut FileProtocol, pos: *mut u64) -> Status {
    unsafe { *pos = state(this).pos };
    Status::SUCCESS
}

unsafe extern "efiapi" fn do_set_position(this: *mut FileProtocol, pos: u64) -> Status {
    state(this).pos = pos;
    Status::SUCCESS
}

unsafe extern "efiapi" fn do_get_info(
    this: *mut FileProtocol,
    info_type: *const Guid,
    size: *mut usize,
    buf: *mut c_void,
) -> Status {
    if unsafe { *info_type } != FILE_INFO_GUID {
        return Status::UNSUPPORTED;
    }
    let st = state(this);
    let vfs = unsafe { &*VFS_PTR };
    let Some(e) = vfs.find(&st.path) else {
        return Status::NOT_FOUND;
    };
    let name_w: Vec<u16> = base_name(&e.path).encode_utf16().collect();
    let info_size = core::mem::size_of::<FileInfoHeader>() + (name_w.len() + 1) * 2;
    if unsafe { *size } < info_size {
        unsafe { *size = info_size };
        return Status::BUFFER_TOO_SMALL;
    }
    unsafe {
        let hdr = buf as *mut FileInfoHeader;
        ptr::write(
            hdr,
            FileInfoHeader {
                size: info_size as u64,
                file_size: e.data.as_ref().map(|d| d.len() as u64).unwrap_or(0),
                physical_size: e.data.as_ref().map(|d| d.len() as u64).unwrap_or(0),
                create_time: EfiTime::default(),
                access_time: EfiTime::default(),
                modify_time: EfiTime::default(),
                attribute: if e.data.is_none() { ATTR_DIRECTORY } else { 0x20 },
            },
        );
        let name_ptr = (buf as *mut u8).add(core::mem::size_of::<FileInfoHeader>()) as *mut u16;
        for (i, c) in name_w.iter().enumerate() {
            name_ptr.add(i).write_volatile(*c);
        }
        name_ptr.add(name_w.len()).write_volatile(0);
        *size = info_size;
    }
    Status::SUCCESS
}

unsafe extern "efiapi" fn do_set_info(
    _this: *mut FileProtocol,
    _info_type: *const Guid,
    _size: usize,
    _buf: *mut c_void,
) -> Status {
    Status::UNSUPPORTED
}

unsafe extern "efiapi" fn do_flush(_this: *mut FileProtocol) -> Status {
    Status::SUCCESS
}

/// Install SimpleFileSystem on an existing (block) device handle.
pub fn install_on(handle: Handle, vfs: Box<Vfs>) -> uefi::Result<()> {
    let vfs = Box::leak(vfs) as *mut Vfs;
    unsafe { VFS_PTR = vfs };
    let fs = Box::new(SimpleFileSystem {
        revision: 0x0001_0000,
        open_volume,
    });
    let fs_ptr = Box::into_raw(fs);
    unsafe {
        boot::install_protocol_interface(Some(handle), &SIMPLE_FS_GUID, fs_ptr as *const c_void)
    }?;
    Ok(())
}

/// Publish `vfs` as a device with SimpleFileSystem and return the device handle.
pub fn install(vfs: Box<Vfs>) -> uefi::Result<Handle> {
    let vfs = Box::leak(vfs) as *mut Vfs;
    unsafe { VFS_PTR = vfs };

    let fs = Box::new(SimpleFileSystem {
        revision: 0x0001_0000,
        open_volume,
    });
    let fs_ptr = Box::into_raw(fs);

    // Device path of the device itself: a single vendor node. The firmware
    // copies it during install, so a stack buffer is enough.
    let mut dp_buf: Vec<u8> = Vec::new();
    let mut builder = uefi::proto::device_path::build::DevicePathBuilder::with_vec(&mut dp_buf);
    builder
        .push(&uefi::proto::device_path::build::hardware::Vendor {
            vendor_guid: VFS_DEVICE_GUID,
            vendor_defined_data: &[],
        })
        .map_err(|_| Status::INVALID_PARAMETER)?
        .finalize()
        .map_err(|_| Status::INVALID_PARAMETER)?;

    let handle = unsafe {
        boot::install_protocol_interface(
            None,
            &uefi::proto::device_path::DevicePath::GUID,
            dp_buf.as_ptr() as *const c_void,
        )
    }?;

    unsafe {
        boot::install_protocol_interface(Some(handle), &SIMPLE_FS_GUID, fs_ptr as *const c_void)
    }?;

    Ok(handle)
}

#[repr(C)]
struct LoadedImageProto {
    revision: u32,
    parent_handle: Handle,
    system_table: *mut c_void,
    device_handle: Handle,
    file_path: *mut c_void,
    reserved: *mut c_void,
    load_options_size: u32,
    load_options: *mut c_void,
    image_base: *mut c_void,
    image_size: u64,
    image_code_type: u32,
    image_data_type: u32,
    unload: *mut c_void,
}

#[repr(transparent)]
struct LoadedImageWrap(LoadedImageProto);

unsafe impl uefi::Identify for LoadedImageWrap {
    const GUID: Guid = guid!("5b1b31a1-9562-11d2-8e3f-00a0c969723b");
}
impl uefi::proto::Protocol for LoadedImageWrap {}

/// Point a freshly loaded image at a device and file path.
pub unsafe fn patch_loaded_image(
    child: Handle,
    device: Handle,
    file_path: *mut c_void,
    parent: Handle,
) -> bool {
    unsafe {
        match boot::open_protocol_exclusive::<LoadedImageWrap>(child) {
            Ok(mut li) => {
                li.0.device_handle = device;
                li.0.file_path = file_path;
                li.0.parent_handle = parent;
                true
            }
            Err(_) => false,
        }
    }
}

/// Load `image` and point its LoadedImage at our virtual device, so the child
/// can open BCD / boot.sdi / boot.wim through SimpleFileSystem.
pub fn load_from(
    vfs_handle: Handle,
    image: &[u8],
    guest_path: &str,
    parent: Handle,
) -> uefi::Result<Handle> {
    let mut path16: Vec<u16> = guest_path.encode_utf16().collect();
    path16.push(0);
    let cstr = uefi::CStr16::from_u16_with_nul(&path16).map_err(|_| Status::INVALID_PARAMETER)?;

    let mut buf: Vec<u8> = Vec::new();
    let dp_ptr = {
        let mut builder = uefi::proto::device_path::build::DevicePathBuilder::with_vec(&mut buf);
        let dp = builder
            .push(&uefi::proto::device_path::build::hardware::Vendor {
                vendor_guid: VFS_DEVICE_GUID,
                vendor_defined_data: &[],
            })
            .map_err(|_| Status::INVALID_PARAMETER)?
            .push(&uefi::proto::device_path::build::media::FilePath { path_name: cstr })
            .map_err(|_| Status::INVALID_PARAMETER)?
            .finalize()
            .map_err(|_| Status::INVALID_PARAMETER)?;
        // The firmware keeps this pointer for the child's lifetime.
        dp as *const _ as *mut c_void
    };
    let _ = Box::leak(buf.into_boxed_slice());

    let child = boot::load_image(
        parent,
        boot::LoadImageSource::FromBuffer {
            buffer: image,
            file_path: None,
        },
    )?;

    // Point the child's LoadedImage at the virtual device.
    unsafe {
        match boot::open_protocol_exclusive::<LoadedImageWrap>(child) {
            Ok(mut li) => {
                li.0.device_handle = vfs_handle;
                li.0.file_path = dp_ptr;
                li.0.parent_handle = parent;
                let _ = uefi::println!(
                    "vfs: patched loaded image (dev={:?} vfs={:?})",
                    li.0.device_handle,
                    vfs_handle
                );
            }
            Err(e) => {
                let _ = uefi::println!("vfs: cannot open LoadedImage: {e:?}");
            }
        }
    }

    Ok(child)
}
