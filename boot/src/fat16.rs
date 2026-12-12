//! Build a FAT16 image in memory (read-only) and serve it through Block I/O.
//!
//! Windows' `bootmgfw.efi` ignores EFI_SIMPLE_FILE_SYSTEM_PROTOCOL for the boot
//! volume: it takes the block device from its own device path and mounts the
//! volume with its own FAT driver. So booting Windows without wimboot means
//! handing it a real FAT image on a real block device.

use alloc::boxed::Box;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;

const SECTOR: usize = 512;
const SPC: usize = 64; // 64 sectors * 512 = 32 KiB clusters
const CLUSTER: usize = SECTOR * SPC;
const ROOT_SECTORS: usize = 32;
const MAX_CLUSTERS: usize = 65524;

struct Node {
    name: String,
    is_dir: bool,
    size: usize,
    data: Option<Box<[u8]>>,
    cluster: u16,
    parent: usize,
    children: Vec<usize>,
}

pub struct Fat16 {
    meta: Vec<u8>,
    /// (first byte of the region inside the *data area*, length, pointer)
    regions: Vec<(usize, usize, *const u8)>,
    data_area_start: usize,
    pub total_sectors: u64,
    pub volume_id: u32,
}

unsafe impl Send for Fat16 {}

fn split_name(name: &str) -> (String, String) {
    match name.rsplit_once('.') {
        Some((b, e)) if !b.is_empty() => (b.to_string(), e.to_string()),
        _ => (name.to_string(), String::new()),
    }
}

fn fits_83(name: &str) -> bool {
    let (b, e) = split_name(name);
    b.len() <= 8
        && e.len() <= 3
        && b.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-')
        && e.bytes().all(|c| c.is_ascii_alphanumeric())
}

fn short_name(name: &str) -> [u8; 11] {
    let mut out = [b' '; 11];
    if name == "." || name == ".." {
        let bytes = name.as_bytes();
        out[..bytes.len()].copy_from_slice(bytes);
        return out;
    }
    let (b, e) = split_name(name);
    if fits_83(name) {
        for (i, c) in b.to_ascii_uppercase().bytes().enumerate() {
            out[i] = c;
        }
        for (i, c) in e.to_ascii_uppercase().bytes().enumerate() {
            out[8 + i] = c;
        }
    } else {
        let stem: String = b.chars().filter(|c| c.is_ascii_alphanumeric()).take(6).collect();
        for (i, c) in stem.to_ascii_uppercase().bytes().enumerate() {
            out[i] = c;
        }
        out[6] = b'~';
        out[7] = b'1';
        for (i, c) in e.to_ascii_uppercase().bytes().take(3).enumerate() {
            out[8 + i] = c;
        }
    }
    out
}

fn lfn_checksum(short: &[u8; 11]) -> u8 {
    let mut sum = 0u8;
    for b in short {
        sum = sum.rotate_right(1).wrapping_add(*b);
    }
    sum
}

/// Long-file-name entries for `name`, in on-disk order (last chunk first).
fn lfn_entries(name: &str, short: &[u8; 11]) -> Vec<[u8; 32]> {
    let units: Vec<u16> = name.encode_utf16().collect();
    let chunks = (units.len() + 12) / 13;
    let checksum = lfn_checksum(short);
    let mut out = Vec::new();
    for seq in (0..chunks).rev() {
        let mut e = [0u8; 32];
        e[0] = if seq + 1 == chunks { (seq as u8 + 1) | 0x40 } else { seq as u8 + 1 };
        e[11] = 0x0F;
        e[13] = checksum;
        for k in 0..13 {
            let idx = seq * 13 + k;
            let ch = match units.get(idx) {
                Some(c) => *c,
                None => {
                    if k == 12 || idx == units.len() {
                        0x0000
                    } else {
                        0xFFFF
                    }
                }
            };
            let off = match k {
                0..=4 => 1 + k * 2,
                5..=10 => 14 + (k - 5) * 2,
                _ => 28,
            };
            e[off] = (ch & 0xFF) as u8;
            e[off + 1] = (ch >> 8) as u8;
        }
        out.push(e);
    }
    out
}

