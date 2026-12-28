#!/bin/sh
# Print the version in Cargo.toml
set -eu
version=$(sed -n 's/^version = "\([^"]*\)"$/\1/p' "$(dirname "$0")/../Cargo.toml" | head -n 1)
[ -n "$version" ]
echo "$version"
