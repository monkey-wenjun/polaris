//! systemd packaging: `polaris service install|status|uninstall`.
//!
//! The whole runtime is one process (`polaris serve`), so one unit is enough.
//! DHCP/TFTP stay with dnsmasq; the unit only binds the HTTP port, which is why
//! it needs `CAP_NET_BIND_SERVICE` (port 80) and nothing else.

use anyhow::{bail, Context, Result};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const UNIT: &str = "polaris.service";
const UNIT_DIR: &str = "/etc/systemd/system";

fn unit_path() -> PathBuf {
    Path::new(UNIT_DIR).join(UNIT)
}

/// Render the unit file. Separated from installation so tests and
/// `--dry-run` can inspect it without touching `/etc`.
pub fn unit_text(binary: &Path, library: &Path, bind: &str, user: &str) -> String {
    format!(
        "[Unit]
Description=Polaris network boot server
Documentation=https://github.com/monkey-wenjun/polaris
After=network-online.target
Wants=network-online.target

[Service]
Type=simple
User={user}
Group={user}
ExecStart={binary} --library {library} serve --bind {bind}
AmbientCapabilities=CAP_NET_BIND_SERVICE
CapabilityBoundingSet=CAP_NET_BIND_SERVICE
NoNewPrivileges=yes
ProtectSystem=strict
ProtectHome=read-only
PrivateTmp=yes
PrivateDevices=yes
ProtectKernelTunables=yes
ProtectControlGroups=yes
RestrictAddressFamilies=AF_INET AF_INET6 AF_UNIX
Restart=on-failure
RestartSec=2

[Install]
WantedBy=multi-user.target
",
        binary = binary.display(),
        library = library.display(),
    )
}

fn systemctl(args: &[&str]) -> Result<String> {
    let out = Command::new("systemctl")
        .args(args)
        .output()
        .with_context(|| format!("run systemctl {}", args.join(" ")))?;
    let mut text = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
    if !err.is_empty() {
        if !text.is_empty() {
            text.push('\n');
        }
        text.push_str(&err);
    }
    if !out.status.success() {
        bail!("systemctl {} failed: {}", args.join(" "), text.trim());
    }
    Ok(text)
}

pub fn install(
    library: &Path,
    bind: &str,
    user: &str,
    dry_run: bool,
    no_start: bool,
) -> Result<()> {
    let binary = std::env::current_exe()
        .context("locate the polaris binary")?
        .canonicalize()
        .context("canonicalize the polaris binary path")?;
    let library = library
        .canonicalize()
        .with_context(|| format!("library {}", library.display()))?;
    let unit = unit_text(&binary, &library, bind, user);

    if dry_run {
        print!("{unit}");
        return Ok(());
    }

    let path = unit_path();
    fs::write(&path, &unit).map_err(|e| {
        if e.kind() == std::io::ErrorKind::PermissionDenied {
            anyhow::anyhow!(
                "cannot write {}: permission denied (run this with sudo)",
                path.display()
            )
        } else {
            anyhow::anyhow!("write {}: {e}", path.display())
        }
    })?;
    println!("wrote {}", path.display());

    // The unit is only useful if the user exists and can read the tree.
    let user_check = Command::new("id").arg("-u").arg(user).output();
    let user_exists = matches!(&user_check, Ok(o) if o.status.success());
    if !user_exists {
        eprintln!(
            "warning: user {user:?} does not exist; create it with\n  \
             useradd --system --home-dir /srv/pxe --shell /usr/sbin/nologin {user}\n  \
             chown -R {user}:{user} /srv/pxe"
        );
    }

    systemctl(&["daemon-reload"])?;
    if no_start {
        println!("unit installed; start it with: systemctl start {UNIT}");
        return Ok(());
    }
    systemctl(&["enable", "--now", UNIT])?;
    println!("{UNIT} enabled and started");
    println!("check it with: polaris service status");
    Ok(())
}

pub fn status() -> Result<()> {
    let path = unit_path();
    if !path.exists() {
        println!("{} is not installed", path.display());
        return Ok(());
    }
    println!("unit:   {}", path.display());
    let active = systemctl(&["is-active", UNIT]).unwrap_or_else(|_| "unknown".into());
    let enabled = systemctl(&["is-enabled", UNIT]).unwrap_or_else(|_| "unknown".into());
    println!("state:  {} ({})", active, enabled);
    if let Ok(since) = systemctl(&["show", "-p", "ActiveEnterTimestamp", "--value", UNIT]) {
        if !since.is_empty() {
            println!("since:  {since}");
        }
    }
    Ok(())
}

pub fn uninstall() -> Result<()> {
    let path = unit_path();
    // Best effort: a unit that is not running should not block removal.
    let _ = systemctl(&["disable", "--now", UNIT]);
    match fs::remove_file(&path) {
        Ok(()) => println!("removed {}", path.display()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            println!("{} was not installed", path.display());
        }
        Err(e) => bail!("remove {}: {e}", path.display()),
    }
    let _ = systemctl(&["daemon-reload"]);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unit_mentions_everything_systemd_needs() {
        let text = unit_text(
            Path::new("/usr/local/bin/polaris"),
            Path::new("/srv/pxe/library.toml"),
            "0.0.0.0:80",
            "polaris",
        );
        assert!(text.contains("ExecStart=/usr/local/bin/polaris --library /srv/pxe/library.toml serve --bind 0.0.0.0:80"));
        assert!(text.contains("AmbientCapabilities=CAP_NET_BIND_SERVICE"));
        assert!(text.contains("[Install]"));
    }
}
