# Universal build code map

## Foundation and historical audit baseline

The historical audit on 2026-11-26 used baseline `fdd935716260547c91875617ccbb043bd940b959`, merged peer-reuse PR #3. The inventory below also includes the subsequent foundation and platform helpers. Read [the roadmap](../ROADMAP.md) for platform gates. [The peer survey](../PEERS.md#platform-peer-survey--2026-11-26) records external evidence separately from code present here. Later proposed paths and interfaces are not stable APIs.

| Existing location | API/entry point | Behavior and limits |
|---|---|---|
| [`Cargo.toml`](../Cargo.toml), [`Cargo.lock`](../Cargo.lock) | Root `oot-frame-check` workspace with contracts, copy identity, build, platform support and settings codec crates | The root checker and shared contracts stay dependency-free. The settings codec keeps its JSON dependencies in a separate crate. |
| [`crates/contracts/src/copy.rs`](../crates/contracts/src/copy.rs) | `CopyIdentity::new` and normalized accessors | Validates 16-hex program ID, `v` plus decimal version and 8-hex build ID; normalizes hexadecimal case and decimal leading zeroes. This is syntax validation only, not supported-version policy. |
| [`crates/contracts/src/settings.rs`](../crates/contracts/src/settings.rs) | `Settings`, `Resolution`, `FrameCap`, `Upscaler` | Validates the in-memory schema version and represents native or nonzero explicit resolution. Defaults to native resolution, 60 FPS, upscaling off and extras off. Serialization, controller mapping and device capability checks remain open. |
| [`crates/contracts/src/launcher_focus.rs`](../crates/contracts/src/launcher_focus.rs) | `launcher_focus::LauncherFocus::handle` (U09) | Models focus on Continue and Settings with synthetic controller actions. Back restores focus and discards the draft. Apply returns the complete validated `Settings` payload. [Integration tests](../crates/contracts/tests/launcher_focus.rs) exercise the public API. |
| [`crates/settings-codec/`](../crates/settings-codec/README.md) | Bounded schema v1 JSON codec (U02) | Encodes and decodes every setting. The file API bounds reads and stages atomic replacements in an explicit destination directory. The Windows store resolves the per-user file under Local AppData, supplies defaults when absent, and atomically saves explicit changes. The Linux `xdg_store` uses the absolute XDG config home or falls back to the home directory's `.config` and shares the same bounded atomic store. The Android store uses a fixed path under the platform-supplied app files directory, with the same bounded file codec and atomic replacement. Framework wiring, other platform paths and migration remain open. |
| [`crates/saves/`](../crates/saves/README.md) | `back_up`, `restore`, `read_receipt`, `BackupLimits` (U08) | Local backup probe, tested only on authored fake save directories. It walks a caller-supplied absolute save directory under limits (default 1024 entries, 16 MiB per file, 64 MiB total, depth 16, 255-byte names) and rejects symlinks, junctions and reparse points, other non-regular files, invalid, Windows-reserved and case-insensitively duplicate names, and nested roots. Files are copied to a private `staging-<id>` under the backup root and re-read against the source bytes. Staging is then renamed to `generation-<id>` and a strictly parsed receipt (SHA-256 per file) replaces `receipt`. Failed copy or verification keeps the prior generation and receipt. `restore` verifies every byte against the receipt before filling an empty directory. `relay_decision::decide` recommends a direction only for first sync with one side present or a one-sided change against a known baseline. It defers offline, requires explicit resolution for divergence or missing agreed data, and advances the baseline only when both observed revisions agree. Save-relay integration, per-platform save roots, transfers, progress and session wiring remain open. |
| [`crates/contracts/src/target.rs`](../crates/contracts/src/target.rs) | `TargetProfile::new`, architecture/platform accessors, `family` | Keeps architecture distinct from platform and classifies desktop/mobile. Recognizes planned platform and probe combinations, including Linux ARM64 for portability probes. No ABI, device/simulator distinction or runtime capability guarantee. |
| [`crates/copy/src/lib.rs`](../crates/copy/src/lib.rs) | Pure identity gate | Matches the supported program, update and build and returns an opaque token on success. It does not inspect a copy or validate assets. |
| [`crates/copy/src/synthetic.rs`](../crates/copy/src/synthetic.rs) | Synthetic acceptance token (U03) | Validates the supported tuple and exact contents of two authored assets. The token borrows the validated bytes. The stream API validates descriptors first and reads up to 65 bytes per stream before returning owned, validated bytes. The `read_compressed_synthetic_fixture` API accepts one bounded Zstandard frame per asset and returns the same owned token after exact decoded-byte validation. The `read_synthetic_fixture_directory` API loads the same fixed files from a trusted, stable authored directory, rejecting parent traversal, links and wrong file types at the inspected paths. Real copy metadata and filesystem inspection remain open. |
| [`src/lib.rs`](../src/lib.rs) | `check_frame<R: Read + Seek>(&mut R) -> io::Result<FrameInfo>` | Seeks to start, parses one standard Zstandard frame, checks block limits/bounds, optional checksum bytes and exact end. Skips payload; rejects concatenated/skippable frames. Returns framing results, not proof of decompressibility. |
| [`src/lib.rs`](../src/lib.rs) | `FrameInfo { content_size: Option<u64>, dictionary_id: Option<u32>, has_checksum: bool, blocks: u64 }` | Size/dictionary are declared metadata; checksum flag is presence only. Callers must not treat any field as authenticated. |
| [`src/lib.rs`](../src/lib.rs) | Private `bytes`, `invalid`; four unit tests | Little-endian reads and typed IO errors. Tests metadata, valid layout, truncation, reserved fields/trailing data and block/window limits. |
| [`crates/copy/src/zstd_decode.rs`](../crates/copy/src/zstd_decode.rs) | `decode_frame`, `DecodeLimits` (U03) | Decodes one synthetic Zstandard frame under explicit input, window and output limits. Rejects dictionary frames, declared-size mismatch and invalid content checksums. |
| [`src/main.rs`](../src/main.rs) | `main() -> ExitCode`; binary `oot-frame-check` | Accepts OS-string file paths, checks regular-file metadata, opens a buffered reader and checks each file. Exit 0 all pass, 1 any file/framing error, 2 no arguments. Prints local paths: do not automatically upload output as diagnostics. |
| [`tests/cli.rs`](../tests/cli.rs) | `checks_local_files_and_returns_failure_for_bad_input` | Synthetic local file integration test, not a game-copy test or all review smoke cases. |
| [`.github/workflows/rust.yml`](../.github/workflows/rust.yml), [`rust-toolchain.toml`](../rust-toolchain.toml) | `test`, `cross-check` jobs; Rustup toolchain selection | Both jobs use Rust 1.100.0. Desktop fmt/test/Clippy runs on Linux/Windows/macOS; `cargo check` runs on Android arm64 and iOS device/simulator arm64. Local reproduction and synthetic-fixture rules: [`docs/validation/local-checks.md`](validation/local-checks.md). A hosted matrix has passed; mobile linking/package tests remain separate. |
| [`PEERS.md`](../PEERS.md) | Imported-code ledger | Source commit and GPL credit for Rust frame walker. Full import branches are reference material; they are not source directories on main. |
| [`docs/adr/README.md`](adr/README.md) | ADR convention | No numbered architecture decision exists yet. Spec/base/UI decisions must not be inferred from proposed names below. |
| [`crates/build/`](../crates/build/README.md) | `build_synthetic`, `build_synthetic_snapshot`, `compute_cache_key` (U04) | Compiles and executes a bundled C fixture with an explicit host compiler. The snapshot entry point stages both fixed fixture files and checks their contents in the compiled program before publication. Publishes verified output from private staging with a versioned executable manifest. The verifier checks recorded byte length and SHA-256. [Hosted Windows validation](../.github/workflows/build-windows-smoke.yml) checks success, concurrent publication, compiler failure, executable rejection and cancellation during the direct compiler and synthetic executable. Compiler and probe launch failures are distinguishable. Windows cancellation contains descendants of both host processes before staging cleanup. The Windows synthetic package includes only the verified executable and artifact record, and the [standalone verifier](../tools/probes/build/verify-windows-package.ps1) checks that allowlist and bounded manifest and executable bytes. A base-neutral SHA-256 cache key covers the staged fixture bytes, target, compiler identity, fixed options and ABI and schema versions, and takes no host path. The opt-in keyed build entry points publish an `artifact.key` receipt with the manifest. `verify_keyed_generation` validates a selected trusted generation against the expected key, the exact bounded manifest and the executable bytes. Automatic cache reuse and selected-recompiler integration remain pending. |
| [`tools/probes/abi/`](../tools/probes/abi/README.md) | Synthetic C/Rust probe (U01/G3/G5) | Exercises fixed-width calls, callbacks, bounded scratch data and ownership through shutdown. [Desktop CI](../.github/workflows/abi-native.yml) runs the driver on macOS ARM64 and Linux x86-64. Hosted [iOS](../.github/workflows/ios-abi-link.yml) and [Android](../.github/workflows/android-abi.yml) jobs link the driver. Hosted [simulator packaging and launch](../.github/workflows/ios-simulator-app.yml) adds a UIKit entry point, executable/plist validation, ad hoc signature verification, and a real launch on a fresh discovered iPhone simulator with the exact driver result checked. Hosted Android packaging verifies a signed ARM64 NativeActivity APK. The [Android runtime verifier](../tools/probes/android/run_android_abi.py) takes an explicit ARM64 ADB target and checks a fresh completion marker from the app process. Android runtime evidence, physical iOS execution and selected-base ABI extraction remain pending. |
| [`tools/probes/g2/`](../tools/probes/g2/README.md) | Synthetic AArch64 translation probe (U01/G2) | Both pinned emitters translate synthetic ADD, conditional branch, bounded store/load and vector immediate cases. [Desktop CI](../.github/workflows/g2.yml) runs the emitted C on Windows x86-64 and macOS ARM64 and compiles freestanding AArch64 objects. SDK jobs link both instruction fixtures for Android and iOS. Desktop CI also executes authored branches and direct and indirect calls emitted by each pinned lifter, including target dispatch and link-register checks. Game lifting and mobile execution remain open. |
| [`tools/probes/shared-library/`](../tools/probes/shared-library/README.md) | Synthetic C ABI loader (U04/G5) | Linux and Windows load the synthetic library by explicit path and call into the Rust ABI through a versioned host function table. The Windows probe verifies an absolute Unicode DLL path and rejects missing exports. The Android NDK links the standalone C probes without running them on a device. |
| [`tools/probes/vulkan/`](../tools/probes/vulkan/README.md) | Synthetic compute and offscreen draw probes (U01/G4) | Hosted Linux uses Lavapipe to dispatch compute and draw an authored triangle, checking mapped readback for both. Android ARM64 NDK linkage is checked separately. The [ADB runner](../tools/probes/android/run_android_vulkan.py) stages both fixtures on an explicit ARM64 target and checks hardware-mode readback. Device execution, Adreno, presentation and game renderer integration remain open. |
| [`tools/probes/metal/`](../tools/probes/metal/README.md) | Native Metal compute and offscreen draw harness (U01/G4) | Compiles and links on hosted macOS ARM64; when available, tests compute readback and draws an authored triangle into an offscreen RGBA8 target with shared-buffer blit readback. Reports no-device and identifies paravirtual runs without asserting physical-GPU validation. |

