//! iPXE menu generation. Output is strictly ASCII: the iPXE font has no CJK.
//!
//! iPXE's menubox only shows 20 rows and silently replaces the rest with "...",
//! so the renderer works with a row budget and drops decorations (note line,
//! blank separators, bottom rule) before it ever drops an entry.

use crate::model::{Entry, Kind, Library};
use anyhow::{bail, Result};

/// Rows an iPXE menubox can display at once (measured on 2.0.0 / 160x36 console).
const MAX_ROWS: usize = 20;

fn rule(width: usize) -> String {
    "=".repeat(width)
}

/// iPXE's console font draws byte 0xFF as a blank cell, and it is not treated
/// as whitespace when the command line is split, so it survives as column
/// padding (ordinary spaces collapse to one).
const NBSP: char = '\u{ff}';

/// Compact size like iVentoy's DIR column: 8.0G / 756M.
fn human_size(bytes: u64) -> String {
    const G: u64 = 1024 * 1024 * 1024;
    const M: u64 = 1024 * 1024;
    if bytes >= G {
        format!("{:.1}G", bytes as f64 / G as f64)
    } else if bytes >= M {
        format!("{}M", bytes / M)
    } else {
        format!("{}K", bytes / 1024)
    }
}

/// Dashed border: "- - - - - -" sized to the menu width.
fn dashed(width: usize) -> String {
    let mut out = String::new();
    while out.chars().count() + 1 < width {
        out.push_str("- ");
    }
    out.push('-');
    out
}

fn host_of(base: &str) -> String {
    let rest = base.split_once("://").map(|(_, r)| r).unwrap_or(base);
    rest.split('/').next().unwrap_or(rest).to_string()
}

/// Width of the rule lines: long enough to look deliberate, short enough that
/// it never becomes the widest thing in the menu.
fn rule_width(lib: &Library) -> usize {
    let mut longest = 74;
    for e in lib.enabled() {
        longest = longest.max(e.label.chars().count() + 22);
    }
    for g in lib.groups() {
        longest = longest.max(g.chars().count() + 8);
    }
    longest.min(96)
}

struct Layout {
    banner: Vec<String>,
    top_rule: String,
    groups: Vec<(String, Vec<String>)>,
    footer: Vec<String>,
    note: Option<String>,
    bottom_rule: String,
}

impl Layout {
    fn fixed_rows(&self) -> usize {
        // banner lines + every group header + entries + key hints
        self.banner.len()
            + if self.top_rule.is_empty() { 2 } else { 3 }
            + self.groups.iter().map(|(_, items)| 1 + items.len()).sum::<usize>()
            + if self.bottom_rule.is_empty() { 0 } else { 1 }
            + 1
    }

    fn render(&self, lib: &Library) -> (String, bool) {
        let base_rows = self.fixed_rows();
        let mut note = self.note.clone();
        let mut blanks = true;
        let mut bottom = false;

        // Shed decorations in order of least importance until the menu fits.
        let (note, blanks, bottom) = loop {
            let mut rows = base_rows;
            if note.is_some() {
                rows += 1;
            }
            if blanks {
                rows += self.groups.len().saturating_sub(1);
            }
            if bottom {
                rows += 1;
            }
            if rows <= MAX_ROWS {
                break (note, blanks, bottom);
            }
            if blanks {
                blanks = false;
            } else if note.is_some() {
                note = None;
            } else if bottom {
                bottom = false;
            } else {
                break (note, false, false);
            }
        };

        let mut out = String::new();
        out.push_str(&format!(
            "item --gap --  DIR{}{}ISO   BOOT   MENU\n",
            NBSP.to_string().repeat(3),
            NBSP.to_string().repeat(2)
        ));
        if !self.top_rule.is_empty() {
            out.push_str(&format!("item --gap --  {}\n", self.top_rule));
        }
        for line in &self.banner {
            out.push_str(&format!("item --gap --  {line}\n"));
        }
        if let Some(n) = &note {
            out.push_str(&format!("item --gap --    {n}\n"));
        }
        for (idx, (group, items)) in self.groups.iter().enumerate() {
            // No leading blank before the first group: it buys a row for the
            // separators between the rest.
            if blanks && idx > 0 {
                out.push_str("item --gap --\n");
            }
            // Normal items always start at the left margin (iPXE collapses
            // extra spaces), so section headers use a bracket marker instead.
            if !group.is_empty() {
                let label = group.to_uppercase();
                let total = 100usize;
                let side = (total.saturating_sub(label.len() + 4)) / 2;
                out.push_str(&format!(
                    "item --gap --  {dash}  {label}  {dash}\n",
                    dash = "-".repeat(side)
                ));
            }
            for item in items {
                out.push_str(item);
                out.push('\n');
            }
        }
        if !self.bottom_rule.is_empty() {
            out.push_str(&format!("item --gap --  {}\n", self.bottom_rule));
        }
        for line in &self.footer {
            out.push_str(&format!("item --gap --    {line}\n"));
        }
        out.push_str(&format!(
            "choose --default {} --timeout {} target && goto ${{target}} || goto {}\n",
            lib.server.default, lib.server.timeout_ms, lib.server.default
        ));
        (out, base_rows <= MAX_ROWS)
    }
}

