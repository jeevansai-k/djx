#!/usr/bin/env bash
# Linux build helper for machines that have the ALSA runtime (libasound.so.2) but not the
# development package (libasound2-dev / alsa-lib-devel), e.g. without sudo access.
#
# cpal's alsa-sys only needs to *link* against libasound; it ships its own bindings. This script
# creates a pkg-config entry + linker symlink under rust/target/alsa-shim and prints the
# PKG_CONFIG_PATH to export:
#
#   export PKG_CONFIG_PATH="$(tool/alsa_link_shim.sh)${PKG_CONFIG_PATH:+:$PKG_CONFIG_PATH}"
#
# Installing libasound2-dev makes this unnecessary.
set -euo pipefail
root="$(cd "$(dirname "$0")/.." && pwd)"
shim="$root/rust/target/alsa-shim"
lib=""
for candidate in /usr/lib/x86_64-linux-gnu/libasound.so.2 /usr/lib/aarch64-linux-gnu/libasound.so.2 \
                 /usr/lib64/libasound.so.2 /usr/lib/libasound.so.2; do
  if [[ -e "$candidate" ]]; then lib="$candidate"; break; fi
done
if [[ -z "$lib" ]]; then
  echo "libasound.so.2 not found; install alsa-lib" >&2
  exit 1
fi
mkdir -p "$shim/lib/pkgconfig"
ln -sf "$lib" "$shim/lib/libasound.so"
cat > "$shim/lib/pkgconfig/alsa.pc" <<PC
prefix=$shim
libdir=\${prefix}/lib
includedir=/usr/include
Name: alsa
Description: ALSA link shim for $lib
Version: 1.2.11
Libs: -L\${libdir} -lasound
Cflags:
PC
echo "$shim/lib/pkgconfig"
