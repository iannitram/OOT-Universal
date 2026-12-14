#!/usr/bin/env bash
# Compiles Vulkan GLSL shaders and C compute/draw probes, runs them against
# either a hardware GPU (`--hardware`) or Lavapipe software ICD, and verifies
# that `--hardware` rejects Lavapipe when running in software mode.
set -euo pipefail

# Validate optional `--hardware` flag and prepare an isolated build directory.

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../../.." && pwd)"
probe_dir="${root}/tools/probes/vulkan"
mode="${1:-}"
if (( $# > 1 )) || [[ "$mode" != "" && "$mode" != "--hardware" ]]; then
  echo "usage: $0 [--hardware]" >&2
  exit 2
fi
build_dir="${RUNNER_TEMP:-${TMPDIR:-/tmp}}/oot-vulkan-probe"
build_dir="$(mktemp -d "${build_dir}.XXXXXX")"
trap 'rm -rf "${build_dir}"' EXIT

# Configure ICD selection: clear overrides in `--hardware` mode or pin Lavapipe ICD by default.
probe_args=()
if [[ "$mode" == "--hardware" ]]; then
  probe_args=(--hardware)
  unset VK_ICD_FILENAMES VK_DRIVER_FILES
else
  icd="/usr/share/vulkan/icd.d/lvp_icd.x86_64.json"
  if [[ ! -r "${icd}" ]]; then
    icd="/usr/share/vulkan/icd.d/lvp_icd.json"
  fi
  if [[ ! -r "${icd}" ]]; then
    echo "Lavapipe ICD manifest not found in /usr/share/vulkan/icd.d" >&2
    exit 1
  fi
  export VK_ICD_FILENAMES="${icd}"
  export VK_DRIVER_FILES="${icd}"
fi

# Compile GLSL shaders to SPIR-V, build both C probes, and execute compute + draw readback checks.
glslc --target-env=vulkan1.0 "${probe_dir}/compute.comp" -o "${build_dir}/compute.spv"
glslc --target-env=vulkan1.0 "${probe_dir}/triangle.vert" -o "${build_dir}/triangle.vert.spv"
glslc --target-env=vulkan1.0 "${probe_dir}/triangle.frag" -o "${build_dir}/triangle.frag.spv"
cc -std=c11 -O2 -Wall -Wextra -Werror \
  "${probe_dir}/probe.c" -lvulkan -o "${build_dir}/vulkan-compute-probe"
cc -std=c11 -O2 -Wall -Wextra -Werror \
  "${probe_dir}/draw_probe.c" -lvulkan -o "${build_dir}/vulkan-draw-probe"
"${build_dir}/vulkan-compute-probe" "${probe_args[@]}" "${build_dir}/compute.spv"
"${build_dir}/vulkan-draw-probe" "${probe_args[@]}" "${build_dir}/triangle.vert.spv" "${build_dir}/triangle.frag.spv"

# Verify a probe invocation fails with the expected hardware-GPU rejection message under Lavapipe.
expect_no_hardware() {
  local output
  if output="$("$@" 2>&1)"; then
    echo "Hardware mode unexpectedly succeeded with only the Lavapipe ICD" >&2
    return 1
  fi
  printf '%s\n' "$output"
  if [[ "$output" != *"no integrated/discrete GPU Vulkan device meets the required queue, format, and memory capabilities"* ]]; then
    echo "Hardware mode failed before rejecting the CPU device" >&2
    return 1
  fi
  printf 'Lavapipe rejected in hardware mode: %s\n' "${1##*/}"
}

# In default Lavapipe mode, confirm `--hardware` refuses to run on the CPU device.
if [[ "$mode" == "" ]]; then
  expect_no_hardware "${build_dir}/vulkan-compute-probe" --hardware "${build_dir}/compute.spv"
  expect_no_hardware "${build_dir}/vulkan-draw-probe" --hardware "${build_dir}/triangle.vert.spv" "${build_dir}/triangle.frag.spv"
fi