Current invocation: `cargo run --locked -- path/to/frame.zs [another.zs]`. Current validation: `cargo fmt --all --check`, `cargo test --locked --workspace`, `cargo clippy --locked --workspace --all-targets -- -D warnings`, and workspace target checks. Run them with pinned Rust 1.100.0; see [`docs/validation/local-checks.md`](validation/local-checks.md). The JSON codec, explicit file API, and settings paths for Windows and Android are available. Launcher wiring and migration remain open.

### Platform support helpers

- [`desktop_exec`](../crates/platform-support/src/desktop_exec.rs) generates one XDG Exec value for an absolute executable path. The example emits a synthetic desktop entry for validator checks. Desktop installation and Steam registration are planned.

- [`audit_m1_macros`](../crates/platform-support/src/apple_cpu.rs) evaluates Clang macro output for the donor’s Apple ARM64 M1 floor. Run `clang -target arm64-apple-ios -mcpu=apple-m1 -dM -E -x c - </dev/null | cargo run --locked -p oot-platform-support --example apple_cpu`. Use `arm64-apple-macos` for a macOS preprocessor check. SDK linking, signing and device support have separate gates.

- [`decide_pack_step`](../crates/platform-support/src/android_pack.rs) evaluates battery and thermal readings for the next Android local build step. `AndroidPackReadings` translates raw framework values into that policy. Live reading collection and worker scheduling remain planned.
- [`resolve_android_build_root`](../crates/platform-support/src/android_paths.rs) derives a fixed synthetic build root from the app's no-backup directory, with staging and published generations as siblings. Live Android Context wiring remains open.

