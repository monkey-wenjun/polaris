//! `pxe doctor` — sanity checks before deploying a menu.

use crate::menu::{check_reserved, non_ascii, render};
use crate::model::{Kind, Library};
use std::path::Path;

#[derive(Default)]
pub struct Report {
    pub ok: Vec<String>,
    pub warn: Vec<String>,
    pub fail: Vec<String>,
}

impl Report {
    pub fn print(&self) {
        for line in &self.ok {
            println!("  ok    {line}");
        }
        for line in &self.warn {
            println!("  warn  {line}");
        }
        for line in &self.fail {
            println!("  FAIL  {line}");
        }
        println!();
        println!(
            "{} ok, {} warnings, {} failures",
            self.ok.len(),
            self.warn.len(),
            self.fail.len()
        );
    }

    pub fn healthy(&self) -> bool {
        self.fail.is_empty()
    }
}

fn exists(root: &Path, rel: &str) -> bool {
    let p = root.join(rel.trim_start_matches('/'));
    p.is_file()
}

/// `http://host:port/prefix` -> ("host", port)
fn split_host_port(base: &str) -> Option<(String, u16)> {
    let (scheme, rest) = base.split_once("://")?;
    let authority = rest.split('/').next()?;
    if authority.is_empty() {
        return None;
    }
    let default_port = match scheme {
        "https" => 443,
        "http" => 80,
        _ => return None,
    };
    match authority.rsplit_once(':') {
        Some((host, port)) if !host.is_empty() => {
            Some((host.to_string(), port.parse().ok().filter(|p| *p > 0)?))
        }
        _ => Some((authority.to_string(), default_port)),
    }
}

pub fn run(lib: &Library, library_path: &Path, probe: bool) -> Report {
    let mut r = Report::default();
    let root = lib.root();

    if library_path.is_file() {
        r.ok.push(format!("library {}", library_path.display()));
    } else {
        r.fail.push(format!(
            "library {} is missing (run `polaris init`)",
            library_path.display()
        ));
    }

    if root.is_dir() {
        r.ok.push(format!("http root {}", root.display()));
    } else {
        r.fail
            .push(format!("http root {} does not exist", root.display()));
    }

    for p in lib.problems() {
        r.fail.push(p);
    }
    for p in check_reserved(lib) {
        r.fail.push(p);
    }
    for p in non_ascii(lib) {
        r.warn.push(p);
    }

    for e in lib.enabled() {
        match e.kind {
            Kind::Linux => {
                for rel in e.kernel.iter().chain(e.initrd.iter()) {
                    if exists(&root, rel) {
                        r.ok.push(format!("{}: {rel}", e.id));
                    } else {
                        r.fail.push(format!("{}: missing {rel}", e.id));
                    }
                }
                if let Some(iso) = &e.iso {
                    if exists(&root, iso) {
                        r.ok.push(format!("{}: {iso}", e.id));
                    } else {
                        r.warn.push(format!(
                            "{}: ISO {iso} is not served (cmdline may still work)",
                            e.id
                        ));
                    }
                }
            }
            Kind::Windows => {
                if let Some(w) = &e.wimboot {
                    if exists(&root, w) {
                        r.ok.push(format!("{}: {w}", e.id));
                    } else {
                        r.fail.push(format!("{}: missing {w}", e.id));
                    }
                }
                for f in &e.files {
                    if exists(&root, &f.src) {
                        r.ok.push(format!("{}: {}", e.id, f.src));
                    } else {
                        r.fail.push(format!("{}: missing {}", e.id, f.src));
                    }
                }
            }
            Kind::Chain => {
                if let Some(u) = &e.url {
                    let base = lib.server.http_base.trim_end_matches('/');
                    if u.starts_with(base) {
                        r.ok.push(format!("{}: chain {u} (local)", e.id));
                    } else if u.starts_with("http://") {
                        r.warn
                            .push(format!("{}: chain URL {} is plaintext http", e.id, u));
                    } else {
                        r.ok.push(format!("{}: chain {u}", e.id));
                    }
                }
            }
            _ => {}
        }
    }

    match render(lib) {
        Ok(text) => {
            let stanzas = text.lines().filter(|l| l.starts_with(':')).count();
            r.ok.push(format!("menu renders ({stanzas} labels)"));
            if text.len() > 60_000 {
                r.warn.push(format!(
                    "menu is {} bytes, iPXE likes small scripts",
                    text.len()
                ));
            }
        }
        Err(e) => r.fail.push(format!("menu render failed: {e}")),
    }

    // iPXE binaries are not part of the library, but the whole thing is useless
    // without them: look in the conventional TFTP directory next to the root.
    if let Some(parent) = root.parent() {
        for (name, rel) in [
            ("UEFI snponly.efi", "tftp/ipxe/snponly.efi"),
            ("BIOS undionly.kpxe", "tftp/undionly.kpxe"),
        ] {
            let p = parent.join(rel);
            if p.is_file() {
                r.ok.push(format!("{name} present"));
            } else {
                r.warn.push(format!("{name} missing at {}", p.display()));
            }
        }
    }

    if probe {
        match split_host_port(&lib.server.http_base) {
            Some((host, port)) => match std::net::TcpStream::connect((host.as_str(), port)) {
                Ok(_) => r.ok.push(format!("{host}:{port} reachable")),
                Err(e) => r.fail.push(format!("cannot connect to {host}:{port}: {e}")),
            },
            None => r
                .fail
                .push(format!("http_base `{}` is not a URL", lib.server.http_base)),
        }
    }

    r
}
