//! Per-entry iPXE stubs.
//!
//! GRUB's EFI linux loader only accepts 64-bit kernels, while wimboot (the
//! Windows PE loader) is a 32-bit bzImage, so GRUB cannot boot Windows by
//! itself. Instead we build a small iPXE EFI image per Windows entry with the
//! boot script embedded, and GRUB chainloads that. iPXE then does what it is
//! good at: DHCP + HTTP fetch of wimboot/boot.wim.
//!
//! Builds are cached by script hash; a cold build is ~20s plus a one-off
//! `git clone` of the iPXE tree.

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

fn have_git() -> bool {
    Command::new("git")
        .arg("--version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

/// Clone iPXE on first use. Returns the source directory.
pub fn ensure_source() -> Result<PathBuf> {
    let dir = source_dir();
    if dir.join("src").join("Makefile").is_file() {
        return Ok(dir);
    }
    if !have_git() {
        bail!("git is required to fetch the iPXE sources ({})", dir.display());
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
        .context("run git clone")?;
    if !status.success() {
        bail!("git clone {} failed", IPXE_REPO);
    }
    Ok(dir)
}

fn hash_of(script: &str) -> String {
    let mut h = DefaultHasher::new();
    script.hash(&mut h);
    format!("{:016x}", h.finish())
}

/// Build (or reuse) an iPXE EFI image with `script` embedded, at `dest`.
pub fn build_stub(src: &Path, script: &str, dest: &Path) -> Result<bool> {
    let want = hash_of(script);
    let stamp = dest.with_extension("hash");
    if dest.is_file() {
        if let Ok(prev) = std::fs::read_to_string(&stamp) {
            if prev.trim() == want {
                return Ok(false); // cached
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
        .context("run make (is gcc/binutils/perl installed?)")?;

    if !out.status.success() {
        let tail = String::from_utf8_lossy(&out.stderr);
        let tail: String = tail.lines().rev().take(12).collect::<Vec<_>>().join("\n");
        bail!("iPXE build failed:\n{tail}");
    }

    let built = build_dir.join("bin-x86_64-efi/ipxe.efi");
    std::fs::copy(&built, dest)
        .with_context(|| format!("copy {} -> {}", built.display(), dest.display()))?;
    std::fs::write(&stamp, &want)?;
    let _ = std::fs::remove_file(&embed);
    Ok(true)
}
