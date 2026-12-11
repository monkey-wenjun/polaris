//! Library model: one TOML file describes the whole boot server.

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

pub const DEFAULT_LIBRARY: &str = "/srv/pxe/library.toml";
pub const DEFAULT_HTTP_ROOT: &str = "/srv/pxe/http";
pub const DEFAULT_HTTP_BASE: &str = "http://192.168.1.199/pxe";

fn yes() -> bool {
    true
}

fn default_group() -> String {
    "Other".to_string()
}

fn default_title() -> String {
    "Polaris  Network  Boot".to_string()
}

fn default_timeout() -> u64 {
    60_000
}

fn default_default() -> String {
    "local".to_string()
}

fn default_root() -> String {
    DEFAULT_HTTP_ROOT.to_string()
}

fn default_base() -> String {
    DEFAULT_HTTP_BASE.to_string()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    /// kernel + initrd fetched over HTTP
    Linux,
    /// wimboot + boot.wim (Windows setup / WinPE)
    Windows,
    /// chainload another bootloader
    Chain,
    /// leave PXE and boot the local disk
    Local,
    Reboot,
    /// drop to the iPXE shell
    Shell,
    /// verbatim iPXE script body
    Raw,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Linux => "linux",
            Kind::Windows => "windows",
            Kind::Chain => "chain",
            Kind::Local => "local",
            Kind::Reboot => "reboot",
            Kind::Shell => "shell",
            Kind::Raw => "raw",
        }
    }
}

/// One file handed to wimboot: `src` is a path relative to the HTTP root,
/// `dest` is the name the file must have inside the boot image.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WinFile {
    pub src: String,
    pub dest: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Entry {
    pub id: String,
    pub label: String,
    #[serde(default = "default_group")]
    pub group: String,
    pub kind: Kind,
    #[serde(default = "yes")]
    pub enabled: bool,

    // linux / windows payloads
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kernel: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub initrd: Vec<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub cmdline: String,

    // windows payloads
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wimboot: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<WinFile>,

    // chain payloads
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,

    // raw payloads
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub script: Option<String>,

    /// Where this entry came from (ISO file name, "manual", ...).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    /// ISO file relative to the HTTP root, when the entry was imported from one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub iso: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Server {
    #[serde(default = "default_title")]
    pub title: String,
    /// Public prefix, e.g. `http://192.168.1.199/pxe`
    #[serde(default = "default_base")]
    pub http_base: String,
    /// Filesystem directory served at `http_base`
    #[serde(default = "default_root")]
    pub root: String,
    #[serde(default = "default_default")]
    pub default: String,
    #[serde(default = "default_timeout")]
    pub timeout_ms: u64,
    /// Optional one-line note shown under the server banner.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub note: String,
}

impl Default for Server {
    fn default() -> Self {
        Server {
            title: default_title(),
            http_base: default_base(),
            root: default_root(),
            default: default_default(),
            timeout_ms: default_timeout(),
            note: String::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Library {
    #[serde(default)]
    pub server: Server,
    /// Preferred display order of groups; unknown groups are appended.
    #[serde(default)]
    pub group_order: Vec<String>,
    #[serde(default)]
    pub entries: Vec<Entry>,
}

impl Default for Library {
    fn default() -> Self {
        Library {
            server: Server::default(),
            group_order: vec![
                "Linux".into(),
                "Windows".into(),
                "Utilities".into(),
            ],
            entries: Vec::new(),
        }
    }
}

impl Library {
    pub fn load(path: &Path) -> Result<Self> {
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("read library {}", path.display()))?;
        let mut lib: Library =
            toml::from_str(&text).with_context(|| format!("parse library {}", path.display()))?;
        lib.normalise();
        Ok(lib)
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("create {}", parent.display()))?;
        }
        let text = toml::to_string_pretty(self).context("serialise library")?;
        let header = "# awen-pxe library - edit with `pxe entry ...` or by hand.\n\
                      # `pxe menu render` regenerates the iPXE menu from this file.\n\n";
        let tmp = path.with_extension("toml.tmp");
        std::fs::write(&tmp, format!("{header}{text}"))?;
        std::fs::rename(&tmp, path)?;
        Ok(())
    }

