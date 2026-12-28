#!/bin/sh
# Remove what install.sh added. Comics, settings, the history and the cache stay, unless
# asked otherwise.
set -eu

usage() {
    cat <<'END'
Usage: ./uninstall.sh [--purge] [--dry-run]

Removes the baxter program, its menu entry and its icon.

  --purge, --remove-data  Also remove the settings with their API keys, the download history,
                          the caches and unfinished downloads. This cannot be undone.
                          Without it, you are asked if this runs in a terminal; the default is no.
  --dry-run               Only say what would be removed
  -h, --help              Show this

Never removed: your comics, comics that baxter could not move out of its cache (kept-*), a
staging directory of your own choice, and any file that baxter did not make.
END
}

purge=no
dry=no
for option; do
    case $option in
        --purge | --remove-data) purge=yes ;;
        --dry-run) dry=yes ;;
        -h | --help) usage; exit ;;
        *) echo "Unknown option: $option" >&2; usage >&2; exit 2 ;;
    esac
done

# baxter's own directory, below $1 or else $2 in the home directory. Like baxter, it takes no
# relative path.
own_dir() {
    case $1 in
        /*) printf '%s/baxter' "${1%/}" ;;
        *) printf '%s/%s/baxter' "${HOME%/}" "$2" ;;
    esac
}

case ${HOME:-} in
    /*) ;;
    *) echo "HOME is not set to a full path" >&2; exit 1 ;;
esac
config=$(own_dir "${XDG_CONFIG_HOME:-}" .config)
data=$(own_dir "${XDG_DATA_HOME:-}" .local/share)
cache=$(own_dir "${XDG_CACHE_HOME:-}" .cache)

# Remove the file $1, or only name it
file() {
    [ -f "$1" ] || [ -L "$1" ] || return 0
    found=yes
    if [ "$act" = remove ]; then
        rm -f -- "$1"
    fi
    echo "  $1"
}

# The same for a copy that baxter kept, which has only digits after "backup-" or "corrupt-"
copy() {
    number=${1##*/}
    number=${number#*-}
    case ${number%.*} in
        '' | -* | *- | *[!0-9-]*) ;;
        *) file "$1" ;;
    esac
}

# The files $2 and *.tmp of the cache $1, which may be thousands
cached() {
    [ -d "$1" ] || return 0
    count=$(find "$1/" -maxdepth 1 -type f \( -name "$2" -o -name '*.tmp' \) | wc -l)
    if [ "$count" -gt 0 ]; then
        found=yes
        if [ "$act" = remove ]; then
            find "$1/" -maxdepth 1 -type f \( -name "$2" -o -name '*.tmp' \) -exec rm -f -- {} +
        fi
        echo "  $1 ($((count)) files)"
    fi
    empty "$1"
}

# An unfinished download. The only place where a whole directory goes, so its name is checked.
unfinished() {
    name=${1##*/baxter-}
    case $name in
        *[!0-9-]* | *-*-* | -* | *-) return 0 ;;
        *-*) ;;
        *) return 0 ;;
    esac
    if [ "$1" != "$cache/staging/baxter-$name" ] || [ -L "$1" ] || [ ! -d "$1" ]; then
        return 0
    fi
    # An earlier version left comics in there that it could not move, and said so
    if grep -h '"error"' "$data"/history.json "$data"/history.corrupt-*.json 2>/dev/null | grep -qF "baxter-$name"; then
        echo "  Kept $1: it may hold a comic"
        return 0
    fi
    found=yes
    if [ "$act" = remove ]; then
        rm -rf -- "$1"
    fi
    echo "  $1 (unfinished download)"
}

# Remove the directory $1 if nothing is left in it
empty() {
    if [ "$act" = remove ] && [ -d "$1" ]; then
        rmdir -- "$1" 2>/dev/null || echo "  Kept $1: it holds other files"
    fi
}

# Name all data that baxter stored, and remove it if $1 is "remove". By name, as people may
# keep other files beside it.
stored() {
    act=$1
    found=no
    cached "$cache/covers" '*.img'
    cached "$cache/comicvine" '*.json'
    # Before the history, which it looks at
    for dir in "$cache/staging"/baxter-*; do unfinished "$dir"; done
    empty "$cache/staging"
    empty "$cache"
    for name in "$data"/history.corrupt-*.json; do copy "$name"; done
    for name in history.json history.json.tmp history.lock instance.lock; do file "$data/$name"; done
    empty "$data"
    for name in "$config"/config.backup-*.toml "$config"/config.corrupt-*.toml; do copy "$name"; done
    for name in config.toml config.toml.tmp; do file "$config/$name"; done
    empty "$config"
}

# Whether baxter may run, which would lose its downloads and write its files again; $why says
# so. If not, it cannot start until this ends. baxter 0.1.0 locks only the history.
running() {
    why="baxter is running. Close it first"
    [ -f "$data/instance.lock" ] || [ -f "$data/history.lock" ] || return 1
    if ! command -v flock >/dev/null; then
        why="Without the program flock, it cannot be told whether baxter is running"
        return 0
    fi
    if [ -f "$data/instance.lock" ]; then
        exec 8<"$data/instance.lock"
        flock -n 8 || return 0
    fi
    if [ -f "$data/history.lock" ]; then
        exec 9<"$data/history.lock"
        flock -n 9 || return 0
    fi
    return 1
}

if [ "$purge" = yes ] && [ "$dry" = no ] && running; then
    echo "$why; nothing was removed." >&2
    exit 1
fi

apps="${XDG_DATA_HOME:-$HOME/.local/share}"
if [ "$dry" = yes ]; then
    echo "Would remove:"
    act=name
    for name in "$HOME/.local/bin/baxter" "$apps/applications/baxter.desktop" "$apps"/icons/hicolor/*/apps/baxter.png; do
        file "$name"
    done
    if [ "$purge" = yes ]; then
        stored name
    fi
    echo "Nothing was removed."
    exit
fi

rm -f "$HOME/.local/bin/baxter" \
    "$apps/applications/baxter.desktop" \
    "$apps"/icons/hicolor/*/apps/baxter.png
update-desktop-database -q "$apps/applications" 2>/dev/null || true
gtk-update-icon-cache -qtf "$apps/icons/hicolor" 2>/dev/null || true

if [ "$purge" = no ] && [ -t 0 ] && [ -t 1 ]; then
    echo "Data that baxter stored:"
    stored name
    if [ "$found" = no ]; then
        echo "  None"
    elif running; then
        echo "$why; this stays. Run this with --purge to remove it."
    else
        printf 'Remove this too, with settings and API keys? It cannot be undone. [y/N] '
        read -r answer || answer=
        case $answer in
            [Yy] | [Yy][Ee][Ss]) purge=yes ;;
        esac
    fi
fi
if [ "$purge" = yes ]; then
    echo "Removing the data that baxter stored:"
    stored remove
    [ "$found" = yes ] || echo "  None"
    echo "Removed baxter and its data. Kept your comics."
else
    echo "Removed baxter. Kept your comics, $config, $data and $cache."
fi
