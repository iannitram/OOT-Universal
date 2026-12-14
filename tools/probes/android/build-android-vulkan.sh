#!/usr/bin/env bash
set -euo pipefail

# Cross-link the authored synthetic Vulkan probes for Android ARM64. This
# verifies NDK linkage only; executing Vulkan requires an Android device.
repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../../.." && pwd)"
api_level="${ANDROID_API_LEVEL:-24}"
target="aarch64-linux-android"
ndk_root="${ANDROID_NDK_HOME:-${ANDROID_NDK_LATEST_HOME:-}}"

# Validate Android NDK toolchain, Linux x86_64 host, and `glslc` shader compiler.
if [[ -z "$ndk_root" || ! -d "$ndk_root/toolchains/llvm/prebuilt" ]]; then
  echo "Set ANDROID_NDK_HOME to an installed Android NDK." >&2
  exit 2
fi
if [[ ! "$api_level" =~ ^[0-9]+$ ]]; then
  echo "ANDROID_API_LEVEL must be an integer (got '$api_level')." >&2
  exit 2
fi
if [[ "$(uname -s)-$(uname -m)" != "Linux-x86_64" ]]; then
  echo "This script currently supports the Linux x86_64 NDK host only." >&2
  exit 2
fi

toolchain="$ndk_root/toolchains/llvm/prebuilt/linux-x86_64/bin"
clang="$toolchain/${target}${api_level}-clang"
readelf="$toolchain/llvm-readelf"
if [[ ! -x "$clang" || ! -x "$readelf" ]]; then
  echo "NDK is missing the Android ARM64 API $api_level compiler or llvm-readelf." >&2
  exit 2
fi
if ! command -v glslc >/dev/null 2>&1; then
  echo "glslc is required to compile the authored Vulkan shader fixtures." >&2
  exit 2
fi

# Compile compute and graphics GLSL fixtures to Vulkan 1.0 SPIR-V binaries.
probe_dir="$repo_root/tools/probes/vulkan"
output_dir="$repo_root/target/android-arm64-vulkan"
mkdir -p "$output_dir"
glslc --target-env=vulkan1.0 "$probe_dir/compute.comp" -o "$output_dir/compute.spv"
glslc --target-env=vulkan1.0 "$probe_dir/triangle.vert" -o "$output_dir/triangle.vert.spv"
glslc --target-env=vulkan1.0 "$probe_dir/triangle.frag" -o "$output_dir/triangle.frag.spv"

# Cross-link compute and draw probes against `libvulkan` and verify ELF64 AArch64 headers + DT_NEEDED.
for probe in compute draw; do
  if [[ "$probe" == compute ]]; then
    source="$probe_dir/probe.c"
  else
    source="$probe_dir/draw_probe.c"
  fi
  output="$output_dir/vulkan-${probe}-probe"
  "$clang" -std=c11 -O2 -Wall -Wextra -Werror -Wl,--no-undefined -Wl,-z,relro,-z,now -pie \
    "$source" -lvulkan -o "$output"

  header="$("$readelf" -h "$output")"
  printf '%s\n' "$header"
  grep -Eq 'Class:[[:space:]]+ELF64' <<<"$header"
  grep -Eq 'Machine:[[:space:]]+AArch64' <<<"$header"
  program_headers="$("$readelf" --program-headers "$output")"
  grep -F '[Requesting program interpreter: /system/bin/linker64]' <<<"$program_headers"
  dynamic="$("$readelf" --dynamic "$output")"
  grep -F 'Shared library: [libvulkan.so]' <<<"$dynamic"
  echo "Android ARM64 API $api_level Vulkan $probe link verified: $output"
done
