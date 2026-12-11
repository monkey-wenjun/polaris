//! Polaris Boot - a self-contained UEFI graphical boot menu.
//!
//! It draws the menu itself on the GOP framebuffer (no GRUB, no text console)
//! and then hands off to a purpose-built iPXE image that is embedded in this
//! binary. iPXE does the network work (DHCP, HTTP, wimboot), which keeps the
//! UI code free of any network stack.

#![no_std]
#![no_main]

extern crate alloc;

use alloc::string::String;
use alloc::vec::Vec;
use core::fmt::Write as _;
use uefi::boot::{self, LoadImageSource};
use uefi::prelude::*;

mod linux;
mod net;
use uefi::proto::console::gop::{GraphicsOutput, PixelFormat};
use uefi::proto::console::text::Key;

const FONT: &[u8] = include_bytes!("../assets/font12x24.bin");
const BG_RGB: &[u8] = include_bytes!("../assets/bg-1024x576.rgb");
const PACK: &[u8] = include_bytes!("../assets/pack.bin");

const BG_W: usize = 1024;
const BG_H: usize = 576;
const GW: usize = 12;
const GH: usize = 24;

const AMBER: (u8, u8, u8) = (0xf0, 0xb4, 0x29);
const TEXT: (u8, u8, u8) = (0xd5, 0xdc, 0xe6);
const DIM: (u8, u8, u8) = (0x8b, 0x97, 0xa8);
const PANEL: (u8, u8, u8) = (0x16, 0x20, 0x2f);

struct Entry<'a> {
    label: &'a str,
    blob: &'a [u8],
}

struct Pack<'a> {
    title: &'a str,
    base: &'a str,
    entries: Vec<Entry<'a>>,
}

fn u16le(b: &[u8], off: usize) -> u16 {
    u16::from_le_bytes([b[off], b[off + 1]])
}

fn u32le(b: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([b[off], b[off + 1], b[off + 2], b[off + 3]])
}

fn parse_pack(data: &[u8]) -> Option<Pack<'_>> {
    if data.len() < 10 || &data[0..4] != b"POLB" {
        return None;
    }
    let mut pos = 4 + 4; // magic + version
    let tlen = u16le(data, pos) as usize;
    pos += 2;
    let title = core::str::from_utf8(&data[pos..pos + tlen]).ok()?;
    pos += tlen;
    let blen = u16le(data, pos) as usize;
    pos += 2;
    let base = core::str::from_utf8(&data[pos..pos + blen]).ok()?;
    pos += blen;
    let count = u16le(data, pos) as usize;
    pos += 2;

    let mut entries = Vec::with_capacity(count);
    for _ in 0..count {
        let llen = u16le(data, pos) as usize;
        pos += 2;
        let label = core::str::from_utf8(&data[pos..pos + llen]).ok()?;
        pos += llen;
        let blen = u32le(data, pos) as usize;
        pos += 4;
        let blob = &data[pos..pos + blen];
        pos += blen;
        entries.push(Entry { label, blob });
    }
    Some(Pack { title, base, entries })
}

struct Screen {
    buf: *mut u8,
    len: usize,
    stride: usize,
    w: usize,
    h: usize,
    bpp: usize,
    bgr: bool,
}

impl Screen {
    #[inline]
    fn px(&mut self, x: usize, y: usize, (r, g, b): (u8, u8, u8)) {
        if x >= self.w || y >= self.h {
            return;
        }
        // GOP stride is in pixels, not bytes.
        let off = (y * self.stride + x) * self.bpp;
        if off + self.bpp > self.len {
            return;
        }
        unsafe {
            let p = self.buf.add(off);
            if self.bgr {
                p.write_volatile(b);
                p.add(1).write_volatile(g);
            } else {
                p.write_volatile(r);
                p.add(1).write_volatile(g);
            }
            if self.bpp == 4 {
                p.add(2).write_volatile(r);
                if self.bgr {
                    p.add(3).write_volatile(0);
                }
            } else {
                p.add(2).write_volatile(b);
            }
        }
    }

    fn rect(&mut self, x: usize, y: usize, w: usize, h: usize, c: (u8, u8, u8)) {
        for yy in y..(y + h).min(self.h) {
            for xx in x..(x + w).min(self.w) {
                self.px(xx, yy, c);
            }
        }
    }

