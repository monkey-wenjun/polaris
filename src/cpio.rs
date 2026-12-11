//! CPIO (newc) writer.
//!
//! GRUB hands wimboot a single `initrd` blob, while wimboot expects the usual
//! iPXE layout: a CPIO archive holding the WIM plus the WinPE tweaks. iPXE can
//! build that archive on the fly, GRUB cannot, so we prebuild it once next to
//! the entry and serve it as one file.

use anyhow::{Context, Result};
use std::fs::File;
use std::io::{BufWriter, Read, Write};
use std::path::{Path, PathBuf};

struct Entry<'a> {
    name: &'a str,
    path: &'a Path,
}

fn pad_to(out: &mut impl Write, n: usize) -> Result<()> {
    let pad = (4 - (n % 4)) % 4;
    if pad > 0 {
        out.write_all(&[0u8; 4][..pad])?;
    }
    Ok(())
}

fn write_header(out: &mut impl Write, name: &str, size: u64, ino: u32) -> Result<()> {
    let name_len = name.len() + 1;
    let mut header = String::with_capacity(110);
    header.push_str("070701");
    for field in [
        ino as u64,
        0o100644, // mode: regular file, rw-r--r--
        0,        // uid
        0,        // gid
        1,        // nlink
        0,        // mtime
        size,
        0, // devmajor
        0, // devminor
        0, // rdevmajor
        0, // rdevminor
        name_len as u64,
        0, // check
    ] {
        header.push_str(&format!("{field:08X}"));
    }
    out.write_all(header.as_bytes())?;
    out.write_all(name.as_bytes())?;
    out.write_all(&[0])?;
    pad_to(out, 110 + name_len)?;
    Ok(())
}

/// Write a newc CPIO containing `files`, streaming their contents.
pub fn build(dest: &Path, files: &[(&str, PathBuf)]) -> Result<u64> {
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = dest.with_extension("cpio.tmp");
    let mut out = BufWriter::new(
        File::create(&tmp).with_context(|| format!("create {}", tmp.display()))?,
    );
    let mut written = 0u64;

    for (idx, (name, path)) in files.iter().enumerate() {
        let meta = std::fs::metadata(path)
            .with_context(|| format!("stat {}", path.display()))?;
        write_header(&mut out, name, meta.len(), (idx + 1) as u32)?;
        let mut f = File::open(path).with_context(|| format!("open {}", path.display()))?;
        let mut buf = vec![0u8; 1 << 20];
        loop {
            let n = f.read(&mut buf)?;
            if n == 0 {
                break;
            }
            out.write_all(&buf[..n])?;
            written += n as u64;
        }
        pad_to(&mut out, meta.len() as usize)?;
    }

    // Trailer entry.
    write_header(&mut out, "TRAILER!!!", 0, 0)?;
    out.flush()?;
    drop(out);
    std::fs::rename(&tmp, dest).with_context(|| format!("rename into {}", dest.display()))?;
    Ok(written)
}

/// Build `<root>/win/<id>/payload.cpio` for a window entry, if needed.
pub fn ensure_windows_payload(
    root: &Path,
    entry_id: &str,
    files: &[(&str, PathBuf)],
) -> Result<PathBuf> {
    let dest = root.join("win").join(entry_id).join("payload.cpio");
    let newest = files
        .iter()
        .filter_map(|(_, p)| std::fs::metadata(p).ok().and_then(|m| m.modified().ok()))
        .max();
    let current = std::fs::metadata(&dest).ok().and_then(|m| m.modified().ok());
    let fresh = match (newest, current) {
        (Some(n), Some(c)) => c >= n,
        (Some(_), None) => false,
        (None, _) => dest.is_file(),
    };
    if fresh {
        return Ok(dest);
    }
    build(&dest, files)?;
    Ok(dest)
}

/// Files a Windows entry needs inside the CPIO, in load order.
pub fn windows_files(entry: &crate::model::Entry, root: &Path) -> Vec<(&'static str, PathBuf)> {
    entry
        .files
        .iter()
        .map(|f| {
            // dest lives for the entry, but `build` wants &str; leak is fine here
            // because entries are few and process lifetime is short.
            let dest: &'static str = Box::leak(f.dest.clone().into_boxed_str());
            (dest, root.join(f.src.trim_start_matches('/')))
        })
        .collect()
}
