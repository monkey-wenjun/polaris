#!/usr/bin/env bash
#
# Build iPXE firmware with the 80x25 console patch and drop it into the TFTP
# root. Optional: Polaris works with upstream firmware, this only makes the
# menu text readable.
#
#   ./contrib/build-ipxe.sh                 # clone into ~/.cache/polaris/ipxe
#   IPXE_SRC=/opt/ipxe ./contrib/build-ipxe.sh
#   TFTP_ROOT=/srv/pxe/tftp ./contrib/build-ipxe.sh
#
# Needs git, gcc, binutils, make.

set -euo pipefail

ROOT=$(cd "$(dirname "$0")/.." && pwd)
IPXE_SRC=${IPXE_SRC:-$HOME/.cache/polaris/ipxe}
TFTP_ROOT=${TFTP_ROOT:-/srv/pxe/tftp}
JOBS=${JOBS:-$(nproc)}

if [ ! -d "$IPXE_SRC/.git" ]; then
    mkdir -p "$(dirname "$IPXE_SRC")"
    git clone --depth 1 https://github.com/ipxe/ipxe "$IPXE_SRC"
else
    echo "using existing checkout $IPXE_SRC"
fi

# Apply the patch only once; a second run should not fail.
if git -C "$IPXE_SRC" apply --check "$ROOT/patches/ipxe-80x25.patch" 2>/dev/null; then
    git -C "$IPXE_SRC" apply "$ROOT/patches/ipxe-80x25.patch"
    echo "applied patches/ipxe-80x25.patch"
else
    echo "patch already applied (or does not fit this checkout)"
fi

make -C "$IPXE_SRC/src" -j"$JOBS" bin-x86_64-efi/snponly.efi bin/undionly.kpxe

install -d -m 0755 "$TFTP_ROOT/ipxe"
install -m 0644 "$IPXE_SRC/src/bin-x86_64-efi/snponly.efi" "$TFTP_ROOT/ipxe/snponly.efi"
install -m 0644 "$IPXE_SRC/src/bin/undionly.kpxe" "$TFTP_ROOT/undionly.kpxe"

echo
echo "installed:"
echo "  $TFTP_ROOT/ipxe/snponly.efi"
echo "  $TFTP_ROOT/undionly.kpxe"
