#!/usr/bin/env bash
# SPDX-License-Identifier: MIT
# From iannitram/ACNH-Universal tools/release_licences.sh at b7cc8f74405e, made game-neutral: the licence command and
# every copied file are arguments. Copy it to a port's tools/ (it reads the port root as this script's parent folder).
#
# The licence texts a release carries: the files the port names (its LICENSE and NOTICE, the texts of C code or fonts
# it bundles) and the licence texts of every Rust crate linked into it for the target. Run by the port's release
# workflow on each runner, after its cargo build.
#
# usage: tools/release_licences.sh <folder to write into> <rust target triple> <licence command> [<source>=<dest>]...
#   <licence command>  the port's own subcommand that calls universal_core::licences::collect (feature "release"),
#                      as one string split on spaces, for example
#                      "cargo run -q --release --locked -p myport-cli -- dev rust-licenses --package myport-app".
#                      It is run from the port root with two more arguments: "<folder>/licences --target <triple>".
#   <source>=<dest>    a file to copy: <source> relative to the port root, <dest> relative to <folder>, for example
#                      LICENSE=LICENSE.txt NOTICE=NOTICE.txt third_party/foo/COPYING=licences/foo/LICENSE-foo.txt
# Writes the copied files and <folder>/licences/ (rust-crates.txt, rust/).
set -euo pipefail
root=$(cd "$(dirname "$0")/.." && pwd -P)
usage() {
  echo "usage: tools/release_licences.sh <folder to write into> <rust target triple> <licence command> [<source>=<dest>]..." >&2
  exit 2
}
[ "$#" -ge 3 ] || usage
out=$1
target=$2
read -r -a command <<< "$3"
shift 3
case "$target" in ''|*[!a-zA-Z0-9._-]*) usage ;; esac
[ "${#command[@]}" -gt 0 ] || usage
[ -d "$out" ] || { echo "error: the folder to write into does not exist: $out" >&2; exit 1; }
out=$(cd "$out" && pwd -P)

for pair in "$@"; do
  case "$pair" in *=*) ;; *) echo "error: not <source>=<dest>: $pair" >&2; exit 2 ;; esac
  src=${pair%%=*}
  dest=${pair#*=}
  case "$dest" in ''|/*|..|../*|*/..|*/../*) echo "error: <dest> must stay inside the folder: $dest" >&2; exit 2 ;; esac
  [ -f "$root/$src" ] || { echo "error: no such file to copy: $src" >&2; exit 1; }
  mkdir -p "$(dirname "$out/$dest")"
  cp "$root/$src" "$out/$dest"
done

# Every crate of the lock must be downloaded before the offline licence listing (cargo fetch covers all targets).
(cd "$root" && cargo fetch --locked >/dev/null)
mkdir -p "$out/licences"
(cd "$root" && "${command[@]}" "$out/licences" --target "$target")
echo "ok: licence texts for $target in $out"
