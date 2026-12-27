#!/bin/sh
# Build baxter and install it for this user, with a menu entry and its icon.
set -eu
cd "$(dirname "$0")"

cargo build --release

bin="$HOME/.local/bin/baxter"
data="${XDG_DATA_HOME:-$HOME/.local/share}"
entry="$data/applications/baxter.desktop"
install -Dm755 "${CARGO_TARGET_DIR:-target}/release/baxter" "$bin"
for icon in assets/icons/*.png; do
    install -Dm644 "$icon" "$data/icons/hicolor/$(basename "$icon" .png)/apps/baxter.png"
done
mkdir -p "$data/applications"
# The full path, as ~/.local/bin may not be in the PATH of the desktop session
while IFS= read -r line; do
    case $line in
        Exec=*) printf 'Exec="%s"\n' "$bin" ;;
        *) printf '%s\n' "$line" ;;
    esac
done < assets/baxter.desktop > "$entry"

# Only caches: the entry and the icon also work without them
update-desktop-database -q "$data/applications" 2>/dev/null || true
gtk-update-icon-cache -qtf "$data/icons/hicolor" 2>/dev/null || true
echo "Installed $bin and a menu entry."
