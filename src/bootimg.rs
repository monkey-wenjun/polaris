//! `polaris boot install` - build the self-contained graphical EFI menu.
//!
//! Each bootable entry becomes an iPXE EFI image with its script compiled in.
//! All of those images (plus the menu title) are packed into a single blob that
//! the `polaris-boot` UEFI app embeds at build time, so the finished .efi needs
//! no filesystem and no network of its own.

use crate::model::{Entry, Kind, Library};
use anyhow::{bail, Context, Result};
use std::path::PathBuf;
use std::process::Command;

const PACK_MAGIC: &[u8; 4] = b"POLB";
const PACK_VERSION: u32 = 4;

/// One menu entry for the pack.
pub enum PackEntry {
    Linux {
        label: String,
        cmdline: String,
        kernel: String,
        initrds: Vec<String>,
    },
    /// Legacy pack tag 1: the graphical menu now ships Linux entries only,
    /// but `polaris-boot` still parses this variant so old packs keep working.
    #[allow(dead_code)]
    Windows { label: String, media: String },
}

/// Serialise the app's payload pack (version 4: Linux + Windows entries).
pub fn build_pack(title: &str, server: [u8; 4], items: &[PackEntry]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(PACK_MAGIC);
    out.extend_from_slice(&PACK_VERSION.to_le_bytes());
    let t = title.as_bytes();
    out.extend_from_slice(&(t.len() as u16).to_le_bytes());
    out.extend_from_slice(t);
    out.extend_from_slice(&server);
    out.extend_from_slice(&(items.len() as u16).to_le_bytes());
    for item in items {
        match item {
            PackEntry::Linux {
                label,
                cmdline,
                kernel,
                initrds,
            } => {
                out.push(0);
                let l = label.as_bytes();
                out.extend_from_slice(&(l.len() as u16).to_le_bytes());
                out.extend_from_slice(l);
                let c = cmdline.as_bytes();
                out.extend_from_slice(&(c.len() as u16).to_le_bytes());
                out.extend_from_slice(c);
                let k = kernel.as_bytes();
                out.extend_from_slice(&(k.len() as u16).to_le_bytes());
                out.extend_from_slice(k);
                out.extend_from_slice(&(initrds.len() as u16).to_le_bytes());
                for i in initrds {
                    let b = i.as_bytes();
                    out.extend_from_slice(&(b.len() as u16).to_le_bytes());
                    out.extend_from_slice(b);
                }
            }
            PackEntry::Windows { label, media } => {
                out.push(1);
                let l = label.as_bytes();
                out.extend_from_slice(&(l.len() as u16).to_le_bytes());
                out.extend_from_slice(l);
                let m = media.as_bytes();
                out.extend_from_slice(&(m.len() as u16).to_le_bytes());
                out.extend_from_slice(m);
            }
        }
    }
    out
}

fn server_ip(base: &str) -> Result<[u8; 4]> {
    let host = base
        .split_once("://")
        .map(|(_, r)| r)
        .unwrap_or(base)
        .split('/')
        .next()
        .unwrap_or("")
        .split(':')
        .next()
        .unwrap_or("");
    let mut ip = [0u8; 4];
    let mut n = 0;
    for part in host.split('.') {
        if n >= 4 {
            break;
        }
        ip[n] = part
            .parse()
            .with_context(|| format!("`{host}` is not an IPv4 address"))?;
        n += 1;
    }
    if n != 4 {
        bail!("`{host}` is not an IPv4 address (the loader needs a literal server IP)");
    }
    Ok(ip)
}

fn boot_src_dir() -> PathBuf {
    if let Ok(p) = std::env::var("POLARIS_BOOT_SRC") {
        return PathBuf::from(p);
    }
    let mut cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    for _ in 0..4 {
        let cand = cwd.join("boot").join("Cargo.toml");
        if cand.is_file() {
            return cwd.join("boot");
        }
        if !cwd.pop() {
            break;
        }
    }
    PathBuf::from("boot")
}

