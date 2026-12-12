# Polaris

Self-hosted network boot server. One CLI, one TOML file, an ISO library, and
two menus: an iPXE text menu (boots everything) and a graphical UEFI menu with
a wallpaper and its own renderer (`polaris-boot`, Linux only).

```
polaris  entry list        # what can boot
polaris  iso add x.iso     # inspect ISO, extract kernel+initrd, add entry
polaris  menu render       # regenerate /srv/pxe/http/menu.ipxe
polaris  boot install      # build the graphical EFI menu (polaris-boot.efi)
polaris  doctor            # file/permission/menu sanity checks
polaris  serve             # built-in HTTP server, for tests without nginx
```

## Layout

```
/srv/pxe/library.toml          # the whole configuration
/srv/pxe/http/                 # served at http://<host>/pxe/
    menu.ipxe                  # generated iPXE menu (the complete one)
    boot/polaris-boot.efi      # generated graphical menu (Linux only)
    netboot/<entry>/           # kernel + initrd extracted from ISOs
    archiso/<entry>/arch/      # archiso tree (squashfs lives next to kernels)
    iso/                       # the ISOs themselves
/srv/pxe/tftp/ipxe/            # snponly.efi (UEFI) + undionly.kpxe (BIOS)
```

`library.toml` is the single source of truth: groups, labels, boot commands,
default entry and timeout. `menu render` and `boot install` are pure functions
of it, so nothing drifts.

## Adding an installer

```bash
polaris iso add /srv/pxe/http/iso/debian-13.7.0-amd64-netinst.iso \
    --label "Debian 13.7 (netinst, x64)" --group Linux
```

What it does:

1. reads the ISO with its own ISO9660/Joliet parser (no mount, no root),
2. recognises the distro from the file layout (Debian/Ubuntu/Arch/Fedora/
   openSUSE/Alpine, plus a generic kernel+initrd fallback),
3. streams kernel and initrd into `netboot/<id>/`,
4. copies `arch/` out for archiso images (they need the squashfs beside the
   kernels),
5. writes an entry with the right cmdline (`archiso_http_srv=...` etc.).

Windows entries are added by hand because they use wimboot:

```bash
polaris entry add --id win11 --label "Windows 11 25H2" --group Windows \
    --kind windows --wimboot wimboot \
    --file win/win11/winpeshl.ini:winpeshl.ini \
    --file win/win11/startup.bat:startup.bat \
    --file win/win11/boot.wim:boot.wim
```

## How the pieces relate

```
PXE firmware --TFTP--> snponly.efi (iPXE)
                          |
                          +--> menu.ipxe              complete text menu
                          |      Linux, Windows (wimboot), netboot.xyz,
                          |      local disk, shell
                          |
                          +--> boot/polaris-boot.efi  graphical menu
                                 |
                                 +--> DHCP via PXE Base Code
                                 +--> TFTP kernel + initrd
                                 +--> boot_params + e820
                                 +--> ExitBootServices
                                 +--> jump to the kernel's 64-bit entry
```

Two menus, on purpose:

* **`menu.ipxe` is authoritative.** Every entry lives here, including the two
  Windows installers (iPXE + wimboot), netboot.xyz, local disk and the shell.
* **`polaris-boot.efi` is the pretty one.** It draws its own UI on the GOP
  framebuffer and boots Linux images directly: it downloads `vmlinuz`/`initrd`
  over the firmware's PXE Base Code TFTP client, builds a `boot_params` zero
  page plus an e820 map from the UEFI memory map, leaves boot services and
  jumps to the kernel's 64-bit entry point.

Windows stays in the text menu because `bootmgfw` refuses synthetic devices:
a FAT16 image served through `EFI_BLOCK_IO_PROTOCOL` with a real `HD()` device
path is accepted, but bootmgr then spins without issuing a single block read.
wimboot works by patching bootmgr's file I/O instead of pretending to be a
disk, and porting that patching is not worth the maintenance.

## Notes and known limits

- Menu text must stay ASCII: the iPXE font has no CJK glyphs. `doctor` warns.
- iPXE text mode only shows 20 rows; the renderer drops decorations (note,
  blank separators, bottom rule) before it drops any entry.
- The graphical menu's kernel/initrd come over TFTP, so `boot install`
  hard-links them into the TFTP root (`/srv/pxe/tftp/netboot/...`). No dnsmasq
  change is needed.
- Restarting the TFTP/DHCP side is not needed to change a menu: everything is
  plain files under `/srv/pxe/http`.

## Build

```bash
cargo build --release          # needs clap/serde/toml/tiny-http from crates.io
```

`boot install` needs the `x86_64-unknown-uefi` Rust target
(`rustup target add x86_64-unknown-uefi`) and the `boot/` source tree next to
the CLI (or `POLARIS_BOOT_SRC`).