fn entry(name: &[u8; 11], attr: u8, cluster: u16, size: usize) -> [u8; 32] {
    let mut e = [0u8; 32];
    e[..11].copy_from_slice(name);
    e[11] = attr;
    e[26..28].copy_from_slice(&cluster.to_le_bytes());
    e[28..32].copy_from_slice(&(size as u32).to_le_bytes());
    e
}

impl Fat16 {
    pub fn build(files: &[(String, Vec<u8>)], volume_id: u32) -> Option<Self> {
        let mut nodes: Vec<Node> = vec![Node {
            name: String::new(),
            is_dir: true,
            size: 0,
            data: None,
            cluster: 0,
            parent: 0,
            children: Vec::new(),
        }];

        for (path, data) in files {
            let parts: Vec<&str> = path
                .split(['\\', '/'])
                .filter(|s| !s.is_empty())
                .collect();
            if parts.is_empty() {
                continue;
            }
            let mut cur = 0usize;
            for (i, part) in parts.iter().enumerate() {
                let last = i + 1 == parts.len();
                let found = nodes[cur]
                    .children
                    .iter()
                    .copied()
                    .find(|c| nodes[*c].name.eq_ignore_ascii_case(part));
                cur = match found {
                    Some(c) => c,
                    None => {
                        nodes.push(Node {
                            name: (*part).to_string(),
                            is_dir: !last,
                            size: if last { data.len() } else { 0 },
                            data: if last {
                                Some(data.clone().into_boxed_slice())
                            } else {
                                None
                            },
                            cluster: 0,
                            parent: cur,
                            children: Vec::new(),
                        });
                        let idx = nodes.len() - 1;
                        nodes[cur].children.push(idx);
                        idx
                    }
                };
            }
        }

        // Cluster assignment.
        let mut next: u32 = 2;
        let dirs: Vec<usize> = (0..nodes.len()).filter(|i| nodes[*i].is_dir).collect();
        for &i in &dirs {
            nodes[i].cluster = next as u16;
            next += 1;
        }
        let mut file_order: Vec<usize> = Vec::new();
        for i in 0..nodes.len() {
            if !nodes[i].is_dir {
                let clusters = (nodes[i].size + CLUSTER - 1) / CLUSTER;
                nodes[i].cluster = next as u16;
                next += clusters as u32;
                file_order.push(i);
            }
        }
        let total_clusters = next as usize - 2;
        if total_clusters > MAX_CLUSTERS {
            return None;
        }

        let fat_sectors = ((total_clusters + 2) * 2 + SECTOR - 1) / SECTOR;
        let root_start = (1 + 2 * fat_sectors) * SECTOR;
        let data_start = 1 + 2 * fat_sectors + ROOT_SECTORS;
        let total_sectors = data_start + total_clusters * SPC;
        // Directories live in the data area but are served from the meta buffer.
        let meta_bytes = data_start * SECTOR + dirs.len() * CLUSTER;
        let mut meta = vec![0u8; meta_bytes];

        // Boot sector.
        let bs = &mut meta[..SECTOR];
        bs[0] = 0xEB;
        bs[1] = 0x3C;
        bs[2] = 0x90;
        bs[3..11].copy_from_slice(b"POLARIS ");
        bs[11] = 0x00;
        bs[12] = 0x02;
        bs[13] = SPC as u8;
        bs[14] = 1;
        bs[16] = 2;
        bs[17] = (512u16 & 0xFF) as u8;
        bs[18] = (512u16 >> 8) as u8;
        bs[21] = 0xF8;
        bs[22] = (fat_sectors & 0xFF) as u8;
        bs[23] = (fat_sectors >> 8) as u8;
        bs[28..32].copy_from_slice(&0u32.to_le_bytes());
        bs[32..36].copy_from_slice(&(total_sectors as u32).to_le_bytes());
        bs[36] = 0x80;
        bs[38] = 0x29;
        bs[39..43].copy_from_slice(&volume_id.to_le_bytes());
        bs[43..54].copy_from_slice(b"POLARIS    ");
        bs[54..62].copy_from_slice(b"FAT16   ");
        bs[510] = 0x55;
        bs[511] = 0xAA;

        // FATs.
        let fat_len = fat_sectors * SECTOR;
        let mut fat = vec![0u8; fat_len];
        fat[0..2].copy_from_slice(&0xFFF8u16.to_le_bytes());
        fat[2..4].copy_from_slice(&0xFFFFu16.to_le_bytes());
        let mut set = |cluster: usize, val: u16| {
            fat[cluster * 2..cluster * 2 + 2].copy_from_slice(&val.to_le_bytes());
        };
        for &i in &dirs {
            set(nodes[i].cluster as usize, 0xFFFF);
        }
        for &i in &file_order {
            let first = nodes[i].cluster as usize;
            let clusters = (nodes[i].size + CLUSTER - 1) / CLUSTER;
            for k in 0..clusters {
                let v = if k + 1 == clusters {
                    0xFFFF
                } else {
                    (first + k + 1) as u16
                };
                set(first + k, v);
            }
        }
        meta[fat_len..2 * fat_len].copy_from_slice(&fat);
        meta[SECTOR..SECTOR + fat_len].copy_from_slice(&fat);

        // Directory contents.
        let dir_sector = |cluster: u16| -> usize {
            data_start * SECTOR + (cluster as usize - 2) * CLUSTER
        };

        // Root.
        let root_max = ROOT_SECTORS * SECTOR;
        let mut cursor = root_start;
        let mut emit = |meta: &mut Vec<u8>, cursor: &mut usize, limit: usize, i: usize, nodes: &Vec<Node>| {
            let n = &nodes[i];
            let short = short_name(&n.name);
            if !fits_83(&n.name) {
                for e in lfn_entries(&n.name, &short) {
                    if *cursor + 32 > limit {
                        return;
                    }
                    meta[*cursor..*cursor + 32].copy_from_slice(&e);
                    *cursor += 32;
                }
            }
            if *cursor + 32 > limit {
                return;
            }
            let e = entry(&short, if n.is_dir { 0x10 } else { 0x20 }, n.cluster, n.size);
            meta[*cursor..*cursor + 32].copy_from_slice(&e);
            *cursor += 32;
        };

        let root_children: Vec<usize> = nodes[0].children.clone();
        for i in root_children {
            emit(&mut meta, &mut cursor, root_start + root_max, i, &nodes);
        }

        // Subdirectories.
        for &d in &dirs {
            if d == 0 {
                continue;
            }
            let base = dir_sector(nodes[d].cluster);
            let limit = base + CLUSTER;
            let mut cur = base;
            let dot = if nodes[d].parent == 0 { 0 } else { nodes[nodes[d].parent].cluster };
            meta[cur..cur + 32].copy_from_slice(&entry(b".          ", 0x10, nodes[d].cluster, 0));
            cur += 32;
            meta[cur..cur + 32].copy_from_slice(&entry(b"..         ", 0x10, dot, 0));
            cur += 32;
            let kids: Vec<usize> = nodes[d].children.clone();
            for i in kids {
                emit(&mut meta, &mut cur, limit, i, &nodes);
            }
        }

        // Data regions (offsets relative to the start of the data area).
        let mut regions = Vec::new();
        for &i in &file_order {
            let n = &nodes[i];
            let start = (n.cluster as usize - 2) * CLUSTER;
            let ptr = n.data.as_ref().map(|d| d.as_ptr()).unwrap_or(core::ptr::null());
            regions.push((start, n.size, ptr));
        }

        // Leak the file buffers so the pointers stay valid.
        for n in nodes.iter_mut() {
            if let Some(d) = n.data.take() {
                let _ = Box::leak(d);
            }
        }

        Some(Fat16 {
            meta,
            regions,
            data_area_start: data_start * SECTOR,
            total_sectors: total_sectors as u64,
            volume_id,
        })
    }