- [`unexpected_load_names`](../crates/platform-support/src/macos_links.rs) flags machine-specific Mach-O dependency paths. Run `otool -arch arm64 -L <binary>` and check that it exits successfully before saving stdout as `report.txt`; then run `cargo run --locked -p oot-platform-support --example macos_links < report.txt`. Empty stdout is rejected, while a valid header-only report means the binary has no dylib dependencies and is accepted with an explanatory message. Actual dyld resolution and signing still need Mac validation.

## Proposed ownership and layout

The workspace keeps the current root package and CLI stable. Add workspace members as their responsibilities become concrete. The `crates/` layout below is a proposed separation of responsibilities; split or combine crates in an ADR when actual coupling is understood. Do not generate empty crates simply to make the map appear implemented. Preserve the current helper API or provide an explicit migration if moved later.

| Proposed path | Package | Responsibility / code to add | Depends on |
|---|---|---|---|
| `crates/contracts/src/{build,session,error}.rs` | U02 | Add build requests, session state and an operational error model. No toolkit/renderer dependency. | Workspace; G3 decisions for later contracts |
| `third_party/recompiler/` | U01/U04 | Proposed destination for approved, pinned base recompiler and required public support code; preserve license/NOTICE and applicable peer tests. Exact subset chosen after G1. | Base decision and provenance audit |
| `crates/runtime/src/{abi,memory,thread,time,fs,input,audio,video}.rs` | U05 | Rust implementation of required host services, address translation and lifetime control. Exact service list comes from G3; filenames do not imply the base is already compatible. | contracts and ABI ADR |
| `include/oot_runtime.h` | U05 | Public C ABI header: fixed-width types, opaque handles, callbacks and documented ownership/error rules. C header is an interface, not a new C runtime. | ABI contract |
| `crates/render/src/{commands,resources,capabilities,shader,cache}.rs` | U06/U07 | Backend-neutral render operations/resources, capability negotiation, shader input contract and cache identity. Avoid exposing Vulkan-only concepts to the runtime. | G4 and runtime contract |
| `crates/render-vulkan/src/{device,surface,commands,shader,pipeline,texture,sync,present}.rs` | U06 | Rust Vulkan implementation, selected bindings, shader translation/tool integration, texture support, barriers and swapchain recovery. | render, Vulkan probe |
| `crates/render-metal/src/{device,surface,commands,shader,pipeline,texture,sync,present}.rs` | U07 | Native Metal implementation, translation/compiler integration and lifecycle; no assumption that peer SPIR-V alone solves Metal. | render, Metal probe |
| `crates/saves/src/{manifest,relay,snapshot,conflict,progress}.rs` | U08 | `snapshot.rs` local backup exists (see Existing location); pending: save-relay adapter, only save-folder sync, conflicts/offline recovery, safe progress extraction. Do not pretend raw save mtime is completion progress. | contracts, inspected save-relay API |
| `crates/session/src/{launch,lifecycle,update}.rs` | U08/U09 | Single owner of sync-before-play, process/in-process runtime ownership, exit/crash handling and backup-before-update. Do not launch on a failed version gate. | build, saves, runtime |
| `crates/launcher/src/{app,view_model,controller,settings}.rs`, `ui/` | U09 | Continue/setup/settings/saves/about, focus navigation, progress/cancel/retry and persisted launch settings. `ui/` format awaits toolkit ADR. | contracts; session via injectable services |
| `crates/platform/src/{paths,controller,audio,diagnostics}.rs` | U02/U05/U09 | Narrow platform adapters, sandbox storage, input/audio lifecycle and opt-in redacted diagnostics. Replace module topology if needed to avoid platform dependency cycles. | platform probes |
| `crates/steam/src/{shortcut,artwork}.rs` | U10 | Idempotent Steam registration, permitted artwork and Game Mode arguments; preserve unrelated library entries. | launcher and platform paths |
| `platform/{linux,windows,macos,ios,android}/` | U10 / U11 / U12 | Native build/package manifests and lifecycle entry points; signing references rather than credentials. Rust remains application logic; any mandatory platform glue needs a recorded M11 boundary decision. | Selected toolchains and playable components |
| `crates/upscale/src/{fsr,metalfx}.rs` | U13 | Renderer-owned integration hooks and capability/settings validation; actual API boundaries selected with backend owners. FSR source/license pin required before reuse. | native renderers and G6 |
| `tests/{contracts,copy,build,abi,saves,launcher,render}/` | U02–U14 | Proposed test areas; synthetic C caller/shaders/fake copies/relay and subprocess doubles. Do not store proprietary game fixtures. | Corresponding implementation |
| `tools/` and `docs/validation/` | U00/U14 | Planned Rust release allowlist checker and owner validation templates. The local-check guide is already listed above. | release tooling and artifact policy |