    /// Fill in missing defaults so old/new files stay usable.
    pub fn normalise(&mut self) {
        for e in &mut self.entries {
            if e.group.trim().is_empty() {
                e.group = default_group();
            }
        }
        if self.server.root.is_empty() {
            self.server.root = default_root();
        }
    }

    pub fn root(&self) -> PathBuf {
        PathBuf::from(&self.server.root)
    }

    pub fn entry(&self, id: &str) -> Option<&Entry> {
        self.entries.iter().find(|e| e.id == id)
    }

    pub fn entry_mut(&mut self, id: &str) -> Option<&mut Entry> {
        self.entries.iter_mut().find(|e| e.id == id)
    }

    pub fn enabled(&self) -> impl Iterator<Item = &Entry> {
        self.entries.iter().filter(|e| e.enabled)
    }

    /// Groups in display order.
    pub fn groups(&self) -> Vec<String> {
        let mut seen: BTreeSet<String> = BTreeSet::new();
        for e in self.enabled() {
            seen.insert(e.group.clone());
        }
        let mut out: Vec<String> = Vec::new();
        for g in &self.group_order {
            if seen.remove(g) {
                out.push(g.clone());
            }
        }
        let mut rest: Vec<String> = seen.into_iter().collect();
        rest.sort();
        out.extend(rest);
        out
    }

    /// Validate the library before rendering. Returns human readable problems.
    pub fn problems(&self) -> Vec<String> {
        let mut out = Vec::new();
        let mut ids = BTreeSet::new();
        for e in &self.entries {
            if e.id.trim().is_empty() {
                out.push("entry with empty id".into());
                continue;
            }
            if !ids.insert(e.id.clone()) {
                out.push(format!("duplicate entry id `{}`", e.id));
            }
            if e.id.starts_with('-') || e.id.contains(char::is_whitespace) {
                out.push(format!(
                    "entry id `{}` is not usable as an iPXE label (no spaces, no leading dash)",
                    e.id
                ));
            }
            match e.kind {
                Kind::Linux => {
                    if e.kernel.is_none() {
                        out.push(format!("`{}`: linux entry without kernel", e.id));
                    }
                    if e.initrd.is_empty() {
                        out.push(format!("`{}`: linux entry without initrd", e.id));
                    }
                }
                Kind::Windows => {
                    if e.wimboot.is_none() {
                        out.push(format!("`{}`: windows entry without wimboot", e.id));
                    }
                    if e.files.is_empty() {
                        out.push(format!("`{}`: windows entry without files", e.id));
                    }
                }
                Kind::Chain => {
                    if e.url.is_none() {
                        out.push(format!("`{}`: chain entry without url", e.id));
                    }
                }
                Kind::Raw => {
                    if e.script.as_deref().unwrap_or("").trim().is_empty() {
                        out.push(format!("`{}`: raw entry without script", e.id));
                    }
                }
                _ => {}
            }
        }
        let def = &self.server.default;
        match self.entry(def) {
            None => out.push(format!("default entry `{def}` does not exist")),
            Some(e) if !e.enabled => out.push(format!("default entry `{def}` is disabled")),
            _ => {}
        }
        out
    }
}

/// Make a filesystem/URL friendly id out of an arbitrary label.
pub fn slugify(input: &str) -> Result<String> {
    let mut out = String::new();
    let mut dash = false;
    for ch in input.chars() {
        if ch.is_ascii_alphanumeric() {
            if dash && !out.is_empty() {
                out.push('-');
            }
            dash = false;
            out.push(ch.to_ascii_lowercase());
        } else {
            dash = true;
        }
    }
    if out.is_empty() {
        bail!("cannot derive an id from `{input}`");
    }
    Ok(out)
}
