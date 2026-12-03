# SteamOS and Android phase handoff — refreshed 2026-12-03

## State at handoff

The owner paused device/build work. The subsequent request was to let any
already-running work finish and update the records; no task build or subagent
was still running. No build, device run or fix was restarted during the pause.
The owner subsequently explicitly resumed native compilation and requested
temporary-space cleanup after it finishes. Attempt 3 finished after 2294.2
seconds with native renderer compile errors. The new reviewed patched full
build is running; check the private status record before starting another.
The public renderer needs explicit math declarations and missing POSIX GDI
region/color interfaces. [#151](https://github.com/iannitram/OOT-Universal/pull/151)
carries #150's narrow credited patch and authored clipping checks, approved
after independent Sol review and final re-review.
The donor discarded failed-build object caches, so no prior incremental
object cache remains. Future development attempts retain build files until
completion and cleanup. Android parser/device work has not resumed.

Main remains `066a98bcbd04c0b1ec356f9c8ad8900c92de4404`. The selected base is
ProjectReLink v0.7.9.2 at `16cba0845075868d211c63674156fa37401d852e`, also
verified against the live upstream tag. Longshot remains a reference.
Spec approval is still open. No PR was merged during this phase.

| Work | Published checkpoint before this documentation update | State |
| --- | --- | --- |
| #109 / #147 | `phase/steamos-benchmark`, `1bdc174e35a706764d3c54bcbd75da86e4e5a5cc` | SteamOS synthetic evidence passed; unmodified native attempt 3 failed. #150 tracks reviewed portability repairs; no launch/FPS/soak. This PR carries the refreshed roadmap and handoff. |
| #115 / #118 | `iannitram/u12-loader-runner`, `49953452d363aea7f43b3f2016147fcf3388bfc8` | Reconciled runner and 28 mocked tests passed; actual tablet diagnostic exposed an unimplemented parser fix. #115 remains open, in-progress, size:hard. |
| #148 / #149 | `phase/nup-patch-title`, `b4ea48574846a56e67854e1c23fcf78b5239b50e` | Exact application/patch selector fix complete for its issue scope; 36 focused tests and final Sol re-review passed. Full copy acceptance remains open. |
| #150 / #151 | `phase/steamos-native-portability`, `54d5db44` | Four-file patch, synthetic probe and final Sol review passed. Patched renderer-only compile/link passed; full native build is running. |
| #72 | No new claim or implementation | NativeActivity APK execution remains unrun. |

## SteamOS workspace and input checks

SteamOS 3.9.5 x86-64, Rust/Cargo 1.100.0. Locked workspace all-target build,
workspace tests, formatting and strict all-target/all-feature Clippy passed.
All nine compiler-dependent native build checks passed when explicitly enabled
with Clang 22.1.8. The standalone ABI and Linux shared-library probes passed
with GCC 16.1.1. Six benchmark summarizer tests and configured Ruff 0.17.5 passed.
The exact commands and independent Sol review are in the
[phase record](steamos-android-phase.md).

On the #149 branch, the lead ran the existing read-only examples with the
owner-selected local NUP: `inspect_nup`, `inspect_nup_identity`,
`inspect_nup_identity --verify-main` and
`inspect_nup_resource_table --verify-table`. All passed. This records only
check names and pass/fail, not private paths, bytes, asset names or raw output.
Non-main module bodies, resource-table contents and the remaining required
asset set are not fully accepted. No keys were read.

## Native selected-base build

Host model: ROG Flow Z13 GZ302EA; GPU: Radeon 8060S, RADV STRIX_HALO,
Vulkan 1.4.350, Mesa 26.2.0-devel (`5c65d4fc31`). Display, power and matched
benchmark conditions have not been established for a measured run.

The public pinned source was freshly materialized outside Git. Native build
selection uses the Linux host with `RX_TARGET` and `RELINK_MINGW` unset.
The installed user Freedesktop SDK 26.08 plus LLVM22 extension supplies
Clang/LLD 22.1.8 and Python 3.14.9. The isolated venv has Capstone 5.0.9,
LZ4 4.4.5, NumPy 2.5.5 and Zstandard 0.25.0. SDK development libraries are
SDL 2.32.74, libavcodec 62.28.103, libswscale 9.5.103,
libswresample 6.3.103 and libavutil 60.26.103.

The v0.7.9.2 setup manifest was verified at SHA-256
`55253af1cdfb845faa2ece4a4b73a012001be1951b486a6b722c0821242e76e0`.
Its 16,980,093-byte CPM part was verified at SHA-256
`9465e0b00eb8874acb4003aeefc377dd5e60f53ce7ad0b73d7bc7e7987d8b199`.
Only portable Vulkan-Headers v1.4.345, SPIR-V-Headers vulkan-sdk-1.4.341.0
and VMA v3.3.0 were extracted. No Windows executable, Windows renderer,
Windows FFmpeg or game-derived profile was selected. The pin publishes no
Linux release asset; this is a native source-build attempt.

The existing `make_game.check_linux_compiler()` probe passed. The full command
inside the SDK was the pinned `nx2/make_game.py --game "$OWNER_NUP"`
`--out "$PRIVATE_ROOT/install" --work "$PRIVATE_ROOT/work" --jobs 2`,
with `RX_CPM="$PRIVATE_ROOT/cpm"`, `RELINK_VERSION=v0.7.9.2`, a private cache
and a 3,600-second bound. `PRIVATE_ROOT` and `OWNER_NUP` stand for local paths
that must not be published. Filesystem grants covered the private build root
and the single selected NUP read-only; general host/home access was disabled.

Attempt 1 stopped after 8.2 seconds for missing Capstone. After the public
Python dependencies were installed, attempt 2 reached read, lift and compile.
The owner pause terminated it after 292.7 seconds (exit -15). This is an
interruption, not a successful build or a demonstrated source failure.
The private work/install directories, raw logs and local pause handoff remain
available. The owner then explicitly resumed compilation as attempt 3, with network
explicitly unshared. It finished after 2294.2 seconds with missing C++ math and
POSIX GDI region/color declarations in public renderer source. The failed-build
handler discarded its objects by policy; subsequent attempts must set
`RELINK_KEEP_BUILD_FILES=1` until verification and final cleanup. #150 tracks
a reviewed four-file source patch in PR #151. Its first renderer-only build
failed after 125.0 seconds on two further missing constants. After the reviewed
extension, renderer-only compilation/linkage passed in 6.6 seconds using
retained objects. The public patch SHA-256 is
`786095049d8edadee7a54108d58f7db7f254fb0600bf9700c0ee12a5d433f809`.
The full patched native build is running with two workers, a 3,600-second bound,
network unshared and `RELINK_KEEP_BUILD_FILES=1`. Patched-source evidence remains
separate from the unmodified-pin failure. No completed full ELF/linkage audit,
launch, frame sample or soak exists at this checkpoint.
The source `--check --nup` extracts ExeFS and is not a read-only preflight.

Luna completed the source/dependency audit. Sol's initial scope review confirmed
the native route and acceptance limits; final native-build evidence review was
interrupted by the pause. Do not call the native build finally reviewed.
Longshot's Linux reference binary checksum could not be verified because its
asset CDN returned 404; no latest binary was substituted.

## Actual Android loader execution

The owner-confirmed target was rechecked as one physical Samsung SM-X840 tablet,
`arm64-v8a`, API 37. No serial or private identifier is recorded. Authored API 24
loader/library linkage passed with NDK 30.0.16248370 and Clang 21.0.0.

The lead used ADB 1.0.41 / platform-tools 37.0.3-16887417 with #118's
documented explicit-target runner, a 90-second overall bound and 15-second per-command bounds. Only authored synthetic fixtures were
staged in its fresh owned directory. Positive transform/version/missing-symbol
and unload checks passed. The missing library returned exit 1 and empty stdout,
but validation failed on the actual diagnostic shape:

```text
dlopen failed: dlopen failed: library "<owned-staging>/liboot_probe_missing.so" not found
```

A second diagnostic run confirmed that shape. Both runs independently verified
that their own staging path was absent after cleanup. No personal files, saves,
keys or game assets were accessed on Android. The diagnostic parser fix is not
implemented. Existing Sol approval covers the pre-device preparation diff, not
this unresolved device finding. #115 therefore stays open and size:hard.

## Record review

Independent Sol review identified stale pause/resume wording in these records.
The lead corrected it, and final Sol re-review approved the checkpoint
documentation with no findings. This review covers record accuracy; the full
native build and its final ELF/linkage evidence are still pending.

## Hosted checks and independent gates

At the refreshed pre-update heads, #118 had eleven successful hosted checks.
#147 had successful Ubuntu/Windows/macOS workspace and Android cross-check jobs,
with both iOS jobs cancelled. #149 reported no checks. These are snapshots and
must be refreshed on the final heads. No Windows/macOS/iOS jobs were manually
started or retried; automatically triggered jobs are out of scope and are not
SteamOS or Android device acceptance evidence.

Spec approval, SteamOS runtime acceptance, complete Android loader execution,
NativeActivity execution, Android app-local compilation, signing, full
owner-copy acceptance and production first boot all remain separate open gates.

## Cold-start continuation

1. Re-read AGENTS.md, PIPELINE.md, SPEC.md, ROADMAP.md, docs/code-map.md,
   GLOSSARY.md, PEERS.md and every ADR. Refresh main, issue claims/comments,
   PR heads/bases/reviews/checks and remote branches. Preserve these checkpoints;
   do not reuse an unrelated stale worktree or duplicate #109/#115/#148.
2. Finish the current #150/#151 patched full compilation before launching another
   build. Inspect the private status record and preserve the two-worker limit,
   exact source pin plus reviewed patch, isolated dependencies and read-only
   owner input. Verify completed ELF/DT_NEEDED linkage and obtain final Sol
   evidence review. Then reclaim safe rebuildable scratch/caches, checking
   ownership, active use and final free space. No cleanup has occurred yet.
3. Continue #115 only when Android work resumes. Give Luna only the runner and
   authored tests in a fresh worktree. Handle the observed repeated prefix
   narrowly while requiring the exact missing path, exit 1 and empty stdout;
   retain wrong-dependency/permission rejection. Obtain independent Sol review,
   fixes and final re-review, then run the bounded explicit-target check after
   reconfirming model/ABI/API. Independently verify owned staging cleanup.
4. Under #109, separately establish actual native startup and approved matched
   scene/settings/capture conditions, then samples and 30-minute soaks on each
   required device. Treat #72, app-local compilation, signing, full owner-copy
   acceptance and production first boot as separate gates.
5. Keep private game inputs, generated code, saves, keys and raw captures/logs
   outside Git and CI. Publish only permitted summaries and conditions. Update
   the queue/maps as issue-scoped work actually finishes. Do not restart any
   work solely because this handoff exists.