    fn frame(&mut self, x: usize, y: usize, w: usize, h: usize, c: (u8, u8, u8), t: usize) {
        self.rect(x, y, w, t, c);
        self.rect(x, y + h.saturating_sub(t), w, t, c);
        self.rect(x, y, t, h, c);
        self.rect(x + w.saturating_sub(t), y, t, h, c);
    }

    fn char(&mut self, x: usize, y: usize, ch: char, scale: usize, c: (u8, u8, u8)) {
        let code = ch as u32;
        if !(32..128).contains(&code) {
            return;
        }
        let base = (code as usize - 32) * GH * 2;
        for row in 0..GH {
            let bits = u16::from_le_bytes([FONT[base + row * 2], FONT[base + row * 2 + 1]]);
            if bits == 0 {
                continue;
            }
            for col in 0..GW {
                if bits & (1 << (GW - 1 - col)) != 0 {
                    self.rect(x + col * scale, y + row * scale, scale, scale, c);
                }
            }
        }
    }

    fn text(&mut self, x: usize, y: usize, s: &str, scale: usize, c: (u8, u8, u8)) {
        let mut cx = x;
        for ch in s.chars() {
            self.char(cx, y, ch, scale, c);
            cx += GW * scale;
        }
    }

    fn text_width(&self, s: &str, scale: usize) -> usize {
        s.chars().count() * GW * scale
    }

    /// Wallpaper stretched to the screen with a dark scrim so text stays legible.
    fn background(&mut self) {
        for y in 0..self.h {
            let sy = y * BG_H / self.h.max(1);
            for x in 0..self.w {
                let sx = x * BG_W / self.w.max(1);
                let off = (sy * BG_W + sx) * 3;
                let (r, g, b) = (BG_RGB[off], BG_RGB[off + 1], BG_RGB[off + 2]);
                // 0.58x brightness, a bit darker at the top.
                let top = if y < self.h / 8 { 0.55 } else { 0.68 };
                let f = |v: u8| (v as f32 * top) as u8;
                self.px(x, y, (f(r), f(g), f(b)));
            }
        }
    }
}

fn draw(
    sc: &mut Screen,
    pack: &Pack,
    selected: usize,
    message: Option<&str>,
) {
    sc.background();

    let w = sc.w;
    let h = sc.h;
    let title_scale = 2;

    // Accent line + title.
    sc.rect(0, h * 14 / 100, w, 2, AMBER);
    let tw = sc.text_width(pack.title, title_scale);
    sc.text(
        w.saturating_sub(tw) / 2,
        h * 5 / 100,
        pack.title,
        title_scale,
        AMBER,
    );

    let subtitle = "Polaris network boot";
    let sw = sc.text_width(subtitle, 1);
    sc.text(w.saturating_sub(sw) / 2, h * 16 / 100, subtitle, 1, DIM);

    // Entries.
    let left = w / 10;
    let item_h = GH + 14;
    let top = h * 22 / 100;
    for (i, e) in pack.entries.iter().enumerate() {
        let y = top + i * item_h;
        if y + item_h > h * 88 / 100 {
            break;
        }
        if i == selected {
            sc.rect(left, y, w - 2 * left, item_h, PANEL);
            sc.frame(left, y, w - 2 * left, item_h, AMBER, 2);
            sc.text(left + 22, y + 7, e.label, 1, AMBER);
        } else {
            sc.text(left + 22, y + 7, e.label, 1, TEXT);
        }
    }

    // Footer.
    let hint = "Up/Down  select     Enter  boot";
    let hw = sc.text_width(hint, 1);
    sc.text(w.saturating_sub(hw) / 2, h * 92 / 100, hint, 1, DIM);

    if let Some(msg) = message {
        let mw = sc.text_width(msg, 1);
        sc.text(w.saturating_sub(mw) / 2, h * 86 / 100, msg, 1, AMBER);
    }
}

fn wait_key(st: &mut SystemTable<Boot>) -> Option<Key> {
    loop {
        if let Ok(Some(k)) = st.stdin().read_key() {
            return Some(k);
        }
        boot::stall(10_000);
    }
}

