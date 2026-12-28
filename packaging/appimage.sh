#!/bin/sh
# Make the AppImage $2 of the Linux binary $1, and check that it starts. Bundles no library:
# the binary links only the C library, and loads those for the display and the GPU itself.
set -eu
bin=$1
out=$(realpath "$2")
root=$(cd "$(dirname "$0")/.." && pwd)
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

fetch() {
    curl --proto '=https' --retry 5 --retry-connrefused -fsSL -o "$work/$1" "$2"
    echo "$3  $work/$1" | sha256sum -c -
}
from=https://github.com/AppImage
fetch appimagetool "$from/appimagetool/releases/download/1.9.1/appimagetool-x86_64.AppImage" \
    ed4ce84f0d9caff66f50bcca6ff6f35aae54ce8135408b3fa33abfc3cb384eb0
# Static, so that nobody needs libfuse2
fetch runtime "$from/type2-runtime/releases/download/20251108/runtime-x86_64" \
    2fca8b443c92510f1483a883f60061ad09b46b978b2631c807cd873a47ec260d
chmod +x "$work/appimagetool"

app=$work/baxter.AppDir
install -Dm755 "$bin" "$app/usr/bin/baxter"
install -Dm644 "$root/LICENSE" "$app/usr/share/licenses/baxter/LICENSE"
for icon in "$root"/assets/icons/*.png; do
    install -Dm644 "$icon" "$app/usr/share/icons/hicolor/$(basename "$icon" .png)/apps/baxter.png"
done
install -Dm644 "$root/assets/baxter.desktop" "$app/usr/share/applications/baxter.desktop"
ln -s usr/share/applications/baxter.desktop "$app/baxter.desktop"
ln -s usr/share/icons/hicolor/256x256/apps/baxter.png "$app/baxter.png"
ln -s baxter.png "$app/.DirIcon"
ln -s usr/bin/baxter "$app/AppRun"

# The build machine may lack FUSE
ARCH=x86_64 "$work/appimagetool" --appimage-extract-and-run --no-appstream --runtime-file "$work/runtime" "$app" "$out"

status=0
said=$(env -u DISPLAY -u WAYLAND_DISPLAY -u WAYLAND_SOCKET \
    timeout 60 "$out" --appimage-extract-and-run 2>&1) || status=$?
echo "Without a display, exit code $status: $said"
case $status:$said in
    "1:Error: There is no display"*) ;;
    *)
        echo "Expected exit code 1 and an error about the display" >&2
        exit 1
        ;;
esac
