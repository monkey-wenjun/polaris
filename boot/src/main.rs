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

mod bootx86;
mod fat16;
mod vfs;
mod linux;
mod net;
use uefi::proto::console::gop::{GraphicsOutput, PixelFormat};
use uefi::proto::console::text::Key;

const FONT: &[u8] = include_bytes!("../assets/font14x28b.bin");
const BG_RGB: &[u8] = include_bytes!("../assets/bg-1024x576.rgb");
const PACK: &[u8] = include_bytes!("../assets/pack.bin");

const BG_W: usize = 1024;
const BG_H: usize = 576;
const GW: usize = 14;
const GH: usize = 28;

const AMBER: (u8, u8, u8) = (0xf0, 0xb4, 0x29);
const TEXT: (u8, u8, u8) = (0xd5, 0xdc, 0xe6);
const DIM: (u8, u8, u8) = (0x8b, 0x97, 0xa8);
const PANEL: (u8, u8, u8) = (0x16, 0x20, 0x2f);

struct Entry<'a> {
    label: &'a str,
    /// 0 = Linux (kernel/initrd), 1 = Windows (bootmgfw + BCD + wim).
    kind: u8,
    cmdline: &'a str,
    kernel: &'a str,
    initrds: Vec<&'a str>,
    media: &'a str,
}

struct Pack<'a> {
    title: &'a str,
    server: [u8; 4],
    entries: Vec<Entry<'a>>,
}

fn u16le(b: &[u8], off: usize) -> u16 {
    u16::from_le_bytes([b[off], b[off + 1]])
}