    /// Copy `size` bytes starting at sector `lba` into `buf`, zero-filling any
    /// part of the volume that is not backed by a file (cluster padding).
    pub fn read(&self, lba: u64, size: usize, buf: *mut u8) -> usize {
        let byte = lba as usize * SECTOR;
        let volume_bytes = self.total_sectors as usize * SECTOR;
        if byte >= volume_bytes {
            return 0;
        }
        let n = core::cmp::min(size, volume_bytes - byte);
        unsafe { core::ptr::write_bytes(buf, 0, n) };

        if byte < self.meta.len() {
            let avail = core::cmp::min(n, self.meta.len() - byte);
            unsafe { core::ptr::copy_nonoverlapping(self.meta.as_ptr().add(byte), buf, avail) };
        }
        // Overlay file data.
        let data_off = byte.saturating_sub(self.data_area_start);
        self.read_data(data_off, n, buf);
        n
    }

    fn read_data(&self, offset: usize, size: usize, buf: *mut u8) -> usize {
        let mut done = 0usize;
        for (start, len, ptr) in &self.regions {
            if ptr.is_null() || *len == 0 {
                continue;
            }
            let end = start + len;
            let want_start = offset + done;
            if want_start < *start || want_start >= end {
                continue;
            }
            let within = want_start - start;
            let n = core::cmp::min(size - done, len - within);
            unsafe { core::ptr::copy_nonoverlapping(ptr.add(within), buf.add(done), n) };
            done += n;
            if done >= size {
                break;
            }
        }
        done
    }
}

