# Universal build code map

## Audit baseline — 2026-12-08

Audited main: `bf1706c0d42dece74f5f2dc8044d9c73b4662410`. This inventory
compares actual tracked source with the roadmap; earlier December2–3 handoffs
are historical. Earlier wave increments through #175 are merged (#160 was superseded by #162); no open PR
existed at audit start. [Roadmap](../ROADMAP.md), [base/provenance](../PEERS.md)
and [audit handoff](validation/project-audit-2026-12-08.md) preserve separate gates.
The selected ProjectReLink tag still matches the ADR pin. Spec approval stays open.

## Workspace inventory

| Location | Entry points | Behavior on the baseline |
| --- | --- | --- |
| [`Cargo.toml`](../Cargo.toml), [`Cargo.lock`](../Cargo.lock), [`rust-toolchain.toml`](../rust-toolchain.toml) | Root `oot-frame-check` and seven member crates | Rust 1.100.0. Workspace members are contracts, copy, build, platform support, settings codec, saves and steam. The standalone ABI probe has its own manifest and lockfile. |
| [Frame library](../src/lib.rs), [CLI](../src/main.rs), [CLI tests](../tests/cli.rs) | `check_frame`, `FrameInfo`, `oot-frame-check` | Validates one standard Zstandard frame's structure and exact end of input. Skips payload bytes. Reports declared metadata and checksum presence. CLI accepts one or more regular files and exits 0 for success, 1 for a file/framing error and 2 without inputs. |
| [Contracts: copy identity](../crates/contracts/src/copy.rs) | `CopyIdentity::new` | Normalizes hex case and decimal version spelling after syntax validation. The copy crate decides whether the normalized tuple is supported. |
| [Contracts: target](../crates/contracts/src/target.rs) | `TargetProfile::new`, `family` | Validates architecture/platform pairs and groups desktop and mobile. Native linkage, SDK and device capability are checked elsewhere. |
| [Contracts: settings](../crates/contracts/src/settings.rs) | `Settings::new`, `Resolution`, `FrameCap`, `Upscaler` | Schema v1. Defaults are native resolution, 60 FPS, upscaling off and extras off. Explicit dimensions are nonzero. Controller mapping and device capability are outside the type. |
| [Contracts: launcher focus](../crates/contracts/src/launcher_focus.rs), [tests](../crates/contracts/tests/launcher_focus.rs) | `LauncherFocus::handle`, `Effect::ApplySettings` | Models Continue and Settings with ordered controller actions. Back discards draft changes and restores focus. Apply emits the full validated settings value. |
| [Continue session contracts](../crates/contracts/src/continue_session.rs) | `ContinueSession::start`, `apply`, `retry` | Requests pull before launch and push only after clean exit. A failed push retries with a fresh operation ID and no new pull or launch. Delayed completions cannot advance the session. Live save-relay, runtime and controller wiring remain open. |
| [Contracts: setup progress](../crates/contracts/src/setup_progress.rs), [tests](../crates/contracts/tests/setup_progress.rs) | `SetupProgress::apply`, `retry`, `AttemptId` | Models copy verification and synthetic build in order. Attempt and stage checks reject stale events. Failure and cancellation allow explicit retry with a new ID. |
| [Synthetic setup runner](../crates/build/src/setup.rs), [example](../crates/build/examples/setup.rs), [tests](../crates/build/tests/setup.rs) | `SetupRunner::run`, `SetupRunner::retry` | Checks the authored directory before build output, passes the owned snapshot to the staged build and reports typed progress. Windows Clang tests cover a verified generation. Other tests cover copy rejection, failed build, cancellation and a fresh retry attempt. |
| [Settings codec](../crates/settings-codec/src/lib.rs), [file API](../crates/settings-codec/src/file.rs) | `encode`, `decode`, `file::read`, `file::write_atomic` | Bounds schema v1 JSON at 4,096 bytes and rejects invalid values or unknown fields. Writes stage and sync a sibling file before rename. The caller supplies a trusted destination. |
| [Windows settings](../crates/settings-codec/src/windows_store.rs), [path tests](../crates/settings-codec/tests/windows_path.rs) | `load_current_user`, `save_current_user`, explicit Local AppData variants | Uses Local AppData with `OOT-Universal/settings.json`. A genuinely absent file yields defaults. Explicit save creates the app directory. |
| [Linux settings](../crates/settings-codec/src/xdg_store.rs), [XDG resolver](../crates/settings-codec/src/xdg_path.rs) | `resolve_config_home`, `load_from_config_home`, `save_to_config_home`, current-user variants | Uses absolute `XDG_CONFIG_HOME` or falls back to `HOME/.config`, with `oot-universal/settings.json` underneath. An absent file yields defaults. A new app directory is requested with mode `0700` subject to umask. Existing permissions are preserved. |
| [Android settings](../crates/settings-codec/src/android_store.rs), [path resolver](../crates/settings-codec/src/android_path.rs) | `load_from_files_dir`, `save_to_files_dir` | Uses an app-private files directory supplied by the caller with `oot-universal/settings.json` underneath. Shares missing-file defaults and bounded atomic writes. The standalone authored Android Context storage fixture wires real Context roots to these helpers; production app wiring remains open. |
| [Copy identity gate](../crates/copy/src/lib.rs) | `validate_identity`, `SupportedIdentity` | Checks the exact supported program, update and build tuple. No real file metadata is read by the gate. |
| [NUP metadata preflight](../crates/copy/src/nup.rs), [example](../crates/copy/examples/inspect_nup.rs), [tests](../crates/copy/tests/nup_metadata.rs) | `inspect_nup_update` | A read-only NUP v1 header and TOC check. [Application/patch identity policy](validation/nup-patch-title.md) accepts only the exact supported canonical or patch title at the required update and returns the canonical application identity. Bounds the TOC to 64 MiB and 4,096 title records, streams SHA-256 and requires one exact title/update match with valid directory indices. The example prints the selected metadata. ExeFS/RomFS payloads, tree, build ID and assets require further checks. |
| [ExeFS build identity](../crates/copy/src/nup.rs), [bounded Zstandard prefix](../crates/copy/src/nup/compressed.rs), [example](../crates/copy/examples/inspect_nup_identity.rs), [tests](../crates/copy/tests/nup_main.rs) | `inspect_nup_main_identity` | Verifies a bounded TOC snapshot and resolves one direct ExeFS `main` through the selected root. Reads the 96-byte NSO header from a raw extent or decodes its prefix within a 16 MiB input, 64 MiB window and 1,024-block budget. The identity mode stops at the NSO header. |
| [ExeFS module census](../crates/copy/src/nup.rs), [bounded Zstandard prefix](../crates/copy/src/nup/compressed.rs), [example](../crates/copy/examples/inspect_nup_exefs.rs), [tests](../crates/copy/tests/nup_main.rs) | `inspect_nup_exefs_modules` | Reuses the checked selected tree and requires one direct `main`. Accepts at most 256 portable ASCII direct regular records, rejects unsafe/colliding names, subdirectories, malformed extents and `.part` names, and treats an exact optional `main.npdm` as unread metadata. Reads only the 96-byte main header and four-byte magic of other modules, from raw or bounded Zstandard prefixes. Aggregate stored-prefix work is capped at 64 MiB and compressed block work at 4,096 blocks. This prefix API stays separate from complete selected-module verification below; non-main identity, NPDM and full acceptance remain separate. |
| [Selected ExeFS integrity](../crates/copy/src/nup.rs), [compressed stream](../crates/copy/src/nup/compressed.rs), [tests](../crates/copy/tests/nup_main.rs) | `verify_nup_main_record` and example `--verify-main` | Streams the selected raw or Zstandard record through SHA-256, requires exact size and extent, checks the NSO build ID and checks the Zstandard checksum when present. Limits stored and logical sizes to 1 GiB each, the window to 64 MiB and the decoder to 65,536 blocks. The CLI reports the match and byte count. Full tree and required RomFS acceptance remain. |
| [Required RomFS table metadata](../crates/copy/src/nup.rs), [example](../crates/copy/examples/inspect_nup_resource_table.rs), [tests](../crates/copy/tests/nup_resource_table.rs) | `inspect_nup_resource_table` | Resolves the selected title's reachable RomFS through the checked TOC, requires one versioned resource table under `System/Resource`, and validates the record's codec, lengths and aligned extent. Reads only metadata. Asset payload integrity and full copy acceptance remain separate. |
| [RomFS resource table integrity](../crates/copy/src/nup.rs), [streaming decoder](../crates/copy/src/nup/compressed.rs), [local ruzstd patch](../vendor/ruzstd/PATCHES.md), [example](../crates/copy/examples/inspect_nup_resource_table.rs), [tests](../crates/copy/tests/nup_resource_table.rs) | `verify_nup_resource_table` and example `--verify-table` | Reads the selected extent, streams the full logical record through SHA-256 and checks the optional outer Zstandard checksum. The inner bytes must form one complete standard frame that decodes without a dictionary, with exact declared size and optional checksum. The local MIT `ruzstd` 0.9.1 patch rejects per-block decoded output above `min(frame window, 128 KiB)`, nonzero reserved sequence-mode bits and ordinary repeat offsets beyond the frame window; dictionary-backed long offsets retain their format exception. Raw and RLE appends count toward dictionary expiry. Both layers reject trailing bytes. Limits are 64 MiB each for stored record, logical record and per-frame window, 65,536 blocks per frame, and 1 GiB of inner decoded output. Table schema/entries now have a separate contents verifier below; other asset bytes and first boot remain separate. |
| [Synthetic copy acceptance](../crates/copy/src/synthetic.rs) | `validate_synthetic_fixture`, `read_synthetic_fixture`, `read_compressed_synthetic_fixture`, `read_synthetic_fixture_directory` | Requires the two fixed names and exact authored bytes. Stream and directory readers return an owned acceptance snapshot after validation. A stream reads at most 65 bytes per asset to detect overflow. The directory entry point checks identity before I/O and rejects invalid types, links and reparse points at the inspected paths. It expects a trusted, stable fixture tree. |
| [Bounded decoder](../crates/copy/src/zstd_decode.rs) | `decode_frame`, `DecodeLimits` | Decodes one synthetic frame within input, window and output limits. Rejects dictionary frames, trailing frames, size mismatches and invalid optional checksums. |
| [Staged build](../crates/build/src/lib.rs), [native tests](../crates/build/tests/native_failures.rs), [compressed snapshot test](../crates/build/tests/compressed_snapshot.rs) | `build_synthetic`, `build_synthetic_snapshot`, `verify_generation` | Runs an explicit native compiler and a bundled C fixture before publishing a generation by rename. The snapshot variant checks the staged bytes and EOF in the native fixture. The v1 manifest verifies executable size and SHA-256. Windows drains compiler and probe descendants with Job Objects. Other hosts cancel the direct child. |
| [Staged ReLink DLL](../crates/build/src/lib.rs), [example](../crates/build/examples/relink_dll.rs), [native regression](../crates/build/tests/relink_dll.rs) | `build_relink_dll`, `verify_relink_dll_generation` | Windows uses the pinned emitter with authored instructions. The worker compiles and loads the DLL, runs the Rust ABI checks, and leaves the DLL and its separate manifest. U04 verifies the files and publishes the generation by rename. Worker failure and cancellation preserve the previous verified generation. |
| [Build cache key](../crates/build/src/cache_key.rs), [keyed build and verifier](../crates/build/src/lib.rs) | `compute_cache_key`, `build_synthetic_keyed`, `build_synthetic_snapshot_keyed`, `verify_keyed_generation` | Keys fixed staged files, target, compiler identity, options, ABI and schema versions. Keyed builds publish `artifact.key` with the existing manifest. Verification checks a selected trusted generation, expected key, exact manifest digest and executable. The caller vouches for compiler facts. The keyed build entry points now reuse verified generations and recover from corrupt cache candidates; eviction remains separate. |
| [Synthetic cache lookup](../crates/build/src/lib.rs), [native keyed-generation check](../crates/build/tests/native_failures.rs) | `lookup_verified_generation` | In a trusted stable build root, scans up to 1,024 entries and 128 direct generation directories. Skips staging and selects the first matching generation in sorted order after verifying the receipt, manifest and executable. Publication and eviction are independent. |
| [Save backup](../crates/saves/src/snapshot.rs), [tests](../crates/saves/src/snapshot/tests.rs), [format and limits](../crates/saves/README.md) | `back_up`, `restore`, `read_receipt`, `BackupLimits` | Publishes a bounded copy and SHA-256 receipt for authored fake saves. Rejects links, invalid or case-colliding names, unsupported entries and limits. Tested pre-publication failures preserve the prior receipt. Restore verifies the generation, requires an empty destination and verifies copied bytes. |
| [Save backup before update](../crates/saves/src/update.rs), [example](../crates/saves/examples/guarded_update.rs), [tests](../crates/saves/tests/update_gate.rs) | `run_after_verified_backup` | Runs a caller-owned update after backup verification and returns its restore root and receipt on success or update failure. Windows tests verify backup rejection, exact recovery after a subsequent backup and successful update. The caller owns retention and serializes changes to each save directory. |
| [Relay decisions](../crates/saves/src/relay_decision.rs) | `decide`, `RelayAction` | Uses fake local, remote and previously agreed revisions. Suggests a direction on first sync with one side present or a one-sided edit. Divergence and loss of agreed data require explicit resolution. Offline defers. Only matching observed revisions advance the baseline. |
| [save-relay launcher contract audit](validation/save-relay-launcher-contract.md) | Pinned save-relay source and authored Windows CLI tests | Records manifest scope, argument and response identity, conflict and offline outcomes, and mobile client gaps. Live integration and owner-device round trips remain open. |
| [Platform helpers](../crates/platform-support/src/lib.rs) | See platform helpers below | Shared helpers for quoting, path selection and platform feasibility. Runtime adapters remain planned. |