## Proposed contracts for implementation briefs

These signatures describe responsibilities, not public APIs that can be called today. Final lifetimes, async policy and naming belong in U02/G3 ADRs. Keep interfaces small enough to test without game files or a renderer.

```rust
// contracts + copy: pure identity decision before installation side effects.
fn inspect_copy(root: &Path) -> Result<CopyIdentity, CopyError>;
fn validate_identity(found: &CopyIdentity) -> Result<SupportedIdentity, CopyError>;
fn validate_copy_assets(root: &Path, identity: &SupportedIdentity)
                        -> Result<SupportedCopy, CopyError>;

// build: explicit host/target tools, cancellation and a non-game diagnostic stream.
fn plan_build(copy: &SupportedCopy, target: &TargetProfile,
              tools: &Toolchain) -> Result<BuildPlan, BuildError>;
fn run_build(plan: &BuildPlan, events: &mut dyn BuildEvents,
             cancel: &Cancellation) -> Result<LocalArtifact, BuildError>;

// saves/session: no renderer dependency; fake implementations in tests.
trait SaveStore {
    fn pull(&mut self) -> Result<SaveSnapshot, SaveError>;
    fn push(&mut self, snapshot: &SaveSnapshot) -> Result<(), SaveError>;
}
fn backup_before_update(saves: &Path) -> Result<BackupReceipt, SaveError>;
```