fn run(cmd: &mut Command) -> Result<()> {
    let status = cmd
        .status()
        .with_context(|| format!("spawn {:?}", cmd.get_program()))?;
    if !status.success() {
        bail!("{:?} failed ({status})", cmd.get_program());
    }
    Ok(())
}

pub struct Report {
    pub efi: PathBuf,
    pub entries: usize,
    pub built: usize,
}

/// Pack the Linux entries into the UEFI app and deploy it under <root>/boot.
pub fn install(lib: &mut Library) -> Result<Report> {
    let root = lib.root();
    let out_dir = root.join("boot");
    std::fs::create_dir_all(&out_dir)?;

    let mut items: Vec<PackEntry> = Vec::new();
    for e in lib.entries.iter().filter(|e| e.enabled) {
        match e.kind {
            Kind::Linux => {
                let kernel = e
                    .kernel
                    .clone()
                    .with_context(|| format!("`{}`: linux entry without kernel", e.id))?;
                items.push(PackEntry::Linux {
                    label: e.label.clone(),
                    cmdline: e.cmdline.clone(),
                    kernel,
                    initrds: e.initrd.clone(),
                });
            }
            // Windows stays in the iPXE/wimboot menu: Windows' bootmgr needs
            // wimboot's patching, which this loader does not implement.
            Kind::Windows => {}
            _ => {}
        }
    }
    if items.is_empty() {
        bail!("no bootable entries to put in the graphical menu");
    }

    let server = server_ip(&lib.server.http_base)?;
    // The firmware TFTP server only serves files under its own root. Hard-link
    // the kernels into that tree so no dnsmasq change is needed (same inode,
    // zero extra space).
    if let Some(tftp) = root.parent().map(|p| p.join("tftp")) {
        for e in lib
            .entries
            .iter()
            .filter(|e| e.enabled && e.kind == Kind::Linux)
        {
            for rel in e.kernel.iter().chain(e.initrd.iter()) {
                let src = root.join(rel.trim_start_matches('/'));
                let dst = tftp.join(rel.trim_start_matches('/'));
                if let Some(parent) = dst.parent() {
                    let _ = std::fs::create_dir_all(parent);
                }
                if src.is_file() && !dst.exists() {
                    if std::fs::hard_link(&src, &dst).is_err() {
                        let _ = std::fs::copy(&src, &dst);
                    }
                }
            }
        }
    }

    let pack = build_pack(&lib.server.title, server, &items);
    let boot_src = boot_src_dir();
    if !boot_src.join("Cargo.toml").is_file() {
        bail!(
            "cannot find the polaris-boot sources (set POLARIS_BOOT_SRC); looked in {}",
            boot_src.display()
        );
    }
    std::fs::write(boot_src.join("assets").join("pack.bin"), &pack)?;

    run(Command::new("cargo").current_dir(&boot_src).args([
        "build",
        "--release",
        "--target",
        "x86_64-unknown-uefi",
        "--bin",
        "polaris-boot",
    ]))?;

    let built_efi = boot_src.join("target/x86_64-unknown-uefi/release/polaris-boot.efi");
    let dest = out_dir.join("polaris-boot.efi");
    std::fs::copy(&built_efi, &dest).with_context(|| format!("copy {}", built_efi.display()))?;

    // Make the iPXE menu point at it.
    let entry = Entry {
        id: "graphical".into(),
        label: format!("Graphical boot menu  (Linux only, {} entries)", items.len()),
        group: "Menu".into(),
        kind: Kind::Chain,
        enabled: true,
        kernel: None,
        initrd: Vec::new(),
        cmdline: String::new(),
        wimboot: None,
        files: Vec::new(),
        url: Some(format!(
            "{}/boot/polaris-boot.efi",
            lib.server.http_base.trim_end_matches('/')
        )),
        script: None,
        source: Some("boot install".into()),
        iso: None,
    };
    lib.entries.retain(|e| e.id != "graphical");
    lib.entries.insert(0, entry);
    if !lib.group_order.iter().any(|g| g == "Menu") {
        lib.group_order.insert(0, "Menu".into());
    }

    Ok(Report {
        efi: dest,
        entries: items.len(),
        built: 0,
    })
}
