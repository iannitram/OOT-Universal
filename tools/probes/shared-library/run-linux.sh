#!/usr/bin/env bash
# Builds and runs the Linux `dlopen` shared-library and runtime-bridge ABI probes,
# optionally embedding generated G2 emitter callbacks or running in isolated `--worker` mode.
set -euo pipefail

# Parse CLI flags (`--emitter` or isolated `--worker <clang> <repo> <stage>`).

emitter=""
worker_compiler=""
worker_repository=""
worker_stage=""
while [[ $# -gt 0 ]]; do
  case "$1" in
    --worker)
      if [[ $# -ne 4 ]]; then echo "usage: $0 --worker <absolute-clang> <absolute-repository> <absolute-stage>" >&2; exit 2; fi
      worker_compiler="$2"; worker_repository="$3"; worker_stage="$4"
      shift 4
      ;;
    --emitter)
      if [[ $# -lt 2 || -z "$2" ]]; then
        echo "missing value for --emitter (expected: relink or longshot)" >&2
        exit 1
      fi
      emitter="$2"
      shift 2
      ;;
    --emitter=*)
      emitter="${1#--emitter=}"
      shift
      ;;
    -h|--help)
      echo "usage: $0 [--emitter relink|longshot] | --worker <absolute-clang> <absolute-repository> <absolute-stage>"
      exit 0
      ;;
    *)
      echo "unknown argument: $1" >&2
      exit 1
      ;;
  esac
done

# Validate worker paths/compiler/scratch invariants when invoked by the build worker.
worker_mode=0
if [[ -n "$worker_compiler" ]]; then
  worker_mode=1
  [[ "$worker_compiler" = /* && "$worker_repository" = /* && "$worker_stage" = /* ]] || { echo "worker paths must be absolute" >&2; exit 2; }
  [[ -f "$worker_compiler" && ! -L "$worker_compiler" && -x "$worker_compiler" ]] || { echo "compiler must be an executable regular file" >&2; exit 2; }
  [[ -d "$worker_repository" && -d "$worker_stage" ]] || { echo "repository and stage must be existing directories" >&2; exit 2; }
  worker_tmp="$worker_stage/worker-tmp"
  [[ "${TMPDIR:-}" == "$worker_tmp" && -d "$worker_tmp" && ! -L "$worker_tmp" ]] || { echo "worker scratch must stay inside its owned stage" >&2; exit 2; }
  export CARGO_HOME="$worker_tmp/cargo-home"
  mkdir -m 700 "$CARGO_HOME"
  emitter="relink"
  export CC="$worker_compiler"
  export CLANG="$worker_compiler"
  clangxx="$(dirname "$worker_compiler")/clang++"
  [[ -x "$clangxx" && ! -L "$clangxx" ]] || { echo "matching clang++ is required beside the explicit clang compiler" >&2; exit 2; }
  export CLANGXX="$clangxx"
  cd "$worker_repository"
  repo_root="$worker_repository"
fi

if [[ -n "$emitter" && "$emitter" != "relink" && "$emitter" != "longshot" ]]; then
  echo "unsupported emitter '${emitter}' (expected: relink or longshot)" >&2
  exit 1
fi

if [[ "$worker_mode" -eq 0 ]]; then
  repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../../.." && pwd)"
  cd "$repo_root"
fi
probe_dir="$repo_root/tools/probes/shared-library"
work_dir="$(mktemp -d "${TMPDIR:-/tmp}/oot-shared-library.XXXXXX")"
trap 'rm -rf "$work_dir"' EXIT

# Verify pinned Rust toolchain and build the Rust ABI staticlib into scratch space.
rustc_version="$(rustc --version | awk '{print $2}')"
if [[ "$rustc_version" != "1.100.0" ]]; then
  echo "expected Rust 1.100.0, found ${rustc_version}" >&2
  exit 1
fi

cargo build --locked --manifest-path tools/probes/abi/Cargo.toml \
  --release --target-dir "$work_dir/target"

# Optionally generate G2 recompiler callback headers for the selected emitter.
callback_flags=()
if [[ -n "$emitter" ]]; then
  generated_dir="$work_dir/g2"
  mkdir -p "$generated_dir"
  python3 -B tools/probes/g2/probe.py \
    --candidate "$emitter" \
    --clang "${CLANG:-clang}" \
    --clangxx "${CLANGXX:-clang++}" \
    --emit-dir "$generated_dir" \
    --temp-root "$generated_dir"
  callback_flags=(-DOOT_RECOMPILED_CALLBACK -I "$generated_dir/$emitter")
  echo "Using the pinned ${emitter} recompiler for the shared library callback"
fi

# Compile `liboot_probe.so`, confirm no direct Rust ABI symbols leak, and build both loaders.
"${CC:-cc}" -std=c11 -fPIC -Wall -Wextra -Werror \
  -Itools/probes/abi ${callback_flags[@]+"${callback_flags[@]}"} \
  -Wl,--no-undefined -shared "$probe_dir/library.c" "$probe_dir/bridge_library.c" \
  -o "$work_dir/liboot_probe.so"
nm -D --undefined-only "$work_dir/liboot_probe.so" > "$work_dir/shared-undefined-symbols.txt"
if grep -q 'oot_abi_probe_' "$work_dir/shared-undefined-symbols.txt"; then
  echo "shared library must call the host runtime table instead of linking Rust ABI symbols" >&2
  exit 1
fi
"${CC:-cc}" -std=c11 -Wall -Wextra -Werror \
  "$probe_dir/loader.c" -ldl -o "$work_dir/oot-shared-loader"
"${CC:-cc}" -std=c11 -Wall -Wextra -Werror -Itools/probes/abi \
  "$probe_dir/bridge_loader.c" "$probe_dir/runtime_bridge.c" \
  "$work_dir/target/release/liboot_abi_probe.a" -ldl -lpthread -lm \
  -o "$work_dir/oot-shared-bridge-loader"
# Run positive, missing-library negative, and runtime-bridge-table execution checks.
"$work_dir/oot-shared-loader" "$work_dir/liboot_probe.so"
if "$work_dir/oot-shared-loader" "$work_dir/missing.so"; then
  echo "loader unexpectedly accepted a missing library" >&2
  exit 1
fi
"$work_dir/oot-shared-bridge-loader" "$work_dir/liboot_probe.so"
if [[ -n "$emitter" ]]; then
  echo "PASS: emitted ADD, STR, and LDR exercised the Rust ABI"
fi
# In `--worker` mode, verify clean stage ownership and write `oot-bridge.so` + `artifact.manifest`.
if [[ "$worker_mode" -eq 1 ]]; then
  for entry in "$worker_stage"/*; do
    [[ -e "$entry" ]] || continue
    name="$(basename "$entry")"
    [[ "$name" == "worker-tmp" ]] || { echo "worker stage contains unexpected input" >&2; exit 1; }
  done
  size="$(stat -c '%s' "$work_dir/liboot_probe.so")"
  [[ "$size" -gt 0 && "$size" -le 67108864 ]] || { echo "shared library size is out of bounds" >&2; exit 1; }
  digest="$(sha256sum "$work_dir/liboot_probe.so" | cut -d ' ' -f1)"
  install -m 0644 "$work_dir/liboot_probe.so" "$worker_stage/oot-bridge.so"
  printf 'format_version=1\nartifact_id=oot-build-probe.relink-so.v1\nlibrary_size=%s\nsha256=%s\n' "$size" "$digest" > "$worker_stage/artifact.manifest"
fi