fn draw_menu(pack: &Pack, selected: usize, message: Option<&str>) {
    let Ok(handle) = boot::get_handle_for_protocol::<GraphicsOutput>() else {
        return;
    };
    let Ok(mut gop) = boot::open_protocol_exclusive::<GraphicsOutput>(handle) else {
        return;
    };
    let info = gop.current_mode_info();
    let (w, h) = info.resolution();
    let stride = info.stride();
    let pixel_format = info.pixel_format();
    let mut bpp = match pixel_format {
        PixelFormat::Rgb | PixelFormat::Bgr => 3,
        PixelFormat::Bitmask => 4,
        PixelFormat::BltOnly => return,
    };
    let bgr = !matches!(pixel_format, PixelFormat::Rgb);
    let mut fb = gop.frame_buffer();
    let len = fb.size();
    let ptr = fb.as_mut_ptr();
    if len >= stride * h * 4 {
        bpp = 4;
    }
    let mut sc = Screen { buf: ptr, len, stride, w, h, bpp, bgr };
    draw(&mut sc, pack, selected, message);
    // `gop` is dropped here, releasing exclusive access before any hand-off.
}

#[entry]
fn main(image: Handle, mut st: SystemTable<Boot>) -> Status {
    let Some(pack) = parse_pack(PACK) else {
        let _ = writeln!(st.stdout(), "polaris-boot: no payload pack embedded");
        return Status::ABORTED;
    };
    if pack.entries.is_empty() {
        let _ = writeln!(st.stdout(), "polaris-boot: payload pack has no entries");
        boot::stall(3_000_000);
        return Status::ABORTED;
    }

    // Networking smoke test: DHCP + TFTP fetch of a known file.
    if !pack.base.is_empty() {
        match net::dhcp() {
            Ok(()) => {
                let _ = writeln!(st.stdout(), "polaris-boot: dhcp ok");
                match net::tftp_get([10, 0, 2, 2], "vmlinuz") {
                    Ok(body) => {
                        let _ = writeln!(st.stdout(), "polaris-boot: tftp vmlinuz -> {} bytes", body.len());
                        match linux::parse(&body) {
                            Ok(h) => {
                                let _ = writeln!(st.stdout(), "polaris-boot: {}", h.summary(body.len()));
                            }
                            Err(e) => {
                                let _ = writeln!(st.stdout(), "polaris-boot: kernel parse failed: {e}");
                            }
                        }
                    }
                    Err(e) => {
                        let _ = writeln!(st.stdout(), "polaris-boot: tftp failed: {e}");
                    }
                }
            }
            Err(e) => {
                let _ = writeln!(st.stdout(), "polaris-boot: dhcp failed: {e}");
            }
        }
    }

    let mut selected = 0usize;
    let mut message: Option<String> = None;

    loop {
        draw_menu(&pack, selected, message.as_deref());
        message = None;

        let key = match wait_key(&mut st) {
            Some(k) => k,
            None => continue,
        };
        match key {
            Key::Special(code) => {
                if code == uefi::proto::console::text::ScanCode::UP {
                    if selected > 0 {
                        selected -= 1;
                    }
                } else if code == uefi::proto::console::text::ScanCode::DOWN {
                    if selected + 1 < pack.entries.len() {
                        selected += 1;
                    }
                } else if code == uefi::proto::console::text::ScanCode::ESCAPE {
                    return Status::SUCCESS;
                }
            }
            Key::Printable(ch) => {
                if ch == uefi::Char16::try_from('\r').unwrap() {
                    let blob = pack.entries[selected].blob;
                    if blob.len() < 64 || &blob[0..2] != b"MZ" {
                        message = Some(alloc::format!("payload is not a PE image ({} bytes)", blob.len()));
                        continue;
                    }
                    let pages = (blob.len() + 0xfff) / 0x1000;
                    let staged = boot::allocate_pages(
                        uefi::boot::AllocateType::AnyPages,
                        uefi::boot::MemoryType::LOADER_DATA,
                        pages,
                    );
                    let buf: &[u8] = match staged {
                        Ok(p) => unsafe {
                            core::ptr::copy_nonoverlapping(blob.as_ptr(), p.as_ptr(), blob.len());
                            core::slice::from_raw_parts(p.as_ptr(), blob.len())
                        },
                        Err(_) => blob,
                    };
                    // No GOP is open here, so the child image can take over the display.
                    match boot::load_image(image, LoadImageSource::FromBuffer { buffer: buf, file_path: None }) {
                        Ok(child) => match boot::start_image(child) {
                            Ok(()) => {}
                            Err(e) => message = Some(alloc::format!("start failed: {e}")),
                        },
                        Err(e) => message = Some(alloc::format!("load failed: {e}")),
                    }
                    // Keep the child's console output visible for a moment so
                    // its own diagnostics are readable before we repaint.
                    boot::stall(8_000_000);
                }
            }
        }
    }
}
