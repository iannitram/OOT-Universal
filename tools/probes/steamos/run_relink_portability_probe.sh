#!/usr/bin/env bash
# Copies the five scoped ReLink files into a temporary workspace, applies the
# SteamOS portability patch, and compiles and runs the POSIX GDI clip test.
set -euo pipefail

# Validate CLI argument count and resolve source, probe, and scratch directories.

if [[ $# -ne 1 ]]; then
  echo "usage: $0 <pinned-public-relink-source-root>" >&2
  exit 2
fi
source_root=$(cd "$1" && pwd)
probe_dir=$(cd "$(dirname "$0")" && pwd)
work=$(mktemp -d "${TMPDIR:-/tmp}/oot-relink-gdi-probe.XXXXXX")
trap 'rm -rf "$work"' EXIT

# Stage the four donor-verified patch files plus third_party/stb/stb_truetype.h from the ReLink checkout and apply the patch.
for relative in gpu/vk/vk_draw.cpp gpu/vk/vk_main.cpp host/posix/windows.h host/posix/gdi_posix.c third_party/stb/stb_truetype.h; do
  mkdir -p "$work/source/$(dirname "$relative")"
  cp "$source_root/$relative" "$work/source/$relative"
done
python3 "$probe_dir/apply_relink_portability_patch.py" --source "$work/source" --apply
# Supply system DejaVu fonts expected by the GDI clip harness, then compile and execute `test_gdi_clip.c`.
mkdir -p "$work/source/fonts"
cp /usr/share/fonts/TTF/DejaVuSans.ttf "$work/source/fonts/regular.ttf"
cp /usr/share/fonts/TTF/DejaVuSans-Bold.ttf "$work/source/fonts/bold.ttf"

clang --version | head -n 1
clang -D_XOPEN_SOURCE=700 -std=c11 -Wall -Wextra -Werror -Wno-unused-function \
  -I"$work/source/host/posix" -I"$work/source/third_party/stb" \
  "$probe_dir/test_gdi_clip.c" "$work/source/host/posix/gdi_posix.c" \
  -lm -pthread -o "$work/source/gdi_clip_test"
"$work/source/gdi_clip_test"
