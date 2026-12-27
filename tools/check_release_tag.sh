#!/usr/bin/env bash
# SPDX-License-Identifier: MIT
# From iannitram/ACNH-Universal tools/check_release_tag.sh at commit b7cc8f74405e32454a227ebd36d80239091b688a
# (templates/LICENSE has the copyright lines). Copy it to <port>/tools/: by default it reads ../Cargo.toml.
#
# Check that a release tag matches the workspace version in Cargo.toml.
# Usage: check_release_tag.sh <tag> [<Cargo.toml>]
# Exits 0 only when <tag> equals "v" plus the version under [workspace.package] of the manifest.
# The manifest defaults to the Cargo.toml one folder above this script's, whatever the current directory is.

set -euo pipefail

tag="${1:-}"
manifest="${2:-$(dirname "${BASH_SOURCE[0]}")/../Cargo.toml}"

if [ -z "$tag" ]; then
    echo "ERROR: No tag provided" >&2
    exit 1
fi

if [ ! -f "$manifest" ]; then
    echo "ERROR: Manifest file does not exist: $manifest" >&2
    exit 1
fi

# Extract the workspace version from the manifest (CR stripped for a Windows checkout; same awk program as
# build_version.sh).
version=$(tr -d '\r' < "$manifest" | awk '/^\[/{p=($0=="[workspace.package]")} p&&/^version[ \t]*=/{gsub(/^[^"]*"|".*$/,""); print; exit}')

if [ -z "$version" ]; then
    echo "ERROR: Manifest has no [workspace.package] version" >&2
    exit 1
fi

expected="v$version"

if [ "$tag" != "$expected" ]; then
    echo "release tag '$tag' is not v<workspace version>: expected $expected" >&2
    exit 1
fi