pub fn render(lib: &Library) -> Result<String> {
    if lib.entry(&lib.server.default).is_none() {
        bail!(
            "default entry `{}` does not exist; fix it with `pxe entry list` / `pxe config set default <id>`",
            lib.server.default
        );
    }

    let base = lib.server.http_base.trim_end_matches('/');
    let host = host_of(base);
    let width = rule_width(lib);
    let r = rule(width);

    // One flat list: installers first, then Windows, then network/utilities.
    // Users pick by name; section headers just cost rows.
    fn rank(k: Kind) -> u8 {
        match k {
            Kind::Linux => 0,
            Kind::Windows => 1,
            Kind::Chain => 2,
            _ => 3,
        }
    }
    let mut entries: Vec<&crate::model::Entry> = lib.enabled().collect();
    entries.sort_by(|a, b| (rank(a.kind), &a.label).cmp(&(rank(b.kind), &b.label)));

    let id_width = entries
        .iter()
        .map(|e| e.id.chars().count())
        .max()
        .unwrap_or(0)
        .max(12)
        + 2;
    // Size column, like the iVentoy menu's DIR column.
    let items: Vec<String> = entries
        .iter()
        .map(|e| {
            let size = e
                .iso
                .as_ref()
                .and_then(|rel| std::fs::metadata(lib.root().join(rel)).ok())
                .map(|m| human_size(m.len()))
                .unwrap_or_else(|| String::from("-"));
            // Right-align the size in a six-cell column with blank-cell
            // padding, then a two-cell gutter: numbers and the dash both end at
            // the same column and the labels line up.
            let pad = 6usize.saturating_sub(size.chars().count());
            format!(
                "item {:<w$} {}{}{}{}",
                e.id,
                NBSP.to_string().repeat(pad),
                size,
                NBSP.to_string().repeat(2),
                e.label,
                w = id_width
            )
        })
        .collect();
    let groups: Vec<(String, Vec<String>)> = if items.is_empty() {
        Vec::new()
    } else {
        vec![(String::new(), items)]
    };

    let rule_line = dashed(width);
    let layout = Layout {
        top_rule: rule_line,
        banner: Vec::new(),
        groups,
        footer: vec![
            format!(
                "Up/Down select   Enter boot   Esc cancel   auto-boot {}s",
                lib.server.timeout_ms / 1000
            ),
            String::from("by awen   |   https://www.awen.me"),
        ],
        note: if lib.server.note.trim().is_empty() {
            None
        } else {
            Some(lib.server.note.trim().to_string())
        },
        bottom_rule: dashed(width),
    };

    let (body, fits) = layout.render(lib);
    if !fits {
        eprintln!(
            "warning: menu needs {} rows, iPXE shows {}; trim entries or groups",
            layout.fixed_rows(),
            MAX_ROWS
        );
    }

    let mut out = String::new();
    out.push_str("#!ipxe\n");
    out.push_str("# Generated by Polaris - do not edit by hand.\n");
    out.push_str("# Edit the library, then run: pxe menu render\n");
    out.push_str(&format!("set base {base}\n"));
    // iVentoy-style: black background, green accents, teal selection bar.
    out.push_str("cpair --foreground 2 --background 0 0\n");   // title / default: green
    out.push_str("cpair --foreground 15 --background 0 1\n");  // entries: white
    out.push_str("cpair --foreground 2 --background 0 3\n");   // separators: green
    out.push_str("cpair --foreground 0 --background 6 2\n\n"); // selection: black on teal
    out.push_str(":start\n");
    let _ = &host;
    out.push_str(&format!("menu  {}\n", lib.server.title));
    out.push_str(&body);

    for e in lib.enabled() {
        out.push('\n');
        emit_stanza(&mut out, e)?;
    }

    out.push_str("\n:failed\n");
    out.push_str("echo\n");
    out.push_str("echo Booting failed, returning to the menu in 10 seconds...\n");
    out.push_str("sleep 10\n");
    out.push_str("goto start\n");

    Ok(out)
}