fn parse_pack(data: &[u8]) -> Option<Pack<'_>> {
    if data.len() < 10 || &data[0..4] != b"POLB" {
        return None;
    }
    let version = u32::from_le_bytes([data[4], data[5], data[6], data[7]]);
    if version != 4 {
        return None;
    }
    let mut pos = 8;
    let tlen = u16le(data, pos) as usize;
    pos += 2;
    let title = core::str::from_utf8(&data[pos..pos + tlen]).ok()?;
    pos += tlen;
    let server = [data[pos], data[pos + 1], data[pos + 2], data[pos + 3]];
    pos += 4;
    let count = u16le(data, pos) as usize;
    pos += 2;

    let mut entries = Vec::with_capacity(count);
    for _ in 0..count {
        let kind = data[pos];
        pos += 1;
        let llen = u16le(data, pos) as usize;
        pos += 2;
        let label = core::str::from_utf8(&data[pos..pos + llen]).ok()?;
        pos += llen;

        if kind == 1 {
            let mlen = u16le(data, pos) as usize;
            pos += 2;
            let media = core::str::from_utf8(&data[pos..pos + mlen]).ok()?;
            pos += mlen;
            entries.push(Entry {
                label,
                kind,
                cmdline: "",
                kernel: "",
                initrds: Vec::new(),
                media,
            });
            continue;
        }

        let clen = u16le(data, pos) as usize;
        pos += 2;
        let cmdline = core::str::from_utf8(&data[pos..pos + clen]).ok()?;
        pos += clen;
        let klen = u16le(data, pos) as usize;
        pos += 2;
        let kernel = core::str::from_utf8(&data[pos..pos + klen]).ok()?;
        pos += klen;
        let n = u16le(data, pos) as usize;
        pos += 2;
        let mut initrds = Vec::with_capacity(n);
        for _ in 0..n {
            let il = u16le(data, pos) as usize;
            pos += 2;
            initrds.push(core::str::from_utf8(&data[pos..pos + il]).ok()?);
            pos += il;
        }
        entries.push(Entry {
            label,
            kind,
            cmdline,
            kernel,
            initrds,
            media: "",
        });
    }
    Some(Pack { title, server, entries })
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

    /// Blend a colour over the framebuffer with 8-bit alpha.
    #[inline]
    fn blend(&mut self, x: usize, y: usize, c: (u8, u8, u8), a: u8) {
        if a == 0 || x >= self.w || y >= self.h {
            return;
        }
        if a == 255 {
            self.px(x, y, c);
            return;
        }
        let off = (y * self.stride + x) * self.bpp;
        if off + self.bpp > self.len {
            return;
        }
        let (r0, g0, b0) = unsafe {
            let p = self.buf.add(off);
            if self.bgr {
                (p.add(2).read_volatile(), p.add(1).read_volatile(), p.read_volatile())
            } else {
                (p.read_volatile(), p.add(1).read_volatile(), p.add(2).read_volatile())
            }
        };
        let mix = |dst: u8, src: u8| -> u8 {
            ((dst as u32 * (255 - a as u32) + src as u32 * a as u32) / 255) as u8
        };
        self.px(x, y, (mix(r0, c.0), mix(g0, c.1), mix(b0, c.2)));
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
        let base = (code as usize - 32) * GH * GW;
        for row in 0..GH {
            for col in 0..GW {
                let a = FONT[base + row * GW + col];
                if a == 0 {
                    continue;
                }
                for dy in 0..scale {
                    for dx in 0..scale {
                        self.blend(x + col * scale + dx, y + row * scale + dy, c, a);
                    }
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


/// Boot Windows PE from the install media: fetch the loader, BCD, boot.sdi and
/// boot.wim, build a FAT16 image with them, expose it as a block device and
/// start bootmgfw from it.
fn boot_windows(server: [u8; 4], media: &str, image: Handle) -> Result<(), String> {
    let _ = uefi::println!("win: media={media}");

    let loader = net::tftp_get(server, &alloc::format!("{media}efi/boot/bootx64.efi"))?;
    let _ = uefi::println!("win: bootmgfw {} bytes", loader.len());
    let bcd = net::tftp_get(server, &alloc::format!("{media}efi/microsoft/boot/bcd"))?;
    let _ = uefi::println!("win: bcd {} bytes", bcd.len());
    let sdi = net::tftp_get(server, &alloc::format!("{media}boot/boot.sdi"))?;
    let _ = uefi::println!("win: boot.sdi {} bytes", sdi.len());
    let wim = net::tftp_get(server, &alloc::format!("{media}sources/boot.wim"))?;
    let _ = uefi::println!("win: boot.wim {} bytes", wim.len());

    let files = alloc::vec![
        (alloc::string::String::from("\\EFI\\BOOT\\BOOTX64.EFI"), loader.clone()),
        (alloc::string::String::from("\\EFI\\Microsoft\\Boot\\BCD"), bcd.clone()),
        (alloc::string::String::from("\\boot\\bcd"), bcd),
        (alloc::string::String::from("\\boot\\boot.sdi"), sdi),
        (alloc::string::String::from("\\sources\\boot.wim"), wim),
    ];
    let _ = uefi::println!("win: building fat16 image");
    let img = fat16::Fat16::build(&files, 0x504f_4c31).ok_or("fat16: image too large")?;
    let volume_id = img.volume_id;
    let total = img.total_sectors;
    let _ = uefi::println!("win: image has {total} sectors");

    let disk = fat16::install(img).map_err(|e| alloc::format!("block io: {e:?}"))?;
    let _ = uefi::println!("win: block device ready");

    // Windows may open SimpleFileSystem on the same device before falling back
    // to its own FAT driver; expose the same tree both ways.
    let mut sfs = vfs::Vfs::new();
    for (path, data) in &files {
        sfs.add(path, data.clone());
    }
    sfs.seal();
    vfs::install_on(disk, alloc::boxed::Box::new(sfs))
        .map_err(|e| alloc::format!("simple fs: {e:?}"))?;
    let _ = uefi::println!("win: simple fs ready");

    let child = fat16::load_from(disk, &loader, "\\EFI\\BOOT\\BOOTX64.EFI", image, volume_id, total)
        .map_err(|e| alloc::format!("load bootmgfw: {e:?}"))?;
    let _ = uefi::println!("win: starting bootmgfw");
    uefi::boot::start_image(child).map_err(|e| alloc::format!("start bootmgfw: {e:?}"))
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

    let _ = writeln!(
        st.stdout(),
        "polaris-boot: pack ok, entries={} first_kind={}",
        pack.entries.len(),
        pack.entries.first().map(|e| e.kind).unwrap_or(9)
    );

    // Grab a lease up front so the first Enter is not delayed.
    if let Err(e) = net::dhcp() {
        let _ = writeln!(st.stdout(), "polaris-boot: dhcp failed: {e}");
    }

    let mut selected = 0usize;
    let mut message: Option<String> = None;

    let _ = writeln!(st.stdout(), "polaris-boot: entering menu loop");
    loop {
        draw_menu(&pack, selected, message.as_deref());
        let _ = writeln!(st.stdout(), "polaris-boot: drawn, waiting for key");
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
                    let e = &pack.entries[selected];
                    if e.kind == 1 {
                        let r = boot_windows(pack.server, e.media, image);
                        let msg = match r {
                            Ok(()) => alloc::string::String::from("windows returned unexpectedly"),
                            Err(x) => {
                                let _ = uefi::println!("win: FAILED: {x}");
                                x
                            }
                        };
                        message = Some(msg);
                        continue;
                    }
                    match net::tftp_get(pack.server, e.kernel) {
                        Ok(kernel) => {
                            let mut initrd: Vec<u8> = Vec::new();
                            let mut err = None;
                            for path in &e.initrds {
                                match net::tftp_get(pack.server, path) {
                                    Ok(d) => initrd.extend_from_slice(&d),
                                    Err(x) => {
                                        err = Some(x);
                                        break;
                                    }
                                }
                            }
                            if let Some(x) = err {
                                message = Some(x);
                                continue;
                            }
                            match bootx86::boot(&kernel, &initrd, e.cmdline) {
                                Ok(()) => message = Some("kernel returned unexpectedly".into()),
                                Err(x) => message = Some(x),
                            }
                        }
                        Err(x) => message = Some(x),
                    }

                }
            }
        }
    }
}
