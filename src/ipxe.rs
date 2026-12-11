//! Build per-entry iPXE EFI images with the boot script compiled in.
//!
//! Used by `polaris boot install`: each menu entry becomes a small iPXE
//! binary that already knows what to fetch, so the graphical menu only has to
//! LoadImage() it.

use anyhow::{bail, Context, Result};
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::process::Command;

pub const IPXE_REPO: &str = "https://github.com/ipxe/ipxe.git";

fn cache_root() -> PathBuf {
    if let Ok(p) = std::env::var("POLARIS_CACHE") {
        return PathBuf::from(p);
    }
    let home = std::env::var("HOME").unwrap_or_else(|_| "/tmp".into());
    PathBuf::from(home).join(".cache").join("polaris")
}

pub fn source_dir() -> PathBuf {
    if let Ok(p) = std::env::var("POLARIS_IPXE_SRC") {
        return PathBuf::from(p);
    }
    cache_root().join("ipxe")
}

/// Clone iPXE on first use.
pub fn ensure_source() -> Result<PathBuf> {
    let dir = source_dir();
    if dir.join("src").join("Makefile").is_file() {
        return Ok(dir);
    }
    if let Some(parent) = dir.parent() {
        std::fs::create_dir_all(parent)?;
    }
    eprintln!("fetching iPXE sources into {} ...", dir.display());
    let status = Command::new("git")
        .arg("clone")
        .arg("--depth")
        .arg("1")
        .arg("--quiet")
        .arg(IPXE_REPO)
        .arg(&dir)
        .status()
        .context("run git clone (is git installed?)")?;
    if !status.success() {
        bail!("git clone {IPXE_REPO} failed");
    }
    Ok(dir)
}

fn hash_of(script: &str) -> String {
    let mut h = DefaultHasher::new();
    script.hash(&mut h);
    format!("{:016x}", h.finish())
}

/// Build (or reuse) an iPXE EFI image with `script` embedded.
/// Returns true when a build actually happened.
pub fn build_stub(src: &Path, script: &str, dest: &Path) -> Result<bool> {
    let want = hash_of(script);
    let stamp = dest.with_extension("hash");
    if dest.is_file() {
        if let Ok(prev) = std::fs::read_to_string(&stamp) {
            if prev.trim() == want {
                return Ok(false);
            }
        }
    }
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let build_dir = src.join("src");
    let embed = src.join(format!("embed-{want}.ipxe"));
    std::fs::write(&embed, script)?;

    let jobs = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(2)
        .to_string();
    let out = Command::new("make")
        .current_dir(&build_dir)
        .arg("-j")
        .arg(jobs)
        .arg("bin-x86_64-efi/ipxe.efi")
        .arg(format!("EMBED={}", embed.display()))
        .output()
        .context("run make (needs gcc, binutils, perl, mtools)")?;
    if !out.status.success() {
        let tail: String = String::from_utf8_lossy(&out.stderr)
            .lines()
            .rev()
            .take(12)
            .collect::<Vec<_>>()
            .join("\n");
        bail!("iPXE build failed:\n{tail}");
    }
    let built = build_dir.join("bin-x86_64-efi/ipxe.efi");
    std::fs::copy(&built, dest)
        .with_context(|| format!("copy {} -> {}", built.display(), dest.display()))?;
    std::fs::write(&stamp, &want)?;
    let _ = std::fs::remove_file(&embed);
    Ok(true)
}