// ---------------------------------------------------------------------------
// EFI_BLOCK_IO_PROTOCOL over the image
// ---------------------------------------------------------------------------

use core::ffi::c_void;
use uefi::boot;
use uefi::prelude::*;
use uefi::{guid, Guid, Identify};

const BLOCK_IO_GUID: Guid = guid!("964e5b21-6459-11d2-8e39-00a0c969723b");
const DISK_GUID: Guid = guid!("5f7a1c63-9d2b-4b1e-8f0a-6b1d2e3c4a52");

#[repr(C)]
struct Media {
    media_id: u32,
    removable: u8,
    media_present: u8,
    logical_partition: u8,
    read_only: u8,
    write_caching: u8,
    block_size: u32,
    io_align: u32,
    last_block: u64,
}

#[repr(C)]
struct BlockIo {
    revision: u64,
    media: *mut Media,
    reset: unsafe extern "efiapi" fn(*mut Self, u8) -> Status,
    read_blocks: unsafe extern "efiapi" fn(*mut Self, u32, u64, usize, *mut c_void) -> Status,
    write_blocks: unsafe extern "efiapi" fn(*mut Self, u32, u64, usize, *const c_void) -> Status,
    flush_blocks: unsafe extern "efiapi" fn(*mut Self) -> Status,
}

static mut DISK_IMAGE: *const Fat16 = core::ptr::null();
static mut DISK_MEDIA_ID: u32 = 0;
static mut READ_COUNT: u64 = 0;
unsafe extern "efiapi" fn bio_reset(_this: *mut BlockIo, _extended: u8) -> Status {
    Status::SUCCESS
}

unsafe extern "efiapi" fn bio_read(
    this: *mut BlockIo,
    media_id: u32,
    lba: u64,
    size: usize,
    buffer: *mut c_void,
) -> Status {
    let media = unsafe { &*(*this).media };
    if media_id != media.media_id {
        return Status::MEDIA_CHANGED;
    }
    if buffer.is_null() || size % media.block_size as usize != 0 {
        return Status::INVALID_PARAMETER;
    }
    let blocks = (size / media.block_size as usize) as u64;
    if lba + blocks > media.last_block + 1 {
        return Status::INVALID_PARAMETER;
    }
    unsafe {
        let c = READ_COUNT;
        READ_COUNT = c + 1;
        if c < 60 || c % 20000 == 0 {
            let _ = uefi::println!("blk[{c}]: lba={lba} size={size} media_id={media_id:#x}");
        }
    }
    let img = unsafe { DISK_IMAGE };
    if img.is_null() {
        return Status::NOT_READY;
    }
    unsafe { &*img }.read(lba, size, buffer as *mut u8);
    Status::SUCCESS
}

unsafe extern "efiapi" fn bio_write(
    _this: *mut BlockIo,
    _media_id: u32,
    _lba: u64,
    _size: usize,
    _buffer: *const c_void,
) -> Status {
    Status::WRITE_PROTECTED
}

unsafe extern "efiapi" fn bio_flush(_this: *mut BlockIo) -> Status {
    Status::SUCCESS
}

#[repr(transparent)]
struct BlockIoWrap(BlockIo);
unsafe impl uefi::Identify for BlockIoWrap {
    const GUID: Guid = BLOCK_IO_GUID;
}
impl uefi::proto::Protocol for BlockIoWrap {}

