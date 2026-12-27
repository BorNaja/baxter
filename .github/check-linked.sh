#!/bin/sh
# Fail if the Linux binary $1 links more than the C library, or does not say why it cannot
# open a window without a display.
set -eu
bin=$1

echo "Linked:"
readelf -d "$bin" | grep NEEDED
if readelf -d "$bin" | grep NEEDED | grep -vE '\[(libc|libm|libgcc_s|ld-linux-x86-64)\.so'; then
    echo "The libraries above are not expected" >&2
    exit 1
fi

status=0
said=$(env -u DISPLAY -u WAYLAND_DISPLAY -u WAYLAND_SOCKET timeout 20 "$bin" 2>&1) || status=$?
echo "Without a display, exit code $status: $said"
case $status:$said in
    "1:Error: There is no display"*) ;;
    *)
        echo "Expected exit code 1 and an error about the display" >&2
        exit 1
        ;;
esac
echo "Only the C library is linked, and the binary starts"
