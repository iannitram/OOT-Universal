# Patched native SteamOS build — 2026-12-03

## Source and scope

Selected base: ProjectReLink v0.7.9.2,
`16cba0845075868d211c63674156fa37401d852e`. Longshot remains a reference.
The unmodified native attempt failed after 2294.2 seconds. This successful
result uses the reviewed four-file [#150 / #151 patch](../../tools/probes/steamos/README.md),
SHA-256 `786095049d8edadee7a54108d58f7db7f254fb0600bf9700c0ee12a5d433f809`.
All 1,146 public tracked source files matched the pin plus the four reviewed
patched hashes, with no unexpected tracked-source changes. Do not report this
as an unmodified-pin success or a completed OOT Rust runtime.

## Tooling and commands

Physical build host: SteamOS 3.9.5 x86-64, ROG Flow Z13 GZ302EA.
Native SDK: user Freedesktop 26.08 plus LLVM22, Clang/LLD 22.1.8,
Python 3.14.9; Capstone 5.0.9, LZ4 4.4.5, NumPy 2.5.5 and Zstandard 0.25.0.
SDK libraries: SDL 2.32.74, libavcodec 62.28.103, libswscale 9.5.103,
libswresample 6.3.103 and libavutil 60.26.103.
The recorded SDK deployment is
`a1b744b072d9f55d061e35382547ae80dad8d92abecc1da7dc1818de2daabfd3`;
LLVM22 deployment is
`dce3c1958ec49f0c8b5934ed671e938e1992febb1738c6bb8ebb28770c71d70d`.
Pinned portable header versions and checksums are in the
[phase handoff on PR #147](https://github.com/iannitram/OOT-Universal/blob/phase/steamos-benchmark/docs/validation/phase-handoff-2026-12-02.md#native-selected-base-build).

Public checks passed on SteamOS with Clang 22.1.8, host Python 3.14.6 and
Ruff 0.17.5:

```sh
python3 -B tools/probes/steamos/apply_relink_portability_patch.py --source "$PUBLIC_DONOR"
tools/probes/steamos/run_relink_portability_probe.sh "$PUBLIC_DONOR"
ruff check tools/probes/steamos/*.py
bash -n tools/probes/steamos/run_relink_portability_probe.sh
git diff --cached --check
```

The fixture uses `-Wall -Wextra -Werror` with the documented
`-Wno-unused-function` exception for the pinned static stb implementation.
ShellCheck was unavailable. Fresh export patch application and corrupt-donor
rejection without input mutation passed. Luna fixed Sol's font placement,
unsafe apply flag and temp cleanup findings; final Sol re-review approved the
extended patch, including the two missing Win32 constants.

The native commands ran inside that isolated SDK from the private public-source
snapshot, using its venv Python with `-I -u`:

```sh
RX_VK_ONLY=1 RX_RELEASE=1 OOT_WORK="$PRIVATE_ROOT/work"   python -I -u nx2/build.py --standalone --jobs 2
python -I -u nx2/make_game.py --game "$OWNER_NUP"   --out "$PRIVATE_ROOT/install" --work "$PRIVATE_ROOT/work" --jobs 2
```

Both used `RX_CPM="$PRIVATE_ROOT/cpm"`, `RELINK_VERSION=v0.7.9.2`, a private
cache and `RELINK_KEEP_BUILD_FILES=1`. Full build unsets `RX_VK_ONLY`,
`RX_TARGET`, `RELINK_MINGW`, prebuilt renderer/sysroot/FFmpeg overrides, PGO
overrides and inherited OOT paths. Its child builder sets `RX_RELEASE=1`.
Flatpak arguments explicitly unshared network, disabled general host/home
filesystem access, and granted only the private build root plus the selected
NUP read-only for the full build. Each command had a 3,600-second bound and two
workers. Actual paths, game input bytes, generated code and raw logs stay local.

## Completed evidence

The first patched renderer attempt stopped after 125.0 seconds on two further
missing constants. After the reviewed extension, renderer-only compilation and
linkage passed in 6.6 seconds using retained objects. The full native build then
exited 0 after **2886.5 seconds**, processing all **653 units** with no compiler
errors reported. The source-build layout publishes directly in the install
root when the packaged launcher is absent:

| Artifact role | Metadata and linkage |
| --- | --- |
| `relink` | ELF64 little-endian x86-64 PIE, `ET_DYN`; executable permission present. |
| `relink_vk.so` | ELF64 little-endian x86-64 shared object, `ET_DYN`. |

Both installed files were byte-for-byte equal to their compiled outputs.
`readelf -h -d` succeeded. `ldd` resolved all dependencies in both the SDK and
SteamOS host environments. Independent Sol review verified host dependency
resolution, permissions, copy equality and patch identity, and approved the
compilation/linkage evidence after clarifying both artifact types as `ET_DYN`.
No game runtime was launched.

## Temporary-space cleanup

After verification, cleanup removed 25 inactive user-owned untracked Cargo
cache targets, ccache data, this task's generated work and verified downloads,
and three owned public-probe temporary directories. Ownership, tracked-file
and active-use guards protected source and active data. The measured main
cleanup increased free space by **10.8 GiB**; final free space was approximately
**104.7 GiB**. Post-cleanup host dependency resolution still passed.

Original owner input, source checkouts, installed native output, toolchain,
patch/provenance records and private raw logs remain local and intact.
Generated build scratch was deliberately reclaimed, so the next source rebuild
will be cold. Do not claim a preserved incremental object cache after cleanup.

## Gates still open

[#109](https://github.com/iannitram/OOT-Universal/issues/109) still requires
actual launch, approved scene/settings, matched captures and separate
30-minute soaks. Physical Scroll Lock input, Game Mode/controller acceptance,
complete asset/owner-copy acceptance and production first boot are unverified.
Spec approval remains open. Android loader parsing/rerun (#115), NativeActivity
execution (#72), app-local compilation and signing remain separate.
All automatic hosted checks are outside device acceptance; no Windows/macOS/iOS
jobs were manually started or retried. No game inputs or raw evidence entered
Git or CI.