/// Publish the image as a Block I/O disk with an `HD()` device path.
pub fn install(img: Fat16) -> uefi::Result<Handle> {
    let img = Box::leak(Box::new(img));
    unsafe {
        DISK_IMAGE = img as *const Fat16;
        DISK_MEDIA_ID = img.volume_id;
    }
    let total = img.total_sectors;
    let volume_id = img.volume_id;

    let media = Box::leak(Box::new(Media {
        media_id: volume_id,
        removable: 1,
        media_present: 1,
        logical_partition: 0,
        read_only: 1,
        write_caching: 0,
        block_size: 512,
        io_align: 1,
        last_block: total.saturating_sub(1),
    }));

    let io = Box::leak(Box::new(BlockIo {
        revision: 0x0001_0000,
        media,
        reset: bio_reset,
        read_blocks: bio_read,
        write_blocks: bio_write,
        flush_blocks: bio_flush,
    }));

    // Device path: vendor node (identifies the device) + HD() (so Windows sees
    // a disk with a partition).
    let mut dp_buf: Vec<u8> = Vec::new();
    {
        let mut builder = uefi::proto::device_path::build::DevicePathBuilder::with_vec(&mut dp_buf);
        builder
            .push(&uefi::proto::device_path::build::hardware::Vendor {
                vendor_guid: DISK_GUID,
                vendor_defined_data: &[],
            })
            .map_err(|_| Status::INVALID_PARAMETER)?
            .push(&uefi::proto::device_path::build::media::HardDrive {
                partition_number: 1,
                partition_start: 0,
                partition_size: total,
                partition_signature:
                    uefi::proto::device_path::media::PartitionSignature::Mbr(
                        volume_id.to_le_bytes(),
                    ),
                partition_format: uefi::proto::device_path::media::PartitionFormat::MBR,
            })
            .map_err(|_| Status::INVALID_PARAMETER)?
            .finalize()
            .map_err(|_| Status::INVALID_PARAMETER)?;
    }

    let handle = unsafe {
        boot::install_protocol_interface(
            None,
            &uefi::proto::device_path::DevicePath::GUID,
            dp_buf.as_ptr() as *const c_void,
        )
    }?;
    unsafe {
        boot::install_protocol_interface(Some(handle), &BLOCK_IO_GUID, (io as *mut BlockIo).cast())?;
    }
    Ok(handle)
}

/// Device path for `guest_path` on the disk device (vendor + HD + file path).
pub fn file_device_path(volume_id: u32, total: u64, guest_path: &str) -> Option<Vec<u8>> {
    let mut path16: Vec<u16> = guest_path.encode_utf16().collect();
    path16.push(0);
    let cstr = uefi::CStr16::from_u16_with_nul(&path16).ok()?;
    let mut buf: Vec<u8> = Vec::new();
    {
        let mut builder = uefi::proto::device_path::build::DevicePathBuilder::with_vec(&mut buf);
        builder
            .push(&uefi::proto::device_path::build::hardware::Vendor {
                vendor_guid: DISK_GUID,
                vendor_defined_data: &[],
            })
            .ok()?
            .push(&uefi::proto::device_path::build::media::HardDrive {
                partition_number: 1,
                partition_start: 0,
                partition_size: total,
                partition_signature:
                    uefi::proto::device_path::media::PartitionSignature::Mbr(
                        volume_id.to_le_bytes(),
                    ),
                partition_format: uefi::proto::device_path::media::PartitionFormat::MBR,
            })
            .ok()?
            .push(&uefi::proto::device_path::build::media::FilePath { path_name: cstr })
            .ok()?
            .finalize()
            .ok()?;
    }
    Some(buf)
}

/// Load `image` with a device path on the FAT disk, then point its LoadedImage
/// at that disk so Windows can mount it.
pub fn load_from(
    disk: Handle,
    image: &[u8],
    guest_path: &str,
    parent: Handle,
    volume_id: u32,
    total_sectors: u64,
) -> uefi::Result<Handle> {
    let dp_buf = file_device_path(volume_id, total_sectors, guest_path)
        .ok_or(Status::INVALID_PARAMETER)?;
    let dp_ptr = dp_buf.as_ptr() as *mut c_void;
    let _ = Box::leak(dp_buf.into_boxed_slice());

    let child = boot::load_image(
        parent,
        boot::LoadImageSource::FromBuffer {
            buffer: image,
            file_path: None,
        },
    )?;
    unsafe {
        crate::vfs::patch_loaded_image(child, disk, dp_ptr, parent);
    }
    Ok(child)
}
