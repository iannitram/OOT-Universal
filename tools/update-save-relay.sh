#!/usr/bin/env bash
# Bumps the pinned `iannitram/save-relay` git revision in `crates/saves/Cargo.toml`
# and refreshes `Cargo.lock`. Usage:
#   tools/update-save-relay.sh [<commit-sha>]
# When `<commit-sha>` is omitted, resolves the latest commit on `origin/main` via `git ls-remote`.
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "$0")/.." && pwd)"
TOML="$REPO_ROOT/crates/saves/Cargo.toml"
UPSTREAM_URL="https://github.com/iannitram/save-relay.git"

if [ "${1:-}" != "" ]; then
    NEW_REV="$1"
else
    NEW_REV="$(git ls-remote "$UPSTREAM_URL" refs/heads/main | awk '{print $1}')"
fi

if ! [[ "$NEW_REV" =~ ^[0-9a-f]{40}$ ]]; then
    echo "error: expected 40-char lowercase hex commit SHA, got '$NEW_REV'" >&2
    exit 1
fi

sed -i -E "s|(save-relay = \{ git = \"https://github\.com/iannitram/save-relay\", rev = \")[0-9a-f]{40}(\".*)|\1${NEW_REV}\2|" "$TOML"
cargo update -p save-relay --manifest-path "$REPO_ROOT/Cargo.toml"
echo "Updated save-relay pin to $NEW_REV"
