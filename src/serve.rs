//! Built-in static file server, handy for local testing without nginx.

use anyhow::{Context, Result};
use std::fs::File;
use std::path::{Path, PathBuf};
use tiny_http::{Header, Method, Response, Server, StatusCode};

fn content_type(path: &Path) -> &'static str {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .as_deref()
    {
        Some("ipxe") => "text/plain; charset=us-ascii",
        Some("efi") => "application/octet-stream",
        Some("iso") => "application/octet-stream",
        Some("gz") | Some("img") | Some("wim") => "application/octet-stream",
        Some("html") | Some("htm") => "text/html; charset=utf-8",
        Some("css") => "text/css",
        Some("json") => "application/json",
        Some("txt") | Some("md") => "text/plain; charset=utf-8",
        Some("png") => "image/png",
        Some("jpg") | Some("jpeg") => "image/jpeg",
        Some("svg") => "image/svg+xml",
        _ => "application/octet-stream",
    }
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hi = (bytes[i + 1] as char).to_digit(16);
            let lo = (bytes[i + 2] as char).to_digit(16);
            if let (Some(h), Some(l)) = (hi, lo) {
                out.push((h * 16 + l) as u8);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).to_string()
}

/// Reject anything that tries to leave `root`.
fn resolve(root: &Path, url_path: &str) -> Option<PathBuf> {
    let decoded = percent_decode(url_path);
    let mut clean = PathBuf::new();
    for part in decoded.split('/') {
        match part {
            "" | "." => {}
            ".." => return None,
            p => {
                if p.contains('\0') {
                    return None;
                }
                clean.push(p);
            }
        }
    }
    let full = root.join(clean);
    if full.is_dir() {
        let index = full.join("index.html");
        if index.is_file() {
            return Some(index);
        }
        return None;
    }
    Some(full)
}

pub fn serve(root: &Path, bind: &str) -> Result<()> {
    let root = root
        .canonicalize()
        .with_context(|| format!("serve root {}", root.display()))?;
    let server = Server::http(bind).map_err(|e| anyhow::anyhow!("bind {bind}: {e}"))?;
    eprintln!("serving {} on http://{bind}/", root.display());

    for request in server.incoming_requests() {
        let url = request.url().to_string();
        let path_only = url.split(['?', '#']).next().unwrap_or("/");

        if request.method() != &Method::Get && request.method() != &Method::Head {
            let _ = request.respond(Response::empty(StatusCode(405)));
            continue;
        }

        let Some(file_path) = resolve(&root, path_only) else {
            let _ = request.respond(Response::empty(StatusCode(404)));
            continue;
        };

        let file = match File::open(&file_path) {
            Ok(f) => f,
            Err(_) => {
                let _ = request.respond(Response::empty(StatusCode(404)));
                continue;
            }
        };
        let len = file.metadata().map(|m| m.len()).unwrap_or(0);
        let ctype = content_type(&file_path);
        let headers = vec![
            Header::from_bytes("Content-Type", ctype).unwrap(),
            Header::from_bytes("Content-Length", len.to_string()).unwrap(),
        ];

        if request.method() == &Method::Head {
            // Announce the real size (GRUB probes kernels with HEAD) but send
            // no body; the client closes the connection after the headers.
            let _ = request.respond(Response::new(
                StatusCode(200),
                headers,
                std::io::empty(),
                Some(len as usize),
                None,
            ));
            continue;
        }

        let _ = request.respond(Response::new(
            StatusCode(200),
            headers,
            file,
            Some(len as usize),
            None,
        ));
    }
    Ok(())
}
