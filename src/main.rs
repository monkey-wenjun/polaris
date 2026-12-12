mod bootimg;
mod doctor;
mod import;
mod iso;
mod menu;
mod model;
mod recipes;
mod serve;
mod service;

use anyhow::{bail, Context, Result};
use clap::{Args, Parser, Subcommand, ValueEnum};
use model::{slugify, Entry, Kind, Library, WinFile, DEFAULT_LIBRARY};
use std::path::PathBuf;

#[derive(Parser)]
#[command(
    name = "polaris",
    version,
    about = "Polaris - self-hosted network boot server (ISO library, iPXE + GRUB menus)"
)]
struct Cli {
    /// Library file describing the server and its entries.
    #[arg(long, global = true, env = "PXE_LIBRARY", default_value = DEFAULT_LIBRARY)]
    library: PathBuf,

    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Create a starter library file.
    Init {
        #[arg(long)]
        force: bool,
    },
    /// Manage boot entries.
    Entry {
        #[command(subcommand)]
        cmd: EntryCmd,
    },
    /// Import installers from ISO images.
    Iso {
        #[command(subcommand)]
        cmd: IsoCmd,
    },
    /// Generate the iPXE boot menu.
    Menu {
        #[command(subcommand)]
        cmd: MenuCmd,
    },
    /// Build the self-contained graphical EFI menu (no GRUB).
    Boot {
        #[command(subcommand)]
        cmd: BootCmd,
    },
    /// Serve the HTTP root (testing / no-nginx setups).
    Serve {
        #[arg(long, default_value = "127.0.0.1:8080")]
        bind: String,
    },
    /// Check the library, files and generated menu.
    Doctor {
        /// Also try to connect to the HTTP base.
        #[arg(long)]
        probe: bool,
    },
    /// Read or change server-wide settings.
    Config {
        #[command(subcommand)]
        cmd: ConfigCmd,
    },
    /// Install and control the systemd service.
    Service {
        #[command(subcommand)]
        cmd: ServiceCmd,
    },
}

#[derive(Subcommand)]
enum ServiceCmd {
    /// Write the unit file and start it (needs root).
    Install {
        /// Address to listen on.
        #[arg(long, default_value = "0.0.0.0:80")]
        bind: String,
        /// System user the service runs as.
        #[arg(long, default_value = "polaris")]
        user: String,
        /// Print the unit file instead of installing it.
        #[arg(long)]
        dry_run: bool,
        /// Install the unit but do not enable/start it.
        #[arg(long)]
        no_start: bool,
    },
    /// Show whether the unit is installed and running.
    Status,
    /// Stop the unit and delete it.
    Uninstall,
}

#[derive(Subcommand)]
enum EntryCmd {
    /// List entries.
    List,
    /// Show one entry.
    Show { id: String },
    /// Add or replace a hand-written entry.
    Add(Box<AddEntry>),
    /// Remove an entry.
    Rm { id: String },
    /// Enable an entry.
    Enable { id: String },
    /// Disable an entry (kept in the file, hidden from the menu).
    Disable { id: String },
}

#[derive(Args)]
struct AddEntry {
    #[arg(long)]
    id: Option<String>,
    #[arg(long)]
    label: String,
    #[arg(long, default_value = "Other")]
    group: String,
    #[arg(long, value_enum, default_value = "linux")]
    kind: KindArg,
    #[arg(long)]
    kernel: Option<String>,
    #[arg(long = "initrd")]
    initrd: Vec<String>,
    #[arg(long, default_value = "")]
    cmdline: String,
    #[arg(long)]
    wimboot: Option<String>,
    #[arg(long = "file", value_name = "SRC:DEST")]
    files: Vec<String>,
    #[arg(long)]
    url: Option<String>,
    #[arg(long)]
    script: Option<String>,
    #[arg(long = "script-file")]
    script_file: Option<PathBuf>,
    #[arg(long)]
    iso: Option<String>,
    #[arg(long)]
    disabled: bool,
    #[arg(long)]
    no_render: bool,
}

#[derive(Clone, Copy, ValueEnum)]
enum KindArg {
    Linux,
    Windows,
    Chain,
    Local,
    Reboot,
    Shell,
    Raw,
}

impl From<KindArg> for Kind {
    fn from(k: KindArg) -> Kind {
        match k {
            KindArg::Linux => Kind::Linux,
            KindArg::Windows => Kind::Windows,
            KindArg::Chain => Kind::Chain,
            KindArg::Local => Kind::Local,
            KindArg::Reboot => Kind::Reboot,
            KindArg::Shell => Kind::Shell,
            KindArg::Raw => Kind::Raw,
        }
    }
}

