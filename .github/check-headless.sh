#!/bin/sh
# Fail if the commands of the Linux binary $1 load a GUI library.
set -eu
bin=$1
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
export XDG_CONFIG_HOME="$work" XDG_DATA_HOME="$work" XDG_CACHE_HOME="$work"

echo "Linked:"
readelf -d "$bin" | grep NEEDED
if readelf -d "$bin" | grep NEEDED | grep -vE '\[(libc|libm|libgcc_s|ld-linux-x86-64)\.so'; then
    echo "The libraries above are not expected" >&2
    exit 1
fi

for command in search get sync; do
    "$bin" "$command" --help > /dev/null
done
# iced opens its libraries only as it runs, so these go past reading the arguments. They
# fail soon and reach no server: nothing listens on port 9, and no sync is set up.
export LD_DEBUG=libs LD_DEBUG_OUTPUT="$work/loaded"
"$bin" get -o "$work" http://127.0.0.1:9/ || true
"$bin" sync --dry-run || true
unset LD_DEBUG LD_DEBUG_OUTPUT
grep -q 'calling init: .*libc\.so' "$work"/loaded.*
if grep -hE 'calling init: .*/lib(wayland|X|x|vulkan|GL|EGL|gbm|drm)' "$work"/loaded.*; then
    echo "The GUI libraries above were loaded" >&2
    exit 1
fi
echo "No GUI library is linked or loaded"
