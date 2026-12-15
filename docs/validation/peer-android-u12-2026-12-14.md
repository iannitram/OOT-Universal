# Android U12 peer policy adaptations (SAF copy, gamepad priority/presets, thread names) — December 14, 2026

This increment adds three standalone, allocation-bounded, `unsafe`-free Android
platform helpers in `crates/platform-support`, adapted from MIT-licensed
[`Wick3dPhant0m/BananaNative`](https://git.eden-emu.dev/Wick3dPhant0m/BananaNative)
at commit `bf88eb129dc87d83700d59c93a8dd2c598ce8b91` (and introducing donor
commits `9362bc00a47e` and `05475a52e333`). None of these modules links Android
JNI/NDK framework bindings, executes on a connected device, or imports any
GPL-3.0 third-party component.

## Donor provenance and license boundary

All three adaptations derive solely from BananaNative's own MIT-licensed Android
Java and platform-header policy logic. The retained MIT notice in
[`crates/platform-support/licenses/banananative-MIT.txt`](../../crates/platform-support/licenses/banananative-MIT.txt)
(SHA-256 `60bd43a36da5c41a946db7091deb10c4cb405a4955169ec1bf89008f0c436f2a`)
already covers this donor lineage; each adapted Rust file carries
`SPDX-License-Identifier: MIT`, the donor file and commit attribution, and a
pointer to `licenses/banananative-MIT.txt`. No new Cargo dependencies were
added.

All GPL-3.0 or third-party components referenced by BananaNative's
`android/NOTICE.md` (including Lossless Scaling / Eden LSFG frame-generation
code, external GPU driver packages, and file-backed runtime pool code) are
excluded. No game data, title IDs, keys, firmware, or runtime/renderer code is
imported.

During host verification from this hosted Linux environment, direct HTTPS
fetches to `git.eden-emu.dev` returned Cloudflare's interactive bot-challenge
response (`HTTP 403`, `cf-mitigated: challenge`). Unmodified upstream copies of
the four Java donor files were cross-checked against the verbatim upstream
snapshot archived in `pavelgajdo/Hokkaido` (`src/android/banana/UPSTREAM.txt`
pinning `Wick3dPhant0m/BananaNative` `v0.3.55-preview` at
`98a9d0b419b640292b6bf050d9ee3538c33f3b35`), while `plat_thread_name.h`
(`05475a52e333` / `bf88eb129dc87d83700d59c93a8dd2c598ce8b91`) was implemented
directly against Linux/Bionic `TASK_COMM_LEN` (`16` bytes) and MediaTek
`boostfwk` / `libged` printable-ASCII `/proc/self/task/<tid>/comm` requirements:

| Verified upstream file | Reference snapshot | SHA-256 |
| --- | --- | --- |
| `CopyPlan.java` | `98a9d0b419b640292b6bf050d9ee3538c33f3b35` | `5ee74aec715e37e6deb3439ef6b27479c5c3eae09890df464000c8109c54e51c` |
| `PickedPath.java` | `98a9d0b419b640292b6bf050d9ee3538c33f3b35` | `5a291b5884bf90980362350edb013cbf9034b040083ffdbff072fc5ee3f2c445` |
| `PadOrder.java` | `98a9d0b419b640292b6bf050d9ee3538c33f3b35` | `a45e2f2f410134d7e6833732ac514d0678a93261d316166919c24c98d87c9781` |
| `PadMap.java` | `98a9d0b419b640292b6bf050d9ee3538c33f3b35` | `b389c1f725f3990e7aa05e104405e0d743b15f702f616e1d1f856679c88de054` |
| Retained `banananative-MIT.txt` | `crates/platform-support/licenses/` | `60bd43a36da5c41a946db7091deb10c4cb405a4955169ec1bf89008f0c436f2a` |

## Adapted modules

1. **[`android_saf_copy`](../../crates/platform-support/src/android_saf_copy.rs)**
   (adapted from `CopyPlan.java` and `PickedPath.java` at
   `bf88eb129dc87d83700d59c93a8dd2c598ce8b91`):
   - Enforces the donor's 2 GiB free-space reserve
     (`SAF_FREE_SPACE_RESERVE_BYTES = 2 * 1024 * 1024 * 1024`) over
     `expected_bytes` using checked `u64` addition so extreme sizes return
     `SafCopyError::SizeOverflow` instead of wrapping.
   - Rejects NUL bytes and ASCII control characters before trimming outer ASCII
     spaces, then refuses empty names, `"."`, `".."`, path separators (`'/'` and
     `'\\'`), and names exceeding `MAX_SAF_DISPLAY_NAME_BYTES` (`200` bytes).
   - Formats 16-character lowercase hex URI folder keys (`SafUriKey`) on the
     stack from caller-supplied `[u8; 32]` SHA-256 digests, `[u8; 8]` prefixes,
     `u64`, or validated 16-char lowercase hex strings, deriving sibling
     `picked/<16-hex>/<sanitized_name>.part` staging and
     `picked/<16-hex>/<sanitized_name>` final relative paths.
   - Verifies completed `.part` byte counts against expected provider sizes,
     reporting `ShortCopy { short_by, .. }` on silent `DocumentsProvider` stream
     truncation and `OversizeCopy { extra_bytes, .. }` on over-writes.
2. **[`android_pad`](../../crates/platform-support/src/android_pad.rs)**
   (adapted from `PadOrder.java` and `PadMap.java` at `9362bc00a47e` and
   `bf88eb129dc87d83700d59c93a8dd2c598ce8b91`):
   - Implements the 5-tier Player-1 priority hierarchy (`Chosen`,
     `ExternalController`, `ExternalGamepad`, `BuiltInController`,
     `FallbackOther`) across up to `MAX_PAD_CANDIDATES` (`64`) devices without
     heap allocation, demoting `is_virtual` devices to `FallbackOther` and
     requiring real button or `> 0.5` axis deflection (`axis_wakes_pad`) before
     built-in or fallback devices claim a player slot.
   - Classifies `(vendor_id, product_id)` (`u16`, `u16`) pairs into
     `FaceButtonPreset::Nintendo` (`B/A/Y/X`), `XboxStandard` (`A/B/X/Y`), or
     `PlayStation` (`Cross/Circle/Square/Triangle`) with `PadLayoutOverride`
     (`Auto`, `Preset`, `SwapSouthEast`, `Custom`).
3. **[`android_thread_name`](../../crates/platform-support/src/android_thread_name.rs)**
   (adapted from `plat_thread_name.h` at `05475a52e333` and
   `bf88eb129dc87d83700d59c93a8dd2c598ce8b91`):
   - Provides `const`-capable, stack-only `[u8; 16]` (`TASK_COMM_LEN`)
     sanitization (`sanitize_thread_name`, `sanitize_thread_name_bytes`) that
     rejects empty inputs, truncates to `15` bytes plus trailing NUL, and
     replaces control bytes (`0x00..=0x1F`, `0x7F`, including interior NULs) and
     non-ASCII bytes (`0x80..=0xFF`) with `'_'` so `pthread_setname_np` never
     fails with `ERANGE` and MediaTek `boostfwk` / `libged` `/proc` readers
     never encounter malformed `comm` entries.

## Linux host validation

Host: Linux x86-64, `rustc 1.100.0 (0ef1bc386 2026-11-09)`,
`cargo 1.100.0 (3acc79c0c 2026-11-05)`, `Python 3.11.2`, `ruff 0.17.7`. No
Android device was connected or mutated.

| Command | Result |
| --- | --- |
| `cargo fmt --all -- --check` | Passed (exit 0). |
| `cargo clippy --workspace --all-targets --all-features --locked -- -D warnings` | Passed (exit 0, 0 warnings). |
| `cargo test -p oot-platform-support --locked` | Passed (exit 0): 93 unit tests + 6 `android_cpu` + 6 `android_pad` + 5 `android_saf_copy` + 3 `android_thread_name` = 113 tests passed. |
| `python3 -B -m unittest discover -s tools/probes/android -p 'test_*.py'` | Passed (exit 0): 58 Android probe runner unit tests passed (including 11 compiler-probe tests). |
| `ruff check --isolated tools/probes/android/run_android_compiler.py tools/probes/android/test_run_android_compiler.py` | Passed (exit 0). |
| `bash -n tools/probes/android-compiler/package_android_compiler.sh` | Passed (exit 0). |
| `git diff --check` | Passed (exit 0). |

## Still owed

- Wiring `android_saf_copy`, `android_pad`, and `android_thread_name` into the
  live Android application shell, JNI/NDK thread creation hooks, and SAF
  `ContentResolver` stream copier.
- Physical SM-X840 rerun of the post-review `OotCompilerProbe.apk` (`Refs #198`),
  selected-base C runtime closure, Adreno/Mali presentation checks, and full
  Android U12 acceptance.