#[derive(Subcommand)]
enum IsoCmd {
    /// Inspect an ISO, extract kernel+initrd, add a boot entry.
    Add {
        path: PathBuf,
        #[arg(long)]
        id: Option<String>,
        #[arg(long)]
        label: Option<String>,
        #[arg(long)]
        group: Option<String>,
        #[arg(long)]
        cmdline: Option<String>,
        #[arg(long)]
        force: bool,
        #[arg(long)]
        no_render: bool,
    },
    /// List ISO files under <root>/iso.
    List,
    /// List the files inside an ISO (debugging aid).
    Ls {
        path: PathBuf,
        /// Only show paths containing this substring (case-insensitive).
        #[arg(long)]
        filter: Option<String>,
    },
}

#[derive(Subcommand)]
enum MenuCmd {
    /// Write the menu (default: <root>/menu.ipxe).
    Render {
        #[arg(long)]
        out: Option<PathBuf>,
        /// Print to stdout instead of writing.
        #[arg(long)]
        check: bool,
    },
    /// Print the generated menu.
    Show,
}

#[derive(Subcommand)]
enum BootCmd {
    /// Build per-entry iPXE stubs and pack them into polaris-boot.efi.
    Install,
}

#[derive(Subcommand)]
enum ConfigCmd {
    Show,
    Get { key: String },
    Set { key: String, value: String },
}

fn main() {
    if let Err(e) = run() {
        eprintln!("polaris: {e:#}");
        std::process::exit(1);
    }
}

fn run() -> Result<()> {
    let cli = Cli::parse();
    let path = cli.library.clone();

    match cli.cmd {
        Cmd::Init { force } => cmd_init(&path, force),
        Cmd::Entry { cmd } => cmd_entry(&path, cmd),
        Cmd::Iso { cmd } => cmd_iso(&path, cmd),
        Cmd::Menu { cmd } => cmd_menu(&path, cmd),
        Cmd::Boot { cmd } => cmd_boot(&path, cmd),
        Cmd::Serve { bind } => {
            let lib = load(&path)?;
            serve::serve(&lib.root(), &bind)
        }
        Cmd::Doctor { probe } => {
            let lib = load(&path)?;
            let report = doctor::run(&lib, &path, probe);
            report.print();
            if !report.healthy() {
                std::process::exit(2);
            }
            Ok(())
        }
        Cmd::Config { cmd } => cmd_config(&path, cmd),
        Cmd::Service { cmd } => match cmd {
            ServiceCmd::Install {
                bind,
                user,
                dry_run,
                no_start,
            } => service::install(&path, &bind, &user, dry_run, no_start),
            ServiceCmd::Status => service::status(),
            ServiceCmd::Uninstall => service::uninstall(),
        },
    }
}

fn load(path: &PathBuf) -> Result<Library> {
    Library::load(path).with_context(|| {
        format!(
            "no library at {} (run `polaris --library {} init`)",
            path.display(),
            path.display()
        )
    })
}

fn cmd_init(path: &PathBuf, force: bool) -> Result<()> {
    if path.exists() && !force {
        bail!(
            "{} already exists (use --force to overwrite)",
            path.display()
        );
    }
    let mut lib = Library::default();
    lib.group_order = vec![
        "Linux".into(),
        "Windows".into(),
        "Network".into(),
        "Utilities".into(),
    ];
    lib.entries = vec![
        Entry {
            id: "netboot".into(),
            label: "netboot.xyz  (100+ distros & rescue tools, needs Internet)".into(),
            group: "Network".into(),
            kind: Kind::Chain,
            enabled: true,
            kernel: None,
            initrd: Vec::new(),
            cmdline: String::new(),
            wimboot: None,
            files: Vec::new(),
            url: Some("https://boot.netboot.xyz".into()),
            script: None,
            source: Some("manual".into()),
            iso: None,
        },
        utils_entry("local", "Boot from local disk", Kind::Local),
        utils_entry("shell", "iPXE command line", Kind::Shell),
        utils_entry("reboot", "Reboot", Kind::Reboot),
    ];
    lib.save(path)?;
    println!("created {} ({} entries)", path.display(), lib.entries.len());
    if let Err(e) = render_to_default(&lib, false) {
        eprintln!("note: menu not rendered yet ({e:#})");
        eprintln!("      set the HTTP root first: pxe config set root /srv/pxe/http");
    }
    Ok(())
}

fn utils_entry(id: &str, label: &str, kind: Kind) -> Entry {
    Entry {
        id: id.into(),
        label: label.into(),
        group: "Utilities".into(),
        kind,
        enabled: true,
        kernel: None,
        initrd: Vec::new(),
        cmdline: String::new(),
        wimboot: None,
        files: Vec::new(),
        url: None,
        script: None,
        source: Some("manual".into()),
        iso: None,
    }
}

