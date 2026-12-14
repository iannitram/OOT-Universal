#!/usr/bin/env bash
# Compiles and runs the synthetic Objective-C Metal compute and render probe on
# macOS, gracefully reporting `NO_METAL_DEVICE` when exit code `77` is returned.
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../../.." && pwd)"
source_file="${root}/tools/probes/metal/compute.m"
build_dir="$(mktemp -d)"
trap 'rm -rf "${build_dir}"' EXIT

# Compile the Metal compute/draw harness with Apple Clang and ARC enabled.
binary="${build_dir}/metal-compute-probe"
echo "Compiling authored Objective-C Metal compute and draw harness with Apple Clang"
clang -std=gnu11 -Wall -Wextra -Werror -fobjc-arc -framework Foundation -framework Metal \
  "${source_file}" -o "${binary}"

# Run the probe binary and treat exit code 77 (no Metal GPU device) as a notice on CI.
status=0
"${binary}" || status=$?

if [[ ${status} -eq 77 ]]; then
  echo "NO_METAL_DEVICE: native Metal compute and render were unavailable; the harness compiled and linked, but no dispatch or readback was run."
  if [[ -n "${GITHUB_STEP_SUMMARY:-}" ]]; then
    printf '%s\n' '## Metal compute and draw probe' '' 'NO_METAL_DEVICE (exit 77): native dispatch, render, and readback were not run.' >> "${GITHUB_STEP_SUMMARY}"
    echo "::notice::Metal device unavailable after native ARM64 compile and link"
    exit 0
  fi
fi

exit "${status}"
