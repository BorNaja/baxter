#!/bin/sh
# Make the disk image $3 of the macOS binaries $1 and $2, one for each kind of processor.
set -eu
out=$3
root=$(cd "$(dirname "$0")/.." && pwd)
version=$(sh "$root/packaging/version.sh")
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

app=$work/image/baxter.app
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
lipo -create "$1" "$2" -output "$app/Contents/MacOS/baxter"
lipo "$app/Contents/MacOS/baxter" -verify_arch arm64 x86_64
sed "s/@VERSION@/$version/" "$root/packaging/Info.plist" > "$app/Contents/Info.plist"
plutil -lint "$app/Contents/Info.plist"
# Fails if it is no valid icon
iconutil -c iconset "$root/assets/baxter.icns" -o "$work/baxter.iconset"
cp "$root/assets/baxter.icns" "$root/LICENSE" "$app/Contents/Resources/"

# After `lipo`, which breaks signatures. Without an Apple certificate, "-" signs for no one:
# Apple silicon runs nothing unsigned, and Gatekeeper still asks the user.
codesign --force --deep --sign - "$app"
codesign --verify --deep --strict --verbose=2 "$app"

# What the user drags the app to
ln -s /Applications "$work/image/Applications"
hdiutil create -volname baxter -srcfolder "$work/image" -fs HFS+ -format UDZO -ov "$out"
hdiutil verify "$out"

mkdir "$work/mounted"
hdiutil attach "$out" -readonly -nobrowse -mountpoint "$work/mounted"
status=0
{
    codesign --verify --deep --strict "$work/mounted/baxter.app" &&
        [ "$(readlink "$work/mounted/Applications")" = /Applications ] &&
        [ "$(plutil -extract CFBundleShortVersionString raw "$work/mounted/baxter.app/Contents/Info.plist")" = "$version" ]
} || status=1
hdiutil detach "$work/mounted" || hdiutil detach -force "$work/mounted"
exit $status
