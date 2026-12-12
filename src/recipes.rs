//! Distro recipes: how to turn "an ISO on disk" into "kernel + initrd + cmdline".

use crate::iso::Iso;

#[derive(Debug, Clone)]
pub struct Recipe {
    pub distro: &'static str,
    /// Path inside the ISO.
    pub kernel: String,
    /// Paths inside the ISO.
    pub initrd: Vec<String>,
    /// iPXE cmdline; `{base}` and `{iso}` are substituted at import time.
    pub cmdline: &'static str,
    /// A directory inside the ISO that must be copied out as a tree
    /// (archiso keeps its squashfs next to the kernels).
    pub extract_tree: Option<&'static str>,
}

impl Recipe {
    pub fn label(&self, volume: &str) -> String {
        let vol = volume.trim();
        match self.distro {
            "debian" => format!("Debian / Debian-based  ({vol})"),
            "arch" => "Arch Linux  (install / live)".to_string(),
            "fedora" => format!("Fedora / RHEL  ({vol})"),
            "opensuse" => format!("openSUSE  ({vol})"),
            "alpine" => format!("Alpine Linux  ({vol})"),
            "ubuntu" => format!("Ubuntu  ({vol})"),
            _ => {
                if vol.is_empty() {
                    "Linux installer".to_string()
                } else {
                    vol.to_string()
                }
            }
        }
    }
}

fn first_existing(iso: &Iso, candidates: &[&str]) -> Option<String> {
    candidates
        .iter()
        .find(|p| iso.find(p).map(|r| !r.is_dir).unwrap_or(false))
        .map(|p| p.to_string())
}

/// Look for `dir/initrd*` next to a kernel found at `dir/vmlinuz*`.
fn initrd_in(dir: &str, iso: &Iso) -> Vec<String> {
    let wanted = [
        "initrd.gz",
        "initrd.img",
        "initrd",
        "initramfs.img",
        "initramfs.gz",
    ];
    for name in wanted {
        let p = format!("{dir}/{name}");
        if iso.find(&p).map(|r| !r.is_dir).unwrap_or(false) {
            return vec![p];
        }
    }
    // Any `initrd*` / `initramfs*` living next to the kernel (archiso uses
    // initramfs-linux.img, other distros add a fallback image).
    let mut found: Vec<String> = iso
        .paths()
        .filter(|(p, r)| !r.is_dir && parent(p).eq_ignore_ascii_case(dir) && (is_initrd(p)))
        .map(|(p, _)| p.clone())
        .collect();
    found.sort();
    found.truncate(2);
    found
}

pub fn detect(iso: &Iso) -> Option<Recipe> {
    // Arch: kernels live under arch/boot/x86_64 and the squashfs needs the
    // whole `arch/` tree served over HTTP.
    if let Some(kernel) = first_existing(
        iso,
        &[
            "/arch/boot/x86_64/vmlinuz-linux",
            "/arch/boot/vmlinuz-linux",
        ],
    ) {
        let dir = kernel
            .rsplit_once('/')
            .map(|(d, _)| d)
            .unwrap_or("/arch/boot");
        let initrd = initrd_in(dir, iso);
        if !initrd.is_empty() {
            return Some(Recipe {
                distro: "arch",
                kernel,
                initrd,
                cmdline: "archisobasedir=arch archiso_http_srv={base}/archiso/{id}/ copytoram=n",
                extract_tree: Some("arch"),
            });
        }
    }

    // Debian installer (netinst / full DVD / fnOS which reuses the layout).
    for dir in ["/install.amd", "/install", "/install.amd/gtk"] {
        let kernel = format!("{dir}/vmlinuz");
        if iso.find(&kernel).map(|r| !r.is_dir).unwrap_or(false) {
            let initrd = initrd_in(dir, iso);
            if !initrd.is_empty() {
                return Some(Recipe {
                    distro: "debian",
                    kernel,
                    initrd,
                    cmdline: "",
                    extract_tree: None,
                });
            }
        }
    }

    // Ubuntu live / casper based images.
    if let Some(kernel) = first_existing(iso, &["/casper/vmlinuz"]) {
        let initrd = first_existing(
            iso,
            &["/casper/initrd", "/casper/initrd.lz", "/casper/initrd.gz"],
        )
        .into_iter()
        .collect::<Vec<_>>();
        if !initrd.is_empty() {
            return Some(Recipe {
                distro: "ubuntu",
                kernel,
                initrd,
                cmdline: "ip=dhcp url={base}/{iso}",
                extract_tree: None,
            });
        }
    }

    // Fedora / RHEL family.
    if let Some(kernel) = first_existing(iso, &["/images/pxeboot/vmlinuz"]) {
        let initrd = first_existing(iso, &["/images/pxeboot/initrd.img"])
            .into_iter()
            .collect::<Vec<_>>();
        if !initrd.is_empty() {
            return Some(Recipe {
                distro: "fedora",
                kernel,
                initrd,
                cmdline: "inst.repo={base}/{iso}",
                extract_tree: None,
            });
        }
    }

    // openSUSE.
    if let Some(kernel) = first_existing(iso, &["/boot/x86_64/loader/linux"]) {
        let initrd = first_existing(iso, &["/boot/x86_64/loader/initrd"])
            .into_iter()
            .collect::<Vec<_>>();
        if !initrd.is_empty() {
            return Some(Recipe {
                distro: "opensuse",
                kernel,
                initrd,
                cmdline: "",
                extract_tree: None,
            });
        }
    }

    // Alpine.
    if let Some(kernel) = first_existing(iso, &["/boot/vmlinuz-lts", "/boot/vmlinuz-virt"]) {
        let initrd = first_existing(iso, &["/boot/initramfs-lts", "/boot/initramfs-virt"])
            .into_iter()
            .collect::<Vec<_>>();
        if !initrd.is_empty() {
            return Some(Recipe {
                distro: "alpine",
                kernel,
                initrd,
                cmdline: "",
                extract_tree: None,
            });
        }
    }

    // Generic fallback: shallowest `vmlinuz*`, then an initrd in the same dir.
    let mut kernels: Vec<(&String, u32)> = iso
        .paths()
        .filter(|(p, r)| !r.is_dir && is_kernel(p))
        .map(|(p, _)| (p, depth(p)))
        .collect();
    kernels.sort_by_key(|(_, d)| *d);
    for (path, _) in kernels {
        let dir = path.rsplit_once('/').map(|(d, _)| d).unwrap_or("");
        let mut initrd: Vec<String> = iso
            .paths()
            .filter(|(p, r)| !r.is_dir && is_initrd(p) && parent(p) == dir)
            .map(|(p, _)| p.clone())
            .collect();
        initrd.sort();
        initrd.truncate(2);
        if !initrd.is_empty() {
            return Some(Recipe {
                distro: "generic",
                kernel: path.clone(),
                initrd,
                cmdline: "",
                extract_tree: None,
            });
        }
    }

    None
}

fn is_kernel(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path).to_ascii_lowercase();
    (name.starts_with("vmlinuz") || name == "bzimage" || name == "linux")
        && !name.contains("efi")
        && !name.contains("memtest")
}

fn is_initrd(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path).to_ascii_lowercase();
    name.starts_with("initrd") || name.starts_with("initramfs")
}

fn parent(path: &str) -> &str {
    path.rsplit_once('/').map(|(d, _)| d).unwrap_or("")
}

fn depth(path: &str) -> u32 {
    path.matches('/').count() as u32
}