fn cmd_entry(path: &PathBuf, cmd: EntryCmd) -> Result<()> {
    let mut lib = load(path)?;
    match cmd {
        EntryCmd::List => {
            println!(
                "{:<3} {:<18} {:<10} {:<10} {}",
                "on", "id", "kind", "group", "label"
            );
            for e in &lib.entries {
                println!(
                    "{:<3} {:<18} {:<10} {:<10} {}",
                    if e.enabled { "yes" } else { "no" },
                    e.id,
                    e.kind.as_str(),
                    e.group,
                    e.label
                );
            }
            println!(
                "\n{} entries, default `{}`",
                lib.entries.len(),
                lib.server.default
            );
            Ok(())
        }
        EntryCmd::Show { id } => {
            let e = lib.entry(&id).with_context(|| format!("no entry `{id}`"))?;
            println!("{}", toml::to_string_pretty(e)?);
            Ok(())
        }
        EntryCmd::Add(add) => {
            let add = *add;
            let kind: Kind = add.kind.into();
            let id = match add.id {
                Some(id) => id,
                None => slugify(&add.label)?,
            };
            let script = match (add.script, add.script_file) {
                (Some(s), _) => Some(s),
                (None, Some(p)) => Some(
                    std::fs::read_to_string(&p).with_context(|| format!("read {}", p.display()))?,
                ),
                (None, None) => None,
            };
            let mut files = Vec::new();
            for spec in &add.files {
                let (src, dest) = spec
                    .split_once(':')
                    .with_context(|| format!("--file expects SRC:DEST, got `{spec}`"))?;
                files.push(WinFile {
                    src: src.to_string(),
                    dest: dest.to_string(),
                });
            }
            let entry = Entry {
                id: id.clone(),
                label: add.label,
                group: add.group,
                kind,
                enabled: !add.disabled,
                kernel: add.kernel,
                initrd: add.initrd,
                cmdline: add.cmdline,
                wimboot: add.wimboot,
                files,
                url: add.url,
                script,
                source: Some("manual".into()),
                iso: add.iso,
            };
            lib.entries.retain(|e| e.id != id);
            lib.entries.push(entry);
            lib.save(path)?;
            println!("saved entry `{id}`");
            render_to_default(&lib, add.no_render)
        }
        EntryCmd::Rm { id } => {
            let before = lib.entries.len();
            lib.entries.retain(|e| e.id != id);
            if lib.entries.len() == before {
                bail!("no entry `{id}`");
            }
            lib.save(path)?;
            println!("removed `{id}`");
            render_to_default(&lib, false)
        }
        EntryCmd::Enable { id } => set_enabled(path, id, true),
        EntryCmd::Disable { id } => set_enabled(path, id, false),
    }
}

fn set_enabled(path: &PathBuf, id: String, enabled: bool) -> Result<()> {
    let mut lib = load(path)?;
    {
        let e = lib
            .entry_mut(&id)
            .with_context(|| format!("no entry `{id}`"))?;
        e.enabled = enabled;
    }
    lib.save(path)?;
    println!(
        "entry `{id}` is now {}",
        if enabled { "enabled" } else { "disabled" }
    );
    render_to_default(&lib, false)
}

fn cmd_iso(path: &PathBuf, cmd: IsoCmd) -> Result<()> {
    let mut lib = load(path)?;
    match cmd {
        IsoCmd::Add {
            path: iso_path,
            id,
            label,
            group,
            cmdline,
            force,
            no_render,
        } => {
            let report = import::add_iso(
                &mut lib,
                &iso_path,
                import::AddOptions {
                    id,
                    label,
                    group,
                    cmdline,
                    force,
                },
            )?;
            lib.save(path)?;
            println!("entry `{}` added", report.entry.id);
            println!("  distro   {}", report.distro);
            println!("  kernel   netboot/{}/{}", report.entry.id, report.kernel);
            for i in &report.initrd {
                println!("  initrd   netboot/{}/{}", report.entry.id, i);
            }
            println!("  iso      {}", report.iso_rel);
            if let Some((tree, count)) = &report.extracted_tree {
                println!(
                    "  tree     /{tree} -> archiso/{}/ ({count} files)",
                    report.entry.id
                );
            }
            if !report.entry.cmdline.is_empty() {
                println!("  cmdline  {}", report.entry.cmdline);
            }
            render_to_default(&lib, no_render)
        }
        IsoCmd::List => {
            for p in import::isos_in_root(&lib)? {
                println!("{}", p.display());
            }
            Ok(())
        }
        IsoCmd::Ls {
            path: iso_path,
            filter,
        } => {
            let iso = iso::Iso::open(&iso_path)?;
            let mut paths: Vec<&String> = iso.paths().map(|(k, _)| k).collect();
            paths.sort();
            for p in paths {
                if let Some(f) = &filter {
                    if !p.to_ascii_lowercase().contains(&f.to_ascii_lowercase()) {
                        continue;
                    }
                }
                println!("{p}");
            }
            Ok(())
        }
    }
}

