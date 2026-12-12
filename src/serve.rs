//! Built-in static file server, handy for local testing without nginx.

use anyhow::{Context, Result};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use tiny_http::{Header, Method, Response, Server, StatusCode};

/// tiny_http defaults to chunked transfer above 32 KiB, and iPXE's HTTP client
/// is happiest with a plain Content-Length. Always answer with identity.
fn respond<R: std::io::Read>(
    status: StatusCode,
    headers: Vec<Header>,
    body: R,
    len: usize,
) -> Response<R> {
    Response::new(status, headers, body, Some(len), None).with_chunked_threshold(usize::MAX)
}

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

/// Parse a single `Range: bytes=...` spec into an inclusive byte range.
fn parse_range(value: &str, len: u64) -> Option<(u64, u64)> {
    if len == 0 {
        return None;
    }
    let spec = value.trim().strip_prefix("bytes=")?;
    // Only the first range of a multi-range request is honoured; bootloaders
    // and ISO downloaders ask for one range at a time.
    let spec = spec.split(',').next()?.trim();
    let (start_s, end_s) = spec.split_once('-')?;
    if start_s.is_empty() {
        // Suffix range: last N bytes.
        let n: u64 = end_s.trim().parse().ok()?;
        if n == 0 {
            return None;
        }
        Some((len.saturating_sub(n), len - 1))
    } else {
        let start: u64 = start_s.trim().parse().ok()?;
        let end: u64 = if end_s.trim().is_empty() {
            len - 1
        } else {
            end_s.trim().parse().ok()?
        };
        if start > end || start >= len {
            return None;
        }
        Some((start, end.min(len - 1)))
    }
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

        let mut file = match File::open(&file_path) {
            Ok(f) => f,
            Err(_) => {
                let _ = request.respond(Response::empty(StatusCode(404)));
                continue;
            }
        };
        let len = file.metadata().map(|m| m.len()).unwrap_or(0);
        let ctype = content_type(&file_path);

        // Range support matters for ISO fetches: casper and most installers
        // resume a partial download instead of starting over.
        let range = request
            .headers()
            .iter()
            .find(|h| h.field.equiv("Range"))
            .and_then(|h| parse_range(h.value.as_str(), len));

        if let Some((start, end)) = range {
            let count = end - start + 1;
            if file.seek(SeekFrom::Start(start)).is_err() {
                let _ = request.respond(Response::empty(StatusCode(500)));
                continue;
            }
            let headers = vec![
                Header::from_bytes("Content-Type", ctype).unwrap(),
                Header::from_bytes("Content-Length", count.to_string()).unwrap(),
                Header::from_bytes("Content-Range", format!("bytes {start}-{end}/{len}")).unwrap(),
                Header::from_bytes("Accept-Ranges", "bytes").unwrap(),
            ];
            if request.method() == &Method::Head {
                let _ = request.respond(respond(
                    StatusCode(206),
                    headers,
                    std::io::empty(),
                    count as usize,
                ));
                continue;
            }
            let _ = request.respond(respond(
                StatusCode(206),
                headers,
                file.take(count),
                count as usize,
            ));
            continue;
        }

        let headers = vec![
            Header::from_bytes("Content-Type", ctype).unwrap(),
            Header::from_bytes("Content-Length", len.to_string()).unwrap(),
            Header::from_bytes("Accept-Ranges", "bytes").unwrap(),
        ];

        if request.method() == &Method::Head {
            // Announce the real size (bootloaders probe kernels with HEAD) but
            // send no body; the client closes after the headers.
            let _ = request.respond(respond(
                StatusCode(200),
                headers,
                std::io::empty(),
                len as usize,
            ));
            continue;
        }

        let _ = request.respond(respond(StatusCode(200), headers, file, len as usize));
    }
    Ok(())
}
