#!/usr/bin/env bash
# Adds DJX to the app launcher/dock for the current user (icon + .desktop entry), pointing at a
# built bundle. Usage: tool/install_linux_desktop_entry.sh [debug|release]   (default: release)
# Undo: rm ~/.local/share/applications/dev.djx.djx.desktop ~/.local/share/icons/hicolor/256x256/apps/dev.djx.djx.png
set -euo pipefail
root="$(cd "$(dirname "$0")/.." && pwd)"
mode="${1:-release}"
bundle="$root/build/linux/x64/$mode/bundle"
if [[ ! -x "$bundle/djx" ]]; then
  echo "No $mode bundle yet: run 'flutter build linux --$mode' first" >&2
  exit 1
fi
icons="$HOME/.local/share/icons/hicolor/256x256/apps"
apps="$HOME/.local/share/applications"
mkdir -p "$icons" "$apps"
cp "$root/linux/runner/resources/app_icon.png" "$icons/dev.djx.djx.png"
sed "s|@EXEC@|$bundle/djx|" "$root/linux/packaging/dev.djx.djx.desktop" > "$apps/dev.djx.djx.desktop"
command -v update-desktop-database >/dev/null && update-desktop-database "$apps" || true
command -v gtk-update-icon-cache >/dev/null && gtk-update-icon-cache -q "$HOME/.local/share/icons/hicolor" || true
echo "Installed DJX launcher entry -> $bundle/djx"