A `SupportedCopy` token must follow successful exact identity and required-asset checks and bind the build to those validated inputs. Validate a private snapshot or revalidate the inputs before use so replacing the original files cannot bypass the checks. `FrameInfo` can never construct it alone. `LocalArtifact` must carry target, identity, recompiler/runtime ABI and tool/input stamps, and remain in private storage. Build/cache keys must invalidate when any required source/tool/config input changes.

For the C ABI, use a generated or audited header and synthetic C caller. Specify ABI version negotiation, pointer bounds, alignment, ownership and callback lifetime. Do not pass Rust-owned `String`, `Vec` or unwinding panics across C. Test invalid handles, partial initialization and double shutdown. Do not invent exported symbols until the selected recompiler's calling convention has been examined.

The render interface needs resource creation/destruction, upload, draw/compute, synchronization, present, capabilities and recoverable surface/device loss. Share semantics and tests; each backend owns its native resources. Shader translation, guest graphics-state interpretation and texture conversion are explicit engineering tasks, not automatic results of choosing bindings.

## End-to-end flow and failure ownership

1. **Import and validate (U03):** owner chooses local input → inspect exact supported identity → stage selected inputs privately → validate required assets. Reject before installation on unsupported input. Never mutate the source copy.
2. **Build (U04):** verify target capabilities/toolchain → recompile locally → compile/link against versioned runtime ABI → verify target and ABI metadata → promote the staged result atomically. In synthetic tests, separately load and call a fixture artifact through the stub ABI. On cancel/error preserve the last good installation and saves.
3. **Prepare play (U08/U09):** resolve relay state/conflicts/offline behavior → pull saves → apply validated settings/controller mapping → open runtime. Renderer and runtime receive only the handles/paths they need.
4. **Play (U05–U07/U13):** generated C → Rust ABI/services → native render/audio/input backend. No game code is available in CI; automate against synthetic ABI programs and shaders.
5. **Exit/update (U08/U10–U12):** flush and snapshot saves → push or record pending sync → dispose resources. On updates, back up saves before replacement, migrate config separately and allow rollback. Mobile suspension is not a clean desktop process exit.

