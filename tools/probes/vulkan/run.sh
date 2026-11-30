#!/usr/bin/env bash
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../../.." && pwd)"
probe_dir="${root}/tools/probes/vulkan"
mode="${1:-}"
if [[ "$mode" != "" && "$mode" != "--hardware" ]]; then
  echo "usage: $0 [--hardware]" >&2
  exit 2
fi
build_dir="${RUNNER_TEMP:-${TMPDIR:-/tmp}}/oot-vulkan-probe"
build_dir="$(mktemp -d "${build_dir}.XXXXXX")"
trap 'rm -rf "${build_dir}"' EXIT

probe_args=()
if [[ "$mode" == "--hardware" ]]; then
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
if [[ "$mode" == "--hardware" ]]; then probe_args=(--hardware); fi

glslc --target-env=vulkan1.0 "${probe_dir}/compute.comp" -o "${build_dir}/compute.spv"
glslc --target-env=vulkan1.0 "${probe_dir}/triangle.vert" -o "${build_dir}/triangle.vert.spv"
glslc --target-env=vulkan1.0 "${probe_dir}/triangle.frag" -o "${build_dir}/triangle.frag.spv"
cc -std=c11 -O2 -Wall -Wextra -Werror \
  "${probe_dir}/probe.c" -lvulkan -o "${build_dir}/vulkan-compute-probe"
cc -std=c11 -O2 -Wall -Wextra -Werror \
  "${probe_dir}/draw_probe.c" -lvulkan -o "${build_dir}/vulkan-draw-probe"
"${build_dir}/vulkan-compute-probe" "${probe_args[@]}" "${build_dir}/compute.spv"
"${build_dir}/vulkan-draw-probe" "${probe_args[@]}" "${build_dir}/triangle.vert.spv" "${build_dir}/triangle.frag.spv"
