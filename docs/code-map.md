# Universal build code map

## Audit baseline — 2026-11-30

This inventory describes `main` at [`47c8ba39`](https://github.com/iannitram/OOT-Universal/commit/47c8ba3987de82cdf9bfd2dedff249bda6c730f6). [ROADMAP.md](../ROADMAP.md) tracks gates and delivery. [PEERS.md](../PEERS.md) records donor revisions and file-level credit. The base and spec remain open, and [docs/adr](adr/README.md) contains only the ADR convention.

## Workspace inventory

| Location | Entry points | Behavior on the baseline |
| --- | --- | --- |
| [`Cargo.toml`](../Cargo.toml), [`Cargo.lock`](../Cargo.lock), [`rust-toolchain.toml`](../rust-toolchain.toml) | Root `oot-frame-check` and six member crates | Rust 1.100.0. Workspace members are contracts, copy, build, platform support, settings codec and saves. The standalone ABI probe has its own manifest and lockfile. |
| [Frame library](../src/lib.rs), [CLI](../src/main.rs), [CLI tests](../tests/cli.rs) | `check_frame`, `FrameInfo`, `oot-frame-check` | Validates one standard Zstandard frame's structure and exact end of input. Skips payload bytes. Reports declared metadata and checksum presence. CLI accepts one or more regular files and exits 0 for success, 1 for a file/framing error and 2 without inputs. |
| [Contracts: copy identity](../crates/contracts/src/copy.rs) | `CopyIdentity::new` | Normalizes hex case and decimal version spelling after syntax validation. The copy crate decides whether the normalized tuple is supported. |
| [Contracts: target](../crates/contracts/src/target.rs) | `TargetProfile::new`, `family` | Validates architecture/platform pairs and groups desktop and mobile. Native linkage, SDK and device capability are checked elsewhere. |
| [Contracts: settings](../crates/contracts/src/settings.rs) | `Settings::new`, `Resolution`, `FrameCap`, `Upscaler` | Schema v1. Defaults are native resolution, 60 FPS, upscaling off and extras off. Explicit dimensions are nonzero. Controller mapping and device capability are outside the type. |
| [Contracts: launcher focus](../crates/contracts/src/launcher_focus.rs), [tests](../crates/contracts/tests/launcher_focus.rs) | `LauncherFocus::handle`, `Effect::ApplySettings` | Models Continue and Settings with ordered controller actions. Back discards draft changes and restores focus. Apply emits the full validated settings value. |
| [Contracts: setup progress](../crates/contracts/src/setup_progress.rs), [tests](../crates/contracts/tests/setup_progress.rs) | `SetupProgress::apply`, `retry`, `AttemptId` | Models copy verification and synthetic build in order. Attempt and stage checks reject stale events. Failure and cancellation allow explicit retry with a new ID. |
| [Settings codec](../crates/settings-codec/src/lib.rs), [file API](../crates/settings-codec/src/file.rs) | `encode`, `decode`, `file::read`, `file::write_atomic` | Bounds schema v1 JSON at 4,096 bytes and rejects invalid values or unknown fields. Writes stage and sync a sibling file before rename. The caller supplies a trusted destination. |
| [Windows settings](../crates/settings-codec/src/windows_store.rs), [path tests](../crates/settings-codec/tests/windows_path.rs) | `load_current_user`, `save_current_user`, explicit Local AppData variants | Uses Local AppData with `OOT-Universal/settings.json`. A genuinely absent file yields defaults. Explicit save creates the app directory. |
| [Linux settings](../crates/settings-codec/src/xdg_store.rs), [XDG resolver](../crates/settings-codec/src/xdg_path.rs) | `resolve_config_home`, `load_from_config_home`, `save_to_config_home`, current-user variants | Uses absolute `XDG_CONFIG_HOME` or falls back to `HOME/.config`, with `oot-universal/settings.json` underneath. An absent file yields defaults. A new app directory is requested with mode `0700` subject to umask. Existing permissions are preserved. |
| [Android settings](../crates/settings-codec/src/android_store.rs), [path resolver](../crates/settings-codec/src/android_path.rs) | `load_from_files_dir`, `save_to_files_dir` | Uses an app-private files directory supplied by the caller with `oot-universal/settings.json` underneath. Shares missing-file defaults and bounded atomic writes. Framework wiring remains open. |
| [Copy identity gate](../crates/copy/src/lib.rs) | `validate_identity`, `SupportedIdentity` | Checks the exact supported program, update and build tuple. No real file metadata is read by the gate. |
| [Synthetic copy acceptance](../crates/copy/src/synthetic.rs) | `validate_synthetic_fixture`, `read_synthetic_fixture`, `read_compressed_synthetic_fixture`, `read_synthetic_fixture_directory` | Requires the two fixed names and exact authored bytes. Stream and directory readers return an owned acceptance snapshot after validation. A stream reads at most 65 bytes per asset to detect overflow. The directory entry point checks identity before I/O and rejects invalid types, links and reparse points at the inspected paths. It expects a trusted, stable fixture tree. |
| [Bounded decoder](../crates/copy/src/zstd_decode.rs) | `decode_frame`, `DecodeLimits` | Decodes one synthetic frame within input, window and output limits. Rejects dictionary frames, trailing frames, size mismatches and invalid optional checksums. |
| [Staged build](../crates/build/src/lib.rs), [native tests](../crates/build/tests/native_failures.rs), [compressed snapshot test](../crates/build/tests/compressed_snapshot.rs) | `build_synthetic`, `build_synthetic_snapshot`, `verify_generation` | Runs an explicit native compiler and a bundled C fixture before publishing a generation by rename. The snapshot variant checks the staged bytes and EOF in the native fixture. The v1 manifest verifies executable size and SHA-256. Windows drains compiler and probe descendants with Job Objects. Other hosts cancel the direct child. |
| [Build cache key](../crates/build/src/cache_key.rs), [keyed build and verifier](../crates/build/src/lib.rs) | `compute_cache_key`, `build_synthetic_keyed`, `build_synthetic_snapshot_keyed`, `verify_keyed_generation` | Keys fixed staged files, target, compiler identity, options, ABI and schema versions. Keyed builds publish `artifact.key` with the existing manifest. Verification checks a selected trusted generation, expected key, exact manifest digest and executable. The caller vouches for compiler facts. Automatic lookup, reuse and eviction remain open. |
| [Save backup](../crates/saves/src/snapshot.rs), [tests](../crates/saves/src/snapshot/tests.rs), [format and limits](../crates/saves/README.md) | `back_up`, `restore`, `read_receipt`, `BackupLimits` | Publishes a bounded copy and SHA-256 receipt for authored fake saves. Rejects links, invalid or case-colliding names, unsupported entries and limits. Tested pre-publication failures preserve the prior receipt. Restore verifies the generation, requires an empty destination and verifies copied bytes. |
| [Relay decisions](../crates/saves/src/relay_decision.rs) | `decide`, `RelayAction` | Uses fake local, remote and previously agreed revisions. Suggests a direction on first sync with one side present or a one-sided edit. Divergence and loss of agreed data require explicit resolution. Offline defers. Only matching observed revisions advance the baseline. |
| [Platform helpers](../crates/platform-support/src/lib.rs) | See platform helpers below | Shared helpers for quoting, path selection and platform feasibility. Runtime adapters remain planned. |

Run the frame CLI with `cargo run --locked -- path/to/frame.zs`. Run the workspace build, test, lint and target checks from the root. The standalone probes have separate scripts and requirements. [Local validation guide](validation/local-checks.md).

## Platform helpers

| Location | Entry point | Proven boundary |
| --- | --- | --- |
| [XDG Exec quoting](../crates/platform-support/src/desktop_exec.rs), [example](../crates/platform-support/examples/desktop_entry.rs) | `desktop_exec` | Quotes one absolute executable path for a Desktop Entry. Installation, Steam shortcuts and artwork remain open. |
| [Apple compiler floor](../crates/platform-support/src/apple_cpu.rs), [example](../crates/platform-support/examples/apple_cpu.rs) | `audit_m1_macros` | Checks Apple AArch64 compiler macro output against the M1 feature floor. Linking and signing have their own checks. |
| [Mach-O report](../crates/platform-support/src/macos_links.rs), [example](../crates/platform-support/examples/macos_links.rs) | `unexpected_load_names` | Reviews a successful `otool -arch arm64 -L` report for unexpected dependency paths. A valid header-only report is accepted. Actual library resolution is outside this check. |
| [Android build policy](../crates/platform-support/src/android_pack.rs) | `decide_pack_step`, `AndroidPackReadings::decide` | Interprets supplied Android battery and thermal readings and chooses a worker limit or pause. Raw unknown values are handled explicitly. Live collection and scheduling remain open. |
| [Android private build paths](../crates/platform-support/src/android_paths.rs) | `resolve_android_build_root` | Resolves a fixed root with staging and publication siblings under the supplied app no-backup directory. Android Context wiring remains open. |

The frame walker and selected platform helpers adapt peer code. The [import ledger](../PEERS.md#imported-code) records the original source, version and license. Complete Relink and Longshot trees remain on the import branches. G2 materializes pinned emitter/lifter sources temporarily for authored probes.

## Hosted verification

The Rust workflow runs on pull requests and pushes to `main`. The other workflows below filter pull requests and pushes by relevant files. Their linked runs establish the listed checks on their recorded commits.

| Workflow | Probe or entry point | Verified result |
| --- | --- | --- |
| [Rust checks](../.github/workflows/rust.yml) | `cargo fmt`, workspace tests and strict Clippy. Rust target checks. | Linux, Windows and macOS pass. Android ARM64 and iOS device and simulator ARM64 type-check. [Audited merge run](https://github.com/iannitram/OOT-Universal/actions/runs/46544228142) |
| [Windows staged build](../.github/workflows/build-windows-smoke.yml) | [Native smoke](../tools/probes/build/run-windows-smoke.ps1), [package smoke](../tools/probes/build/package-windows-smoke.ps1), [standalone verifier](../tools/probes/build/verify-windows-package.ps1) | Runs Clang builds, publication, keyed verification and cancellation/error regressions. Verifies the exact `probe.exe` and `artifact.manifest` archive, then runs the extracted fixture. [Audited merge run](https://github.com/iannitram/OOT-Universal/actions/runs/46544228135) |
| [Native desktop ABI](../.github/workflows/abi-native.yml) | [C driver and Rust probe](../tools/probes/abi/README.md) | macOS ARM64 and Linux x86-64 run ABI version, scratch, callback and shutdown checks. [Hosted run](https://github.com/iannitram/OOT-Universal/actions/runs/46354160672) |
| [G2 desktop translation](../.github/workflows/g2.yml) | [G2 probe](../tools/probes/g2/README.md) | Hosted Windows x86-64 and macOS ARM64 run authored arithmetic, branch, memory and vector cases from both candidate emitters. Also checks complete authored branch and call functions from both lifters and a freestanding ARM64 object. [Hosted run](https://github.com/iannitram/OOT-Universal/actions/runs/46164154146) |
| [Shared library](../.github/workflows/shared-library.yml) | [Loader and ABI bridge](../tools/probes/shared-library/README.md) | Linux and Windows load a synthetic shared library and call the Rust ABI through a versioned function table. Windows tests a Unicode path and export rejection. [Hosted run](https://github.com/iannitram/OOT-Universal/actions/runs/46354915171) |
| [Android ABI and APK](../.github/workflows/android-abi.yml) | [NDK ABI link](../tools/probes/android/build-android-arm64.sh), [loader link](../tools/probes/android/build-android-shared-library.sh), [G2 link](../tools/probes/android/build-android-g2.sh), [APK packager](../tools/probes/abi/package_android_apk.sh) | Links ARM64 API 24 ABI, loader and G2 fixtures. Checks architecture, Android linkage and a test-signed NativeActivity APK. [Hosted run](https://github.com/iannitram/OOT-Universal/actions/runs/46511134057) |
| [iOS SDK link](../.github/workflows/ios-abi-link.yml) | [SDK link script](../tools/probes/abi/link_ios.sh) | Links the synthetic ABI driver and both G2 instruction fixtures for separate ARM64 device and simulator platforms. [Hosted run](https://github.com/iannitram/OOT-Universal/actions/runs/46354160628) |
| [iOS Simulator ABI app](../.github/workflows/ios-simulator-app.yml) | [Package](../tools/probes/abi/package_ios_simulator.sh), [run](../tools/probes/abi/run_ios_simulator.py) | Verifies an ad hoc signed app archive, installs it on a fresh ARM64 simulator and reads the exact sandbox result from the driver. [Hosted run](https://github.com/iannitram/OOT-Universal/actions/runs/46354160637) |
| [Software Vulkan](../.github/workflows/vulkan-compute.yml) | [Vulkan probes](../tools/probes/vulkan/README.md), [Android Vulkan link](../tools/probes/android/build-android-vulkan.sh) | Linux Lavapipe verifies compute and offscreen draw readback. Also cross-links both probes for Android ARM64 and runs mocked ADB tests. [Hosted run](https://github.com/iannitram/OOT-Universal/actions/runs/46511134037) |
| [Native Metal](../.github/workflows/metal-compute.yml) | [Metal probe](../tools/probes/metal/README.md) | Links on macOS ARM64 and verifies compute and offscreen draw readback on a hosted Apple Paravirtual device. The harness reports when a Metal device is unavailable. [Hosted run](https://github.com/iannitram/OOT-Universal/actions/runs/46153024992) |

The [Android ABI verifier](../tools/probes/android/run_android_abi.py) targets an explicit ARM64 ADB device and checks a fresh completion marker from the launched NativeActivity process. The [Android Vulkan verifier](../tools/probes/android/run_android_vulkan.py) stages both probes on an explicit target and requires hardware-mode readback. The hosted checks exercise the verifier logic with mocks. Actual ARM64 APK execution, Adreno readback and app-local compilation remain separate, open checks.

The Windows ZIP, Android APK and iOS Simulator archive are validation artifacts. Each contains only authored fixture outputs and the metadata needed to verify or run them. Owner-device play, signing, update recovery and release auditing remain open.

## Proposed production layout

The following locations are planning sketches and do not exist at the audit SHA. In particular, the save backup and relay decision probes live in [`oot-saves`](../crates/saves/src/lib.rs). The existing launcher models live under [`oot-contracts`](../crates/contracts/src/lib.rs). Production crate boundaries remain subject to ADRs.

| Proposed location | Responsibility | Gate |
| --- | --- | --- |
| `crates/contracts/src/{build,session,error}.rs` | Requests, runtime and session contracts, and typed operational errors. | U02, G3 |
| `third_party/recompiler/` | Approved and pinned recompiler subset with licenses, tooling and applicable tests. | G1, U04 |
| `crates/runtime/src/{abi,memory,thread,time,fs,input,audio,video}.rs`, `include/oot_runtime.h` | Production Rust host services and public C ABI. Use fixed-width types, version negotiation, bounded buffers and defined ownership. Cover invalid handles, partial startup and shutdown. | G3, U05 |
| `crates/render/src/`, `crates/render-vulkan/src/`, `crates/render-metal/src/` | Shared resource and command semantics. Native Vulkan and Metal presentation, shader and texture translation, capabilities, synchronization and loss recovery. | G4, U06–U07 |
| `crates/saves/src/{manifest,relay,conflict,progress}.rs` | Live adapter and manifests, conflict resolution and actual save progress. | G6, U08 |
| `crates/session/src/{launch,lifecycle,update}.rs` | Own sync-before-play, runtime lifetime, crash recovery and save backup before replacement. | U08–U09, U10–U12 |
| `crates/launcher/src/{app,view_model,controller,settings}.rs`, `ui/` | Continue, Setup, Settings, Saves and About pages. Map controller actions and connect setup and settings to services. | G6, U09 |
| `crates/platform/src/{paths,controller,audio,diagnostics}.rs` | Narrow platform adapters for native input, audio, storage and redacted diagnostics. | U02, U05, U09 |
| `crates/steam/src/{shortcut,artwork}.rs`, `platform/` | Desktop/SteamOS registration, allowed artwork and application manifests for desktop and mobile. | U10–U12 |
| `crates/upscale/src/{fsr,metalfx}.rs` | Native upscaling hooks and capability validation. | U13 |

## Planned end-to-end flow

1. **Import and validate.** Inspect an owner-selected local copy for the exact supported identity. Stage a bounded private snapshot of required assets without changing the source. Issue a production acceptance token only after validating both identity and bytes.
2. **Build and publish.** Check the toolchain and target, recompile locally, link to the selected Rust ABI, verify output metadata and publish atomically. Preserve the last good installation and saves on cancellation or failure.
3. **Prepare play.** Resolve save relay state, pull when appropriate, apply validated settings and controller mappings, then start the runtime. Launch stays gated on accepted input and verified output.
4. **Play.** Generated C calls Rust host services through the C ABI. The Vulkan or Metal backend owns native resources and presentation. Build and renderer cache identity covers the actual source, tool, target, ABI and configuration inputs.
5. **Exit and update.** Flush and snapshot saves, push or record pending sync, and release resources. Back up before updates, handle migration and rollback, and account for mobile suspension separately from a clean exit.

When a PR moves one of these responsibilities into the codebase, update the inventory, the roadmap status and the exact evidence together. Keep synthetic, SDK link, simulator and owner-device checks distinct.