## Peer reuse boundaries

| Source | Available evidence | Next action / limit |
|---|---|---|
| Relink `tools/dump_check.py` at `54af18c…` | Adapted `check()` is already in `src/lib.rs`; GPL attribution is in source and PEERS.md. | Reuse existing Rust helper; add decompression and copy inspection in U03 rather than claim the helper supplies them. |
| Relink reference branch at `16cba084…`: `nx2/build.py`, `nx2/version.py`, `host/`, `gpu/` | Paths inspected in stored `origin/import/relink` tree during audit; this is an older snapshot, not a new live import. | Compare with selected live revision, inspect dependencies/provenance, extract contracts and recompiler subset after G1. `host/` and `gpu/` are reference implementations, not our promised Rust implementation. |
| Longshot reference branch at `fa2cc03a…`: `builder/`, `nx2/build.py`, `nx2/bake.py`, `BAKE.md` | Stored snapshot shows runtime-coupled builder and shader-bake tooling. No Longshot code integrated on main. | Reassess when renderer/cache contracts exist. Do not import caches or game-derived shader material to save a build step. |
| save-relay, totk-universal launcher modules, FSR-Vulkan | Mentioned in SPEC.md; integration APIs and exact reusable files not audited here. | G6 must pin revisions, check licenses and run adapter probes. These are reuse candidates, not installed modules or guaranteed savings. |

## Test and delivery matrix

| Boundary | Automated proof to add | Owner/device proof |
|---|---|---|
| Copy/version/assets | Fake directory/archive metadata; wrong IDs; missing/corrupt assets; extraction path and size limits; checksum/decompression failures | Accepted owner copy on every build route |
| Builder/cache/install | Fake recompiler/compiler; nonzero exit, cancel, restart, disk-full and cache invalidation; synthetic C library link/load | Real local compile time, RAM/storage and recovery on each device route |
| ABI/runtime | C/Rust conformance, memory boundaries, thread shutdown, filesystem sandbox and service mocks | Incremental boot and stable game behavior |
| Graphics | Synthetic shader compile, draw/compute/readback, cache corruption/invalidation, capability fallback; CI only on suitable GPU runners | Real first frame, correctness, driver/device loss and thermal/frame-time soaks |
| Saves/session/update | Fake relay conflicts/offline retry, crash timing, atomic backup/restore and migrations | Restart and cross-device save round trips |
| Launcher/platform | View-model controller actions, focus traversal, setting validation, fake progress/errors and packaging manifests | Controller-first use, Game Mode, mobile background/resume, signing expiry/re-sign |
| Releases | Allowlisted open-source binaries/resources, licenses, no private inputs or generated game libraries; clean install/update tests | Full six-device acceptance and private M1 completion log |

Hosted desktop tests must execute for each change before M4 can be complete; a [hosted matrix run](https://github.com/iannitram/OOT-Universal/actions/runs/45928137542) has passed. Add real mobile linking and packaging with the relevant SDK/toolchain; retain `cargo check` as a cheap earlier stage. A simulator, target check, synthetic first frame and owner gameplay are separate evidence levels.

## Keeping these maps accurate

An implementation PR updates its U-package and M-requirement status, exact files/APIs, provenance and validation evidence in the same diff. Move only the delivered subset from planned to present. Add an issue's exact expected results and dependency links before coding. Keep tool/framework choices provisional until an ADR and runnable probe justify them. Re-audit the baseline SHA after new imports; do not treat this document's proposed directory tree as existing code.
