#!/usr/bin/env bash
# SPDX-License-Identifier: MIT
# From iannitram/ACNH-Universal tools/fetch_pinned.sh at b7cc8f74405e32454a227ebd36d80239091b688a,
# made game-neutral for iannitram/universal-libs templates/tools/.
#
# Download a URL to a file and check it against the SHA-256 recorded in downloads.sha256, the table next
# to this script (<port>/tools/downloads.sha256).
# Usage: tools/fetch_pinned.sh <url> <output-file>
# A URL with no recorded checksum is refused before anything is downloaded. The download goes to
# <output-file>.part first; a failed download or a checksum mismatch deletes it and fails, so
# <output-file> only ever holds a checked file.
set -euo pipefail

[ $# -eq 2 ] || { echo "usage: $0 <url> <output-file>" >&2; exit 2; }
url=$1
out=$2
table=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/downloads.sha256

want=
[ -f "$table" ] && want=$(tr -d '\r' < "$table" | awk -v u="$url" '/^#/ { next } $2 == u { print $1; exit }')
if [ -z "$want" ]; then
    echo "error: no recorded SHA-256 for $url; add it to $table" >&2
    exit 1
fi

sha256() {
    if command -v sha256sum >/dev/null 2>&1; then
        sha256sum "$1" | awk '{ print $1 }'
    else
        shasum -a 256 "$1" | awk '{ print $1 }'
    fi
}

tmp="$out.part"
trap 'rm -f "$tmp"' EXIT
curl --fail --silent --show-error --location --retry 3 --output "$tmp" "$url"
got=$(sha256 "$tmp")
if [ "$got" != "$want" ]; then
    echo "error: SHA-256 mismatch for $url: expected $want, got $got" >&2
    exit 1
fi
mv "$tmp" "$out"
trap - EXIT