fn cmd_boot(path: &PathBuf, cmd: BootCmd) -> Result<()> {
    match cmd {
        BootCmd::Install => {
            let mut lib = load(path)?;
            let report = bootimg::install(&mut lib)?;
            lib.save(path)?;
            println!(
                "wrote {} ({} entries, {} stubs built)",
                report.efi.display(),
                report.entries,
                report.built
            );
            render_to_default(&lib, false)?;
            Ok(())
        }
    }
}

fn cmd_menu(path: &PathBuf, cmd: MenuCmd) -> Result<()> {
    let lib = load(path)?;
    match cmd {
        MenuCmd::Render { out, check } => {
            let text = menu::render(&lib)?;
            for w in menu::check_reserved(&lib)
                .into_iter()
                .chain(menu::non_ascii(&lib))
            {
                eprintln!("warning: {w}");
            }
            if check {
                use std::io::Write;
                std::io::stdout().write_all(&ipxe_bytes(&text))?;
                return Ok(());
            }
            let dest = out.unwrap_or_else(|| lib.root().join("menu.ipxe"));
            if let Some(parent) = dest.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::write(&dest, ipxe_bytes(&text))
                .with_context(|| format!("write {}", dest.display()))?;
            println!("wrote {} ({} bytes)", dest.display(), text.len());
            Ok(())
        }
        MenuCmd::Show => {
            use std::io::Write;
            std::io::stdout().write_all(&ipxe_bytes(&menu::render(&lib)?))?;
            Ok(())
        }
    }
}

fn cmd_config(path: &PathBuf, cmd: ConfigCmd) -> Result<()> {
    let mut lib = load(path)?;
    match cmd {
        ConfigCmd::Show => {
            println!("{}", toml::to_string_pretty(&lib.server)?);
            Ok(())
        }
        ConfigCmd::Get { key } => {
            println!("{}", config_get(&lib, &key)?);
            Ok(())
        }
        ConfigCmd::Set { key, value } => {
            config_set(&mut lib, &key, &value)?;
            lib.save(path)?;
            println!("{key} = {value}");
            render_to_default(&lib, false)
        }
    }
}

fn config_get(lib: &Library, key: &str) -> Result<String> {
    Ok(match key {
        "title" => lib.server.title.clone(),
        "note" => lib.server.note.clone(),
        "http-base" => lib.server.http_base.clone(),
        "root" => lib.server.root.clone(),
        "default" => lib.server.default.clone(),
        "timeout-ms" => lib.server.timeout_ms.to_string(),
        other => {
            bail!("unknown setting `{other}` (title, note, http-base, root, default, timeout-ms)")
        }
    })
}

fn config_set(lib: &mut Library, key: &str, value: &str) -> Result<()> {
    match key {
        "title" => lib.server.title = value.to_string(),
        "note" => lib.server.note = value.to_string(),
        "http-base" => lib.server.http_base = value.trim_end_matches('/').to_string(),
        "root" => lib.server.root = value.to_string(),
        "default" => lib.server.default = value.to_string(),
        "timeout-ms" => {
            lib.server.timeout_ms = value
                .parse()
                .with_context(|| format!("timeout-ms wants a number, got `{value}`"))?
        }
        other => {
            bail!("unknown setting `{other}` (title, note, http-base, root, default, timeout-ms)")
        }
    }
    Ok(())
}

/// iPXE wants byte 0xFF for the blank cell we use as column padding; a Rust
/// `String` would encode it as UTF-8 (0xC3 0xBF) and the menu would show two
/// glyphs, so convert explicitly.
fn ipxe_bytes(text: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(text.len());
    for ch in text.chars() {
        if ch == '\u{ff}' {
            out.push(0xff);
        } else {
            let mut buf = [0u8; 4];
            out.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
        }
    }
    out
}

fn render_to_default(lib: &Library, skip: bool) -> Result<()> {
    if skip {
        return Ok(());
    }
    for p in lib.problems() {
        eprintln!("warning: {p}");
    }
    let text = menu::render(lib)?;
    let dest = lib.root().join("menu.ipxe");
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(&dest, ipxe_bytes(&text))
        .with_context(|| format!("write {}", dest.display()))?;
    println!("menu -> {}", dest.display());
    Ok(())
}
