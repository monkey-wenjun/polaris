//! `pxe iso add` — inspect an installer ISO and register it as a boot entry.

use crate::iso::Iso;
use crate::model::{slugify, Entry, Kind, Library};
use crate::recipes;
use anyhow::{bail, Context, Result};
use std::path::{Path, PathBuf};

pub struct AddOptions {
    pub id: Option<String>,
    pub label: Option<String>,
    pub group: Option<String>,
    pub cmdline: Option<String>,
    pub force: bool,
}

#[derive(Debug)]
pub struct AddReport {
    pub entry: Entry,
    pub distro: String,
    pub kernel: String,
    pub initrd: Vec<String>,
    pub extracted_tree: Option<(String, usize)>,
    pub iso_rel: String,
}

/// ISO9660 may hand back `VMLINUZ.`; store a tidy `vmlinuz`.
fn clean_file_name(name: &str) -> String {
    let mut n = name.trim().to_ascii_lowercase();
    while n.ends_with('.') {
        n.pop();
    }
    if n.is_empty() {
        "file".to_string()
    } else {
        n
    }
}

fn rel_to_root(root: &Path, path: &Path) -> Option<String> {
    path.strip_prefix(root)
        .ok()
        .map(|p| p.to_string_lossy().replace('\\', "/"))
}

pub fn add_iso(lib: &mut Library, iso_path: &Path, opts: AddOptions) -> Result<AddReport> {
    let iso_path = iso_path
        .canonicalize()
        .with_context(|| format!("locate {}", iso_path.display()))?;
    if !iso_path.is_file() {
        bail!("{} is not a file", iso_path.display());
    }
    let root = lib.root();

    let mut iso = Iso::open(&iso_path)?;
    let recipe = recipes::detect(&iso).with_context(|| {
        format!(
            "{}: no kernel/initrd pair found (not a Linux installer ISO?)\n\
             hint: Windows ISOs are added manually, see `pxe entry add --help`",
            iso_path.display()
        )
    })?;

    let stem = iso_path
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "iso".to_string());
    let id = match opts.id {
        Some(id) => {
            if id.trim().is_empty() {
                bail!("--id cannot be empty");
            }
            id
        }
        None => slugify(&stem)?,
    };

    if lib.entry(&id).is_some() && !opts.force {
        bail!("entry `{id}` already exists (use --force to replace it)");
    }

    // Make sure the ISO itself is reachable over HTTP.
    let iso_rel = match rel_to_root(&root, &iso_path) {
        Some(rel) => rel,
        None => {
            let dst = root.join("iso").join(
                iso_path
                    .file_name()
                    .ok_or_else(|| anyhow::anyhow!("ISO has no file name"))?,
            );
            if !dst.exists() {
                std::fs::create_dir_all(dst.parent().unwrap())?;
                eprintln!(
                    "copying {} -> {} (outside the HTTP root)",
                    iso_path.display(),
                    dst.display()
                );
                std::fs::copy(&iso_path, &dst)
                    .with_context(|| format!("copy ISO to {}", dst.display()))?;
            }
            rel_to_root(&root, &dst).unwrap_or_else(|| "iso/unknown.iso".to_string())
        }
    };

    let netboot_dir = root.join("netboot").join(&id);
    if netboot_dir.exists() {
        std::fs::remove_dir_all(&netboot_dir)
            .with_context(|| format!("clear {}", netboot_dir.display()))?;
    }
    std::fs::create_dir_all(&netboot_dir)?;

    let kernel_name = clean_file_name(
        recipe.kernel.rsplit('/').next().unwrap_or("vmlinuz"),
    );
    let kernel_dst = netboot_dir.join(&kernel_name);
    iso.copy_to(&recipe.kernel, &kernel_dst)
        .with_context(|| format!("extract {}", recipe.kernel))?;

    let mut initrd_rel = Vec::new();
    for initrd in &recipe.initrd {
        let name = clean_file_name(initrd.rsplit('/').next().unwrap_or("initrd"));
        let dst = netboot_dir.join(&name);
        iso.copy_to(initrd, &dst)
            .with_context(|| format!("extract {initrd}"))?;
        initrd_rel.push(format!("netboot/{id}/{name}"));
    }

    let mut extracted_tree = None;
    if let Some(tree) = recipe.extract_tree {
        // Keep the top-level directory name: archiso fetches
        // <srv>/arch/x86_64/airootfs.sfs, so the tree must stay under `arch/`.
        let tree_name = tree.rsplit('/').next().unwrap_or("tree");
        let dst = root.join("archiso").join(&id).join(tree_name);
        if let Some(parent) = dst.parent() {
            if parent.exists() {
                std::fs::remove_dir_all(parent)?;
            }
        }
        let count = iso
            .copy_tree(tree, &dst)
            .with_context(|| format!("extract tree /{tree}"))?;
        extracted_tree = Some((format!("{tree} -> archiso/{id}/{tree_name}"), count));
    }

    let base = lib.server.http_base.trim_end_matches('/').to_string();
    let cmdline = opts.cmdline.unwrap_or_else(|| {
        recipe
            .cmdline
            .replace("{base}", &base)
            .replace("{iso}", &iso_rel)
            .replace("{id}", &id)
    });

    let label = opts
        .label
        .unwrap_or_else(|| recipe.label(iso.volume_id()));
    let entry = Entry {
        id: id.clone(),
        label,
        group: opts.group.unwrap_or_else(|| "Linux".to_string()),
        kind: Kind::Linux,
        enabled: true,
        kernel: Some(format!("netboot/{id}/{kernel_name}")),
        initrd: initrd_rel.clone(),
        cmdline: cmdline.clone(),
        wimboot: None,
        files: Vec::new(),
        url: None,
        script: None,
        source: iso_path
            .file_name()
            .map(|s| s.to_string_lossy().to_string()),
        iso: Some(iso_rel.clone()),
    };

    lib.entries.retain(|e| e.id != id);
    lib.entries.push(entry.clone());

    Ok(AddReport {
        entry,
        distro: recipe.distro.to_string(),
        kernel: kernel_name,
        initrd: initrd_rel
            .iter()
            .map(|p| p.rsplit('/').next().unwrap_or(p).to_string())
            .collect(),
        extracted_tree,
        iso_rel,
    })
}

/// All ISOs sitting under `<root>/iso`, so `pxe iso scan` can offer them.
pub fn isos_in_root(lib: &Library) -> Result<Vec<PathBuf>> {
    let dir = lib.root().join("iso");
    let mut out = Vec::new();
    if !dir.is_dir() {
        return Ok(out);
    }
    for item in std::fs::read_dir(&dir)? {
        let item = item?;
        let p = item.path();
        if p.is_file()
            && p.extension()
                .map(|e| e.eq_ignore_ascii_case("iso"))
                .unwrap_or(false)
        {
            out.push(p);
        }
    }
    out.sort();
    Ok(out)
}
