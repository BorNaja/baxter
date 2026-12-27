#!/bin/sh
# Remove what install.sh added. Comics, settings, the history and the cache stay.
set -eu
data="${XDG_DATA_HOME:-$HOME/.local/share}"
rm -f "$HOME/.local/bin/baxter" \
    "$data/applications/baxter.desktop" \
    "$data"/icons/hicolor/*/apps/baxter.png
update-desktop-database -q "$data/applications" 2>/dev/null || true
gtk-update-icon-cache -qtf "$data/icons/hicolor" 2>/dev/null || true
echo "Removed baxter. Kept your comics, ${XDG_CONFIG_HOME:-$HOME/.config}/baxter, $data/baxter and ${XDG_CACHE_HOME:-$HOME/.cache}/baxter."