### Additional merged inventory

| Location | Entry points | Behavior on the baseline |
| --- | --- | --- |
| [Complete selected ExeFS](../crates/copy/src/nup.rs), [tests](../crates/copy/tests/nup_exefs_verify.rs), [example](../crates/copy/examples/verify_nup_exefs.rs) | `verify_nup_exefs` | One checked TOC/tree; full raw/Zstd NSO SHA/size/checksum/extent validation, byte and actual block budgets, disjoint selected extents; main identity exact, other NSO0 only; NPDM stays unread/unvalidated. No full owner-copy acceptance. |
| [RESTBL contents](../crates/copy/src/nup/resource_table.rs), [NUP entry](../crates/copy/src/nup.rs), [tests](../crates/copy/tests/nup_resource_table_contents.rs) | `verify_resource_table_contents`, `verify_nup_resource_table_contents`, `crc32_ieee` | Bounded header/path CRC-32/name-entry validation and required path presence. Does not read or authenticate the required asset payloads. |
| [Relay lifecycle](../crates/saves/src/session.rs), [tests](../crates/saves/tests/session_lifecycle.rs) | `SaveRelaySession`, `RelayBackend`, `RelaySessionState` | Backup-protected pre-launch and clean-exit/conflict/offline/crash state transitions against supplied backend. State remains in memory; no real relay transport or durable store. |
| [Launcher pages](../crates/contracts/src/launcher_pages.rs), [launch config](../crates/contracts/src/launch_config.rs) | `PageSwitcher`, `RuntimeLaunchConfig` and page models | Pure controller state/effects and typed settings-to-argument model. CLI-style flags do not establish an executable adapter or real game support. |
| [Steam integration](../crates/steam/src/lib.rs), [tests](../crates/steam/tests/steam_integration.rs) | `upsert_shortcut`, `ShortcutsVdf`, `install_artwork` | Bounded VDF parsing/upsert and atomic allowed-artwork writes with authored fake directories; no real Steam account/profile mutation or Game Mode proof. |

