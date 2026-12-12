# Polaris

[![ci](https://github.com/monkey-wenjun/polaris/actions/workflows/ci.yml/badge.svg)](https://github.com/monkey-wenjun/polaris/actions/workflows/ci.yml)
[![release](https://img.shields.io/github/v/release/monkey-wenjun/polaris)](https://github.com/monkey-wenjun/polaris/releases)
[![license: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)

Self-hosted network boot server. One Rust binary, one TOML file, one ISO
library — and a boot menu that looks deliberate instead of the usual blue
GRUB box.

![The Polaris boot menu](docs/menu.png)

Installing an OS over the network should not need a USB stick, an image
writer, or a proprietary appliance. Polaris turns a directory of ISOs into a
PXE/iPXE server: drop an ISO in, it works out the kernel, initrd and command
line, regenerates the menu, and the next machine that boots over the network
sees it.

* **One static binary.** No Python, no database, no daemon to babysit beyond
  an HTTP server.
* **Own ISO reader.** Kernel and initrd are extracted without mounting and
  without root.
* **Everything is a file.** `library.toml` is the whole configuration; menus
  are pure functions of it.
* **Boots what people actually install.** Debian, Ubuntu, Arch, Fedora,
  openSUSE, Alpine, plus anything with a kernel+initrd pair, Windows setup via
  wimboot, and netboot.xyz for the long tail.
* **Two menus.** an iPXE text menu that boots everything, and an optional
  graphical UEFI menu rendered on the GOP framebuffer (Linux entries only).

## Install

On the machine that will be the boot server (it needs to be on the same L2
segment as the clients):

```bash
git clone https://github.com/monkey-wenjun/polaris
cd polaris
sudo ./install.sh
```

`install.sh` is deliberately boring: it installs the binary to
`/usr/local/bin`, creates `/srv/pxe/{http,tftp}`, writes a starter
`library.toml`, fetches the iPXE firmware into the TFTP root, writes a dnsmasq
drop-in, and installs a systemd unit. It never overwrites an existing library
or ISO.

Then add an installer and check the result:

```bash
polaris iso add /srv/pxe/http/iso/debian-13.7.0-amd64-netinst.iso \
    --label "Debian 13.7 (netinst, x64)"
polaris doctor
sudo systemctl try-restart dnsmasq     # pick up the PXE drop-in
```

Boot any machine on the LAN with network boot enabled.

## Commands

```
polaris init                  create a starter library.toml
polaris iso add <iso>         inspect an ISO, extract kernel+initrd, add an entry
polaris iso list              ISOs under <root>/iso
polaris entry add|list|show   hand-written entries (Windows, custom scripts)
polaris entry enable|disable  show/hide without deleting
polaris menu render           regenerate <root>/menu.ipxe
polaris menu show             print the menu (no write)
polaris boot install          build the graphical EFI menu
polaris doctor                file / permission / menu checks
polaris serve                 built-in HTTP server (no nginx needed)
polaris service install       install + start the systemd unit
polaris config get|set        title, http-base, root, default, timeout-ms
```

Every command takes `--library <path>` (or `PXE_LIBRARY`), so several
independent servers can live on one host.

## Adding installers

```bash
polaris iso add /srv/pxe/http/iso/ubuntu-26.04.1-live-server-amd64.iso \
    --label "Ubuntu 26.04.1 LTS (live server, x64)"
```

Polaris reads the ISO with its own ISO9660/Joliet parser, recognises the
distro from the file layout, streams the kernel and initrd into
`<root>/netboot/<id>/`, copies the archiso tree when the distro needs it, and
writes an entry with the right command line (`archiso_http_srv=…`, `url=…`,
`ip=dhcp`, …). No mount, no loop device, no root.

Windows has no kernel+initrd pair, so those entries are written by hand and
booted with [wimboot](https://ipxe.org/wimboot):

```bash
polaris entry add --id win11 --label "Windows 11 25H2 (zh-CN x64)" \
    --kind windows --wimboot wimboot \
    --file win/win11/winpeshl.ini:winpeshl.ini \
    --file win/win11/startup.bat:startup.bat \
    --file win/win11/boot.wim:boot.wim
```

## The menu

The text menu is plain iPXE, so it costs nothing to serve and works on every
firmware. Two details make it look like a product rather than a debug screen:

**80×25 console.** Firmware normally hands iPXE a 160×50 GOP text mode, which
draws the menu in a corner with tiny glyphs. `patches/ipxe-80x25.patch` asks
the firmware for 80×25 instead: glyphs get twice as large, the menu fills the
width, and the firmware centres the text area. The same patch also renders
byte `0xFF` as a plain space: some firmware draws the UTF-8 replacement
character as a box, which turns the padding into visible garbage. `install.sh`
uses upstream firmware by default; run `contrib/build-ipxe.sh` to build the
patched one.

**Aligned columns.** iPXE re-splits `item` arguments on whitespace, so runs of
spaces collapse and tables do not line up. Byte `0xFF` is drawn as a blank
cell by the console font but is not whitespace, so Polaris pads with `0xFF`
and the size column, header and labels all line up:

```
   DIR   ISO  BOOT  MENU
- - - - - - - - - - - - - - - - - - - - - - - - - - - -
  1.5G  Arch Linux 2026.09 (install / live)
  756M  Debian 13.7 (netinst, x64)
  8.5G  Windows 11 26H2  (26300, zh-CN x64)
     -  Boot from local disk
```

Menu text must stay ASCII (the iPXE font has no CJK glyphs); `doctor` warns if
an entry breaks that. The renderer also respects iPXE's 20-row limit: it drops
decorations before it ever drops an entry.

The graphical menu (`polaris boot install`) is a self-contained UEFI
application: GOP-drawn UI, its own anti-aliased font, TFTP download of kernel
and initrd through the firmware's PXE Base Code, then a real 64-bit jump with
`boot_params`, e820 and page tables. It boots Linux; Windows stays on the text
menu because `bootmgfw` rejects synthetic block devices (wimboot works by
patching file I/O instead, which is not worth porting).

## How it fits together

```
PXE firmware --TFTP--> snponly.efi ----HTTP----> menu.ipxe ----> kernel + initrd
                        (iPXE)                   (generated)      (HTTP)
                            |
                            +---- chainload ----> wimboot / netboot.xyz / local disk
```

* **dnsmasq** answers DHCP, hands out the right firmware per architecture, and
  serves the TFTP root.
* **polaris serve** serves the HTTP root (nginx works too; the built-in server
  supports `Range`, so ISO downloads resume).
* **iPXE** runs `menu.ipxe`; every entry is either a kernel+initrd pair, a
  wimboot invocation, a chainload, or a local-boot/reboot/shell action.

Changing a menu never needs a daemon restart: render the file and the next
client reads it.

## Configuration

`/srv/pxe/library.toml`:

```toml
[server]
title = "POLARIS BOOT MENU"
root = "/srv/pxe/http"           # HTTP root; menus live here
http_base = "http://192.168.1.199"
default = "local"                # what autoboot picks
timeout_ms = 60000
note = ""                        # optional line under the title

[[entries]]
id = "debian-13-7"
label = "Debian 13.7 (netinst, x64)"
group = "Linux"                  # grouping hint; the menu sorts by kind
kind = "linux"                   # linux | windows | chain | local | reboot | shell | raw
kernel = "netboot/debian-13-7/linux"
initrd = ["netboot/debian-13-7/initrd.gz"]
cmdline = "console=tty0 console=ttyS0,115200n8"
iso = "iso/debian-13.7.0-amd64-netinst.iso"   # size shown in the menu
```

## Service

```bash
sudo polaris service install --bind 0.0.0.0:80
polaris service status
sudo polaris service uninstall
```

The unit runs `polaris serve` as a dedicated user with only
`CAP_NET_BIND_SERVICE`, `ProtectSystem=strict` and no home access. DHCP/TFTP
stay with dnsmasq — Polaris does not try to be a DHCP server.

## Build

```bash
cargo build --release                       # the CLI
rustup target add x86_64-unknown-uefi
cargo build --release --manifest-path boot/Cargo.toml --target x86_64-unknown-uefi
```

The graphical app is built from `boot/` and embedded into the CLI's pack.
`install.sh` builds the CLI for you if `cargo` is around.

## Layout

```
src/                CLI: library, ISO reader, recipes, menu renderer, HTTP server
boot/               graphical UEFI menu (uefi-rs): GOP UI, TFTP, bzImage loader
patches/            iPXE patch for the 80x25 console
contrib/            helper scripts (patched iPXE build)
site/               the boot.awen.me landing page (screenshot: docs/site.png)
install.sh          one-shot server setup
```

## Limits worth knowing

* PXE needs the server on the same broadcast domain (or a DHCP relay with
  option 66/67 pointing at it).
* The text menu shows 20 rows; keep the library focused or use groups.
* Windows setup needs the media extracted and shared over SMB — wimboot boots
  the PE, which then reads the install media from a share.
* `polaris-boot.efi` is Linux-only by design (see above).
* No container image on purpose: DHCP and TFTP need the host's broadcast
  domain. Run Polaris on the machine that owns the LAN, not behind a bridge.
* Ubuntu's live-server `url=` boot downloads the whole ISO into RAM. Budget
  RAM >= ISO size + 2 GB, or casper drops to an initramfs shell with
  `No space left on device`.

## License

MIT. See [LICENSE](LICENSE).

Author: 阿文 · <https://www.awen.me>
