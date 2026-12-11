# Polaris

Self-hosted network boot server. One CLI, one TOML file, an ISO library, and
two menus: an iPXE text menu (works everywhere, boots everything) and a themed
GRUB graphical menu (background image, real fonts, highlight bar).

```
polaris  entry list        # what can boot
polaris  iso add x.iso     # inspect ISO, extract kernel+initrd, add entry
polaris  menu render       # regenerate /srv/pxe/http/menu.ipxe
polaris  grub install      # build the graphical menu + theme
polaris  doctor            # file/permission/menu sanity checks
polaris  serve             # built-in HTTP server, for tests without nginx
```

## Layout

```
/srv/pxe/library.toml          # the whole configuration
/srv/pxe/http/                 # served at http://<host>/pxe/
    menu.ipxe                  # generated iPXE menu
    grub/                      # generated GRUB payload
        grubx64.efi            #   baked theme + fonts + stub config
        grub.cfg               #   fetched at boot
        stub/<entry>/          #   per-entry iPXE + autoexec.ipxe (Windows)
    netboot/<entry>/           # kernel + initrd extracted from ISOs
    archiso/<entry>/arch/      # archiso tree (squashfs lives next to kernels)
    iso/                       # the ISOs themselves
/srv/pxe/tftp/ipxe/            # snponly.efi (UEFI) + undionly.kpxe (BIOS)
```

`library.toml` is the single source of truth: groups, labels, boot commands,
default entry and timeout. `menu render` and `grub install` are pure functions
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
                          +--> menu.ipxe        text menu, every entry
                          |
                          +--> boot/polaris-boot.efi   our own UEFI menu
                                   |
                                   +--> DHCP + TFTP kernel/initrd
                                   +--> build boot_params + e820
                                   +--> ExitBootServices
                                   +--> jump to the kernel's 64-bit entry
```

`polaris-boot` is a small UEFI application written in Rust that draws the menu
itself on the GOP framebuffer and boots Linux images directly: it downloads
`vmlinuz`/`initrd` over the firmware's PXE Base Code TFTP client, builds a
`boot_params` zero page plus an e820 map from the UEFI memory map, leaves boot
services and jumps to the kernel's 64-bit entry point.

The iPXE text menu stays as the complete menu (Windows via wimboot,
netboot.xyz, local disk, shell). The graphical menu covers Linux only: wimboot
is a 32-bit bzImage, and an image loaded from a memory buffer has no device
handle, which iPXE's EFI startup refuses.

## Notes and known limits

- Menu text must stay ASCII: the iPXE font has no CJK glyphs. `doctor` warns.
- iPXE text mode only shows 20 rows; the renderer drops decorations (note,
  blank separators, bottom rule) before it drops any entry.
- GRUB 2.12 requires kernel protocol >= 2.11 and 64-bit kernels; wimboot is a
  32-bit bzImage, hence the iPXE stub detour.
- GRUB's HTTP device needs an explicit `:80`, but `chainloader` needs the bare
  host (it re-resolves the server itself).
- Restarting the TFTP/DHCP side is not needed to change a menu: everything is
  plain files under `/srv/pxe/http`.

## Build

```bash
cargo build --release          # needs clap/serde/toml/tiny-http from crates.io
```

`grub install` additionally needs `grub2-mkstandalone` and `grub2-mkfont`
(fedora: `grub2-efi-x64-modules`, `grub2-tools-extra`) plus a TTF font
(`liberation-sans-fonts`).
