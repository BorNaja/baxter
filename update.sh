#!/bin/sh
# Copy the newest code from GitHub over this folder, then install it.
set -eu

main() {
    dir=$(cd "$(dirname "$0")" && pwd)
    tmp=$(mktemp -d)
    trap 'rm -rf "$tmp"' EXIT
    git clone --quiet --filter=blob:none https://github.com/BorNaja/baxter "$tmp/repo"
    # The build cannot ask git: this folder has no history, or that of an older commit
    version=$(git -C "$tmp/repo" describe --tags --always)
    # Copying it would replace this folder's own history, if it has one
    rm -rf "$tmp/repo/.git"

    changed=$(cd "$tmp/repo" && find . -type f | sort | while IFS= read -r file; do
        cmp -s "$file" "$dir/$file" || printf '  %s\n' "${file#./}"
    done)
    # Rust takes in files by their place, so one that GitHub no longer has can break the build
    gone=
    if [ -d "$dir/src" ]; then
        gone=$(cd "$dir" && find src ! -type d | sort | while IFS= read -r file; do
            [ -e "$tmp/repo/$file" ] || printf '  %s\n' "$file"
        done)
    fi
    if [ -z "$changed$gone" ]; then
        echo "Already up to date."
        return
    fi
    if [ -n "$changed" ]; then
        printf 'GitHub differs from this folder in:\n%s\n' "$changed"
    fi
    if [ -n "$gone" ]; then
        printf 'GitHub no longer has these, which will be removed:\n%s\n' "$gone"
    fi
    printf 'Make this folder like GitHub here, even if yours are newer? A backup is made first. [y/N] '
    read -r answer
    case $answer in
        [Yy]*) ;;
        *) echo "Nothing changed."; return ;;
    esac

    backup="$dir-backup-$(date +%Y%m%d-%H%M%S).tar.gz"
    tar -czf "$backup" -C "$dir" --exclude=./target .
    echo "The folder as it was is in $backup"
    rm -rf "${dir:?}/src"
    cp -a "$tmp/repo/." "$dir/"
    echo "Updated."
    # Also puts the new menu entry and icon in place
    BAXTER_VERSION=$version "$dir/install.sh"
}

# One line after a function: the shell has read it all before this file is overwritten
main "$@"; exit
