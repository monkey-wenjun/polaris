//! Minimal read-only ISO9660 (+ Joliet) reader.
//!
//! We only need it to find a kernel and an initrd inside an installer ISO and
//! stream them out, so there is no need for Rock Ridge, multi-session or UDF.

use anyhow::{anyhow, bail, Context, Result};
use std::collections::HashMap;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;

const SECTOR: u64 = 2048;
const MAX_DEPTH: usize = 8;

#[derive(Clone, Debug)]
pub struct Record {
    pub name: String,
    pub lba: u32,
    pub size: u64,
    pub is_dir: bool,
}

pub struct Iso {
    file: File,
    block: u64,
    joliet: bool,
    files: HashMap<String, Record>,
    volume_id: String,
}

fn le16(b: &[u8], off: usize) -> u16 {
    u16::from_le_bytes([b[off], b[off + 1]])
}

fn le32(b: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([b[off], b[off + 1], b[off + 2], b[off + 3]])
}

fn both32(b: &[u8], off: usize) -> u32 {
    // Both-endian: little endian copy first, big endian copy second.
    // Trust the little endian half.
    le32(b, off)
}

fn parse_record(buf: &[u8], joliet: bool) -> Option<Record> {
    if buf.len() < 34 {
        return None;
    }
    let len = buf[0] as usize;
    if len < 34 || len > buf.len() {
        return None;
    }
    let lba = both32(buf, 2);
    let size = both32(buf, 10) as u64;
    let is_dir = buf[25] & 0x02 != 0;
    let name_len = buf[32] as usize;
    if 33 + name_len > len {
        return None;
    }
    let raw = &buf[33..33 + name_len];
    let name = if raw.len() == 1 && (raw[0] == 0 || raw[0] == 1) {
        // In Joliet these are still single bytes, not UCS-2.
        if raw[0] == 0 { ".".to_string() } else { "..".to_string() }
    } else if joliet {
        let units: Vec<u16> = raw
            .chunks_exact(2)
            .map(|c| u16::from_be_bytes([c[0], c[1]]))
            .collect();
        String::from_utf16_lossy(&units)
    } else {
        String::from_utf8_lossy(raw).to_string()
    };
    let name = clean_name(&name, is_dir);
    Some(Record { name, lba, size, is_dir })
}

fn clean_name(name: &str, is_dir: bool) -> String {
    // ISO9660 encodes the "." and ".." entries as single 0x00/0x01 bytes.
    if name == "\u{0}" {
        return ".".to_string();
    }
    if name == "\u{1}" {
        return "..".to_string();
    }
    let mut n = name.to_string();
    if let Some(pos) = n.rfind(';') {
        n.truncate(pos);
    }
    // ISO9660 pads names; "VMLINUZ." and "vmlinuz" are the same file.
    while n.ends_with('.') {
        n.pop();
    }
    let _ = is_dir;
    n
}

impl Iso {
    pub fn open(path: &Path) -> Result<Self> {
        let mut file =
            File::open(path).with_context(|| format!("open ISO {}", path.display()))?;
        let total = file.metadata()?.len();
        if total < 17 * SECTOR {
            bail!("{} is too small to be an ISO image", path.display());
        }

        let mut pvd: Option<[u8; 2048]> = None;
        let mut sup: Option<[u8; 2048]> = None;
        let mut volume_id = String::new();

        for i in 0..16u64 {
            let mut buf = [0u8; 2048];
            file.seek(SeekFrom::Start((16 + i) * SECTOR))?;
            if file.read_exact(&mut buf).is_err() {
                break;
            }
            match buf[0] {
                0xFF => break, // terminator
                0x01 => {
                    // Volume identifier: 32 ASCII bytes at offset 40 (space padded).
                    volume_id = String::from_utf8_lossy(&buf[40..72]).trim().to_string();
                    pvd = Some(buf);
                }
                0x02 => {
                    // Joliet UCS-2 escape sequence.
                    if buf[88] == b'%' && buf[89] == b'/' && (buf[90] == b'E' || buf[90] == b'@' || buf[90] == b'C') {
                        sup = Some(buf);
                    }
                }
                _ => {}
            }
        }

        let (desc, joliet) = match (sup, pvd) {
            (Some(s), _) => (s, true),
            (None, Some(p)) => (p, false),
            (None, None) => bail!("{} has no ISO9660 volume descriptor", path.display()),
        };

        let block = le16(&desc, 128) as u64;
        if block == 0 || block > 8192 {
            bail!("{} has an implausible logical block size", path.display());
        }
        let root = parse_record(&desc[156..], joliet)
            .ok_or_else(|| anyhow!("{} has no root directory record", path.display()))?;

        let mut iso = Iso {
            file,
            block,
            joliet,
            files: HashMap::new(),
            volume_id,
        };
        iso.walk(&root)?;
        Ok(iso)
    }