Run the frame CLI with `cargo run --locked -- path/to/frame.zs`. Run the workspace build, test, lint and target checks from the root. The standalone probes have separate scripts and requirements. [Local validation guide](validation/local-checks.md).

## Platform helpers

The [Slint controller candidate audit](validation/slint-controller-candidate.md) covers the sibling view models, input source, focus, Back handling and pinned licenses. It records headless Windows evidence and the remaining controller-device checks.

| Location | Entry point | Proven boundary |
| --- | --- | --- |
| [XDG Exec quoting](../crates/platform-support/src/desktop_exec.rs), [example](../crates/platform-support/examples/desktop_entry.rs) | `desktop_exec` | Quotes one absolute executable path for a Desktop Entry. oot-steam now implements bounded VDF/artwork helpers on authored trees; real Steam installation and Game Mode remain open. |
| [Apple compiler floor](../crates/platform-support/src/apple_cpu.rs), [example](../crates/platform-support/examples/apple_cpu.rs) | `audit_m1_macros` | Checks Apple AArch64 compiler macro output against the M1 feature floor. Linking and signing have their own checks. |
| [Mach-O report](../crates/platform-support/src/macos_links.rs), [example](../crates/platform-support/examples/macos_links.rs) | `unexpected_load_names` | Reviews a successful `otool -arch arm64 -L` report for unexpected dependency paths. A valid header-only report is accepted. Actual library resolution is outside this check. |
| [Android build policy](../crates/platform-support/src/android_pack.rs) | `decide_pack_step`, `AndroidPackReadings::decide` | Interprets supplied Android battery and thermal readings and chooses a worker limit or pause. Raw unknown values are handled explicitly. Live collection and scheduling remain open. |
| [Android private build paths](../crates/platform-support/src/android_paths.rs) | `resolve_android_build_root` | Resolves a fixed root with staging and publication siblings under the supplied app no-backup directory. The authored NativeActivity storage probe supplies real Context roots; app-local compiler execution remains open. |