fn emit_stanza(out: &mut String, e: &Entry) -> Result<()> {
    out.push_str(&format!(":{}\n", e.id));
    let base = "${base}";
    match e.kind {
        Kind::Linux => {
            let kernel = e
                .kernel
                .as_ref()
                .ok_or_else(|| anyhow::anyhow!("`{}`: linux entry without kernel", e.id))?;
            let mut boot = format!("kernel {base}/{}", kernel.trim_start_matches('/'));
            if !e.cmdline.trim().is_empty() {
                boot.push(' ');
                boot.push_str(e.cmdline.trim());
            }
            out.push_str(&boot);
            out.push('\n');
            for init in &e.initrd {
                out.push_str(&format!("initrd {base}/{}\n", init.trim_start_matches('/')));
            }
            out.push_str("boot || goto failed\n");
        }
        Kind::Windows => {
            let wimboot = e
                .wimboot
                .as_ref()
                .ok_or_else(|| anyhow::anyhow!("`{}`: windows entry without wimboot", e.id))?;
            out.push_str(&format!("kernel {base}/{}\n", wimboot.trim_start_matches('/')));
            for f in &e.files {
                out.push_str(&format!(
                    "initrd {base}/{} {}\n",
                    f.src.trim_start_matches('/'),
                    f.dest
                ));
            }
            out.push_str("boot || goto failed\n");
        }
        Kind::Chain => {
            let url = e
                .url
                .as_ref()
                .ok_or_else(|| anyhow::anyhow!("`{}`: chain entry without url", e.id))?;
            out.push_str(&format!("chain --autofree {url} || goto failed\n"));
        }
        Kind::Local => out.push_str("exit\n"),
        Kind::Reboot => out.push_str("reboot\n"),
        Kind::Shell => out.push_str("shell\ngoto start\n"),
        Kind::Raw => {
            let script = e
                .script
                .as_ref()
                .ok_or_else(|| anyhow::anyhow!("`{}`: raw entry without script", e.id))?;
            for line in script.lines() {
                out.push_str(line);
                out.push('\n');
            }
        }
    }
    Ok(())
}

/// Entries with these ids would collide with the generated control labels.
pub const RESERVED_IDS: &[&str] = &["start", "failed", "menu", "choose", "set", "boot"];

pub fn check_reserved(lib: &Library) -> Vec<String> {
    lib.entries
        .iter()
        .filter(|e| RESERVED_IDS.contains(&e.id.as_str()))
        .map(|e| format!("entry id `{}` is reserved by the menu generator", e.id))
        .collect()
}

pub fn non_ascii(lib: &Library) -> Vec<String> {
    lib.entries
        .iter()
        .filter(|e| !e.label.is_ascii())
        .map(|e| {
            format!(
                "entry `{}` label contains non-ASCII characters; iPXE will show garbage",
                e.id
            )
        })
        .collect()
}