    pub fn volume_id(&self) -> &str {
        &self.volume_id
    }

    pub fn joliet(&self) -> bool {
        self.joliet
    }

    pub fn len(&self) -> usize {
        self.files.len()
    }

    fn read_dir(&mut self, rec: &Record) -> Result<Vec<Record>> {
        let mut data = vec![0u8; rec.size as usize];
        self.file
            .seek(SeekFrom::Start(rec.lba as u64 * self.block))?;
        self.file.read_exact(&mut data)?;

        let mut out = Vec::new();
        let mut pos = 0usize;
        while pos < data.len() {
            let len = data[pos] as usize;
            if len == 0 {
                // Jump to the next sector boundary.
                let next = (pos / SECTOR as usize + 1) * SECTOR as usize;
                if next <= pos {
                    break;
                }
                pos = next;
                continue;
            }
            if let Some(r) = parse_record(&data[pos..], self.joliet) {
                out.push(r);
            }
            pos += len;
        }
        Ok(out)
    }

    fn walk(&mut self, root: &Record) -> Result<()> {
        let mut stack: Vec<(String, Record, usize)> = vec![("".to_string(), root.clone(), 0)];
        while let Some((prefix, dir, depth)) = stack.pop() {
            if depth >= MAX_DEPTH {
                continue;
            }
            let children = self.read_dir(&dir)?;
            for child in children {
                if child.name.is_empty() || child.name == "." || child.name == ".." {
                    continue;
                }
                let path = if prefix.is_empty() {
                    format!("/{}", child.name)
                } else {
                    format!("{prefix}/{}", child.name)
                };
                if child.is_dir {
                    stack.push((path.clone(), child.clone(), depth + 1));
                }
                self.files.insert(path, child);
            }
        }
        Ok(())
    }

    /// Case-insensitive lookup, `/a/b` and `a/b` are equivalent.
    pub fn find(&self, path: &str) -> Option<&Record> {
        let want = normalise_path(path);
        self.files
            .get(&want)
            .or_else(|| {
                self.files
                    .iter()
                    .find(|(k, _)| k.eq_ignore_ascii_case(&want))
                    .map(|(_, v)| v)
            })
    }

    pub fn paths(&self) -> impl Iterator<Item = (&String, &Record)> {
        self.files.iter()
    }

    pub fn copy_to(&mut self, path: &str, dst: &Path) -> Result<u64> {
        let rec = self
            .find(path)
            .ok_or_else(|| anyhow!("{path} not found in ISO"))?
            .clone();
        if rec.is_dir {
            bail!("{path} is a directory");
        }
        if let Some(parent) = dst.parent() {
            std::fs::create_dir_all(parent)?;
        }
        self.file
            .seek(SeekFrom::Start(rec.lba as u64 * self.block))?;
        let mut out = File::create(dst)
            .with_context(|| format!("create {}", dst.display()))?;
        let mut limited = (&mut self.file).take(rec.size);
        let copied = io::copy(&mut limited, &mut out)?;
        Ok(copied)
    }

    /// Copy a whole subtree (used for archiso, which needs the `arch/` tree).
    pub fn copy_tree(&mut self, dir: &str, dst_root: &Path) -> Result<usize> {
        let base = normalise_path(dir);
        let records: Vec<(String, Record)> = self
            .files
            .iter()
            .filter(|(k, _)| k.starts_with(&(base.clone() + "/")))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        let mut count = 0usize;
        for (path, rec) in records {
            if rec.is_dir {
                continue;
            }
            let rel = path.trim_start_matches(&(base.clone() + "/"));
            let dst = dst_root.join(rel);
            self.copy_to(&path, &dst)?;
            count += 1;
        }
        Ok(count)
    }
}

fn normalise_path(path: &str) -> String {
    let p = path.replace('\\', "/");
    let p = p.trim_start_matches('/');
    format!("/{p}")
}
