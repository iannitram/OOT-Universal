#!/usr/bin/env bash
# Lay out the three header-only dependencies the pinned ProjectReLink renderer build reads
# from RX_CPM, each fetched by commit SHA and checked against that SHA.
#
#   prepare_cpm.sh <dest> [--base <url-or-dir>] [--pins <file>]
#
# <dest> must not exist. It is created only when all three packages verified, so a failed run
# leaves nothing behind. The layout is the CPM cache layout nx2/build.py reads:
#   <dest>/vulkanheaders/v1.4.345
#   <dest>/spirv-headers/vulkan-sdk-1.4.341.0
#   <dest>/vulkanmemoryallocator/v3.3.0
# The SHAs are the ones the pinned base's windows.yml checks out (lines 167-186).
#
# Needs network access (or --base pointing at local clones), so it runs on the host before the
# sandboxed build, never inside it. Trees are exported without .git. Licences: Vulkan-Headers
# Apache-2.0, SPIRV-Headers MIT-style, VulkanMemoryAllocator MIT; each tree keeps its own
# licence files.
#
# --pins <file> replaces the table below, one "<relative path> <owner/repo> <sha>" per line;
# it exists so tests can use authored repositories.
set -euo pipefail

DEFAULT_PINS='vulkanheaders/v1.4.345 KhronosGroup/Vulkan-Headers 74d8a6cb930c68ef617b202c3ff3c59d919e086b
spirv-headers/vulkan-sdk-1.4.341.0 KhronosGroup/SPIRV-Headers 04f10f650d514df88b76d25e83db360142c7b174
vulkanmemoryallocator/v3.3.0 GPUOpen-LibrariesAndSDKs/VulkanMemoryAllocator 1d8f600fd424278486eade7ed3e877c99f0846b1'

# Print usage and exit with status 2.
usage() {
    echo "usage: prepare_cpm.sh <dest> [--base <url-or-dir>] [--pins <file>]" >&2
    exit 2
}

# Parse positional `<dest>` and optional `--base` / `--pins` flags.
[ $# -ge 1 ] || usage
dest=$1
shift
base='https://github.com'
pins=$DEFAULT_PINS
while [ $# -gt 0 ]; do
    case $1 in
    --base) [ $# -ge 2 ] || usage; base=$2; shift 2 ;;
    --pins) [ $# -ge 2 ] || usage; pins=$(cat -- "$2"); shift 2 ;;
    *) usage ;;
    esac
done

# Validate `<dest>` is an absolute, non-root, non-existent path (never clobbering symlinks).
dest=${dest%/}
if [ -z "$dest" ]; then
    echo "prepare_cpm: dest must not be /" >&2
    exit 2
fi
case $dest in
/*) ;;
*) echo "prepare_cpm: dest must be an absolute path" >&2; exit 2 ;;
esac
if [ -e "$dest" ] || [ -L "$dest" ]; then
    echo "prepare_cpm: dest already exists" >&2
    exit 1
fi

# Create a temporary staging dir alongside `<dest>` and clean it up on failure.
parent=$(dirname -- "$dest")
mkdir -p -- "$parent"
partial=$(mktemp -d "${dest}.partial.XXXXXX")
cleanup() { rm -rf -- "$partial"; }
trap cleanup EXIT

# Fetch each pinned SHA by shallow clone, verify FETCH_HEAD, export via `git archive`, and reject symlinks.
while read -r rel repo sha extra; do
    [ -n "${rel:-}" ] || continue
    if [ -z "${repo:-}" ] || [ -z "${sha:-}" ] || [ -n "${extra:-}" ]; then
        echo "prepare_cpm: pin line must have exactly 3 fields" >&2
        exit 2
    fi
    case $rel in
    /* | */ | . | *..* | *[!A-Za-z0-9._/-]*)
        echo "prepare_cpm: bad relative path" >&2
        exit 2
        ;;
    esac
    if [[ ! "$repo" =~ ^[A-Za-z0-9._-]+/[A-Za-z0-9._-]+$ ]] || [[ "$repo" == *..* ]] || [[ "$repo" == -* ]]; then
        echo "prepare_cpm: bad repository slug" >&2
        exit 2
    fi
    case $sha in
    *[!0-9a-f]* | '') echo "prepare_cpm: pin is not lowercase hex" >&2; exit 2 ;;
    esac
    [ "${#sha}" -eq 40 ] || { echo "prepare_cpm: pin is not 40 hex digits" >&2; exit 2; }
    work="$partial/.fetch"
    rm -rf -- "$work"
    git init --quiet -- "$work"
    git -C "$work" fetch --quiet --depth 1 -- "$base/$repo" "$sha"
    got=$(git -C "$work" rev-parse FETCH_HEAD)
    if [ "$got" != "$sha" ]; then
        echo "prepare_cpm: fetched commit does not match the pin for $rel" >&2
        exit 1
    fi
    mkdir -p -- "$partial/$rel"
    git -C "$work" archive "$sha" | tar -x -C "$partial/$rel"
    if [ -n "$(find "$partial/$rel" -type l -print)" ]; then
        echo "prepare_cpm: extracted archive contains a symlink for $rel" >&2
        exit 1
    fi
    rm -rf -- "$work"
    echo "prepared $rel at $sha"
done <<EOF
$pins
EOF

# Atomically publish the verified CPM directory and disarm the cleanup trap.
mv -- "$partial" "$dest"
trap - EXIT
echo "RX_CPM ready"