| Location | Entry points | Proven boundary |
| --- | --- | --- |
| [Linux save paths](../crates/platform-support/src/linux_paths.rs) | `resolve_linux_save_root`, `resolve_linux_save_root_from_env` | Validated explicit/environment XDG private save root, no file creation. Distinct from runtime save discovery and real relay. |

The frame walker and selected platform helpers adapt peer code. The [import ledger](../PEERS.md#imported-code) records the original source, version and license. Complete Relink and Longshot trees remain on the import branches. G2 materializes pinned emitter and lifter sources temporarily for authored probes. The [ProjectReLink source ledger](../PEERS.md#projectrelink-recompiler-probe-inputs) records the files and licenses. The [production boundary inventory](validation/projectrelink-production-boundary.md) records the pinned build entry points, applicable upstream checks, notice evidence and host service families. The [benchmark summarizer](../tools/benchmark/summarize_frames.py) reads PresentMon v1 CSV or a selected renderer frame-log window. The [benchmark procedure](validation/base-benchmark.md#windows-desktop-evidence) records Windows results and the remaining SteamOS gate.

## Native SteamOS portability probe

The [scoped public-source patch and authored GDI fixture](../tools/probes/steamos/README.md) for [#150](https://github.com/iannitram/OOT-Universal/issues/150) add explicit math includes and POSIX rectangular region clipping for the selected source pin. The helper verifies four donor hashes and staged patch results before mutation. The fixture checks fill/text pixel clipping, copied region ownership, reset, invalid tagged handles and bounds. The [native build record](validation/steamos-native-build.md) separately records the successful patched compilation, ELF/linkage verification and cleanup. It is validation tooling; production runtime integration and game/device acceptance remain open.

## Hosted verification

The historical run links below establish only their recorded revisions. At the
current audit SHA, five Rust matrix checks succeeded and Windows tests passed
before Clippy failed on cfg-specific unused test imports. See the audit record;
no job was manually started or retried here.


The Rust workflow runs on pull requests and pushes to `main`. The other workflows below filter pull requests and pushes by relevant files. Their linked runs establish the listed checks on their recorded commits.

| Workflow | Probe or entry point | Verified result |
| --- | --- | --- |
| [Rust checks](../.github/workflows/rust.yml) | `cargo fmt`, workspace tests and strict Clippy. Rust target checks. | Linux, Windows and macOS pass. Android ARM64 and iOS device and simulator ARM64 type-check. [Audited merge run](https://github.com/iannitram/OOT-Universal/actions/runs/46544228142) |
| [Windows staged build](../.github/workflows/build-windows-smoke.yml) | [Native smoke](../tools/probes/build/run-windows-smoke.ps1), [package smoke](../tools/probes/build/package-windows-smoke.ps1), [standalone verifier](../tools/probes/build/verify-windows-package.ps1) | Runs Clang builds, publication, keyed verification and cancellation/error regressions. Verifies the exact `probe.exe` and `artifact.manifest` archive, then runs the extracted fixture. [Audited merge run](https://github.com/iannitram/OOT-Universal/actions/runs/46544228135) |
| [Native desktop ABI](../.github/workflows/abi-native.yml) | [C driver and Rust probe](../tools/probes/abi/README.md) | macOS ARM64 and Linux x86-64 run ABI version, scratch, callback and shutdown checks. [Hosted run](https://github.com/iannitram/OOT-Universal/actions/runs/46354160672) |
| [G2 desktop translation](../.github/workflows/g2.yml) | [G2 probe](../tools/probes/g2/README.md) | Hosted Windows x86-64 and macOS ARM64 run authored arithmetic, branch, memory and vector cases from both candidate emitters. Also checks complete authored branch and call functions from both lifters and a freestanding ARM64 object. [Hosted run](https://github.com/iannitram/OOT-Universal/actions/runs/46164154146) |
| [Shared library](../.github/workflows/shared-library.yml) | [Loader and ABI bridge](../tools/probes/shared-library/README.md) | Linux and Windows load a synthetic shared library and call the Rust ABI through a versioned function table. Windows tests a Unicode path and export rejection. With `-Emitter relink`, emitted ADD runs via a Rust callback and STR/LDR round-trip eight little-endian scratch bytes at offset 56. Both reject offset 57. [Hosted run](https://github.com/iannitram/OOT-Universal/actions/runs/46687179624) |
| [Android ABI and APK](../.github/workflows/android-abi.yml) | [NDK ABI link](../tools/probes/android/build-android-arm64.sh), [loader link](../tools/probes/android/build-android-shared-library.sh), [G2 link](../tools/probes/android/build-android-g2.sh), [APK packager](../tools/probes/abi/package_android_apk.sh) | Links ARM64 API 24 ABI, loader and G2 fixtures. Checks architecture, Android linkage and a test-signed NativeActivity APK. [Hosted run](https://github.com/iannitram/OOT-Universal/actions/runs/46511134057) |
| [iOS SDK link](../.github/workflows/ios-abi-link.yml) | [SDK link script](../tools/probes/abi/link_ios.sh) | Links the synthetic ABI driver and both G2 instruction fixtures for separate ARM64 device and simulator platforms. [Hosted run](https://github.com/iannitram/OOT-Universal/actions/runs/46354160628) |
| [iOS Simulator ABI app](../.github/workflows/ios-simulator-app.yml) | [Package](../tools/probes/abi/package_ios_simulator.sh), [run](../tools/probes/abi/run_ios_simulator.py) | Verifies an ad hoc signed app archive, installs it on a fresh ARM64 simulator and reads the exact sandbox result from the driver. [Hosted run](https://github.com/iannitram/OOT-Universal/actions/runs/46354160637) |
| [Software Vulkan](../.github/workflows/vulkan-compute.yml) | [Vulkan probes](../tools/probes/vulkan/README.md), [Android Vulkan link](../tools/probes/android/build-android-vulkan.sh) | Linux Lavapipe verifies compute and offscreen draw readback. Also cross-links both probes for Android ARM64 and runs mocked ADB tests. [Hosted run](https://github.com/iannitram/OOT-Universal/actions/runs/46511134037) |
| [Native Metal](../.github/workflows/metal-compute.yml) | [Metal probe](../tools/probes/metal/README.md) | Links on macOS ARM64 and verifies compute and offscreen draw readback on a hosted Apple Paravirtual device. The harness reports when a Metal device is unavailable. [Hosted run](https://github.com/iannitram/OOT-Universal/actions/runs/46153024992) |

The [Android ABI verifier](../tools/probes/android/run_android_abi.py) targets an explicit ARM64 ADB device and checks a fresh completion marker from the launched NativeActivity process. The [Android Vulkan verifier](../tools/probes/android/run_android_vulkan.py) stages both probes on an explicit target and requires hardware-mode readback. The [Android shared-library runner](../tools/probes/android/run_android_shared_library.py) requires an explicit ARM64 ADB target, stages the NDK-linked fixtures in a fresh directory, and checks exact success and missing-library rejection. The hosted checks exercise the verifier logic with mocks. Actual physical ARM64 synthetic APK execution and shared-library loader execution passed in the resumed evidence below. Adreno readback and app-local compilation remain separate, open checks.

The Windows ZIP, Android APK and iOS Simulator archive are validation artifacts. Each contains only authored fixture outputs and the metadata needed to verify or run them. Owner-device play, signing, update recovery and release auditing remain open.

## Proposed production layout

The following locations are planning sketches and do not exist at the audit SHA. In particular, the save backup and relay decision probes live in [`oot-saves`](../crates/saves/src/lib.rs). The existing launcher models live under [`oot-contracts`](../crates/contracts/src/lib.rs). Production crate boundaries remain subject to ADRs.

| Proposed location | Responsibility | Gate |
| --- | --- | --- |
| `crates/contracts/src/{build,session,error}.rs` | Requests, runtime and session contracts, and typed operational errors. | U02, G3 |
| `third_party/recompiler/` | Pinned ProjectReLink recompiler subset after the dependency and host-interface audit. Preserve licenses, notices and applicable upstream tests. | G1, U04 |
| `crates/runtime/src/{abi,memory,thread,time,fs,input,audio,video}.rs`, `include/oot_runtime.h` | Production Rust host services and public C ABI. Use fixed-width types, version negotiation, bounded buffers and defined ownership. Cover invalid handles, partial startup and shutdown. | G3, U05 |
| `crates/render/src/`, `crates/render-vulkan/src/`, `crates/render-metal/src/` | Shared resource and command semantics. Native Vulkan and Metal presentation, shader and texture translation, capabilities, synchronization and loss recovery. | G4, U06–U07 |
| `crates/saves/src/{manifest,relay,conflict,progress}.rs` | Live adapter and manifests, conflict resolution and actual save progress. | G6, U08 |
| `crates/session/src/{launch,lifecycle,update}.rs` | Own sync-before-play, runtime lifetime, crash recovery and save backup before replacement. | U08–U09, U10–U12 |
| `crates/launcher/src/{app,view_model,controller,settings}.rs`, `ui/` | Continue, Setup, Settings, Saves and About pages. Map controller actions and connect setup and settings to services. | G6, U09 |
| `crates/platform/src/{paths,controller,audio,diagnostics}.rs` | Narrow platform adapters for native input, audio, storage and redacted diagnostics. | U02, U05, U09 |
| `platform/` and production packaging adapters | Build on existing `crates/steam/src/{shortcut,artwork}.rs` helpers; add real application manifests, install/update integration and owner-device proof. | U10–U12 |
| `crates/upscale/src/{fsr,metalfx}.rs` | Native upscaling hooks and capability validation. | U13 |

## Planned end-to-end flow

1. **Import and validate.** Inspect an owner-selected local copy for the exact supported identity. Stage a bounded private snapshot of required assets without changing the source. Issue a production acceptance token only after validating both identity and bytes.
2. **Build and publish.** Check the toolchain and target, recompile locally, link to the selected Rust ABI, verify output metadata and publish atomically. Preserve the last good installation and saves on cancellation or failure.
3. **Prepare play.** Resolve save relay state, pull when appropriate, apply validated settings and controller mappings, then start the runtime. Launch stays gated on accepted input and verified output.
4. **Play.** Generated C calls Rust host services through the C ABI. The Vulkan or Metal backend owns native resources and presentation. Build and renderer cache identity covers the actual source, tool, target, ABI and configuration inputs.
5. **Exit and update.** Flush and snapshot saves, push or record pending sync, and release resources. Back up before updates, handle migration and rollback, and account for mobile suspension separately from a clean exit.

When a PR moves one of these responsibilities into the codebase, update the inventory, the roadmap status and the exact evidence together. Keep synthetic, SDK link, simulator and owner-device checks distinct.


## Physical probes and runtime boundary

| Source/evidence | Proven boundary |
| --- | --- |
| [Linux emitted bridge](../tools/probes/shared-library/run-linux.sh) `--emitter relink` | Pinned authored ADD/STR/LDR calls through Rust function table; temporary outputs only, not U04 SO generation publication. |
| [Android loader](validation/android-loader-device-2026-12-03.md), [NativeActivity](validation/android-nativeactivity-device-2026-12-03.md) | Physical authored ARM64 execution and cleanup, not app-local compilation or owner signing. |
| [Android G2](validation/android-g2-device.md) | Two separately emitted per-instruction fixtures run; resulting binaries identical. Lifted branch/caller/callee remain host checks. |
| [Android Vulkan](validation/android-vulkan-device.md) | Physical Mali compute/offscreen readback and cleanup. Adreno/presentation remain open. |
| [Context storage](validation/android-storage-device.md), [fixture](../tools/probes/android-storage/src/lib.rs) | Real Context roots to Rust settings/build-root helper, physical round-trip/uninstall. Compiler/signing remain open; #156 was closed as delivered during this audit, based on merged #161 and completed records. |
| [Native build](validation/steamos-native-build.md), [#159](https://github.com/iannitram/OOT-Universal/issues/159) | Patched selected-base compilation/linkage and actual Z13 Link-house startup; lighting defect remains unresolved. Serial replay did not remove it; wait-GPU short non-reproduction is not a fix. |

No production `crates/runtime`, Rust render backends, launcher UI or imported
production recompiler subset exists at this audit SHA. [#169](https://github.com/iannitram/OOT-Universal/issues/169)
profiles performance separately from correctness and #109 benchmarking.

## Proposed build PR locations after peer review

Allocated issue locations: #184 cfg-specific build-test imports; #185 requested RomFS
payload streaming in copy; #186 Linux emitted-SO generation staging in build; #187 durable
relay session-state store in saves; #188 Linux synthetic archive package/verifier in
tools/probes/build. All five have final Sol source review but remain unmerged.
Lead owns shared map edits; builders have non-overlapping issue file ownership.

The issue-only branches are stacked on CI correction PR #189, not merged into
main. PR #191 adds `crates/build/src/relink_so.rs`, a native fixture regression
suite and Linux worker mode; PR #190 adds `crates/saves/src/session_store.rs`
and `PersistedSaveRelaySession` with strict state encoding and persistence before
launch outcomes. PR #192 adds `tools/probes/build/package_linux_smoke.py`,
`verify_linux_package.py` and `test_linux_package.py`: physical USTAR validation,
strict manifest/digest checks and no-clobber publication for a locally authored
fixture. The standalone verifier never executes supplied archives.
PR #193 adds `crates/copy/src/nup/romfs_assets.rs`,
`verify_nup_romfs_assets` and dedicated guarded-reader fixtures. It streams
complete requested raw/Zstd records with count/byte/block/window limits,
returning only counts and byte totals; it does not prove NSO build ID or complete
copy acceptance. Final Sol source review passed on all five corrected build PRs;
these APIs remain unmerged proposals with hosted checks assessed separately.
See the audit handoff for exact heads and source-vs-device evidence boundaries.
