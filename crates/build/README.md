# Synthetic staged build probe

This crate is an isolated orchestration probe. It compiles only the bundled `fixtures/synthetic.c`, invokes the configured compiler directly from staging with fixed relative filenames, runs the resulting executable, and requires the exact self-test output before publishing. After the self-test succeeds, staging receives an `artifact.manifest` containing format version 1, fixed fixture ID `oot-build-probe.synthetic-c.v1`, executable byte length, and lowercase SHA-256. The record contains no host paths. `verify_generation` strictly validates the record and executable bytes with a 256-byte metadata cap and a 64 MiB executable hashing cap, returning typed metadata, size, digest, and I/O failures. Temporary work lives in a unique 0700 staging directory on Unix below the output root. Successful output is published with a same-filesystem directory rename to a new generation that later probe runs leave untouched; cancellation is checked before publication, and a failed or cancelled run attempts to remove its staging directory. Use a trusted, private output root and a trusted compiler. The compiler inherits the caller environment and may invoke other tools. The probe coordinates with other probe runs sharing the root, while unrelated writers have unrestricted access there.

`build_synthetic_snapshot(&BuildConfig, &OwnedSyntheticAcceptance, cancelled)` adds a separate synthetic path. It writes the snapshot's already-validated bytes as `fixture/manifest.bin` and `fixture/payload.bin` under the private staging directory, then compiles `fixtures/snapshot.c` with that directory as its current working directory. The C fixture compares every byte against the authored fixture, checks EOF after each expected byte sequence, and emits `synthetic-snapshot-ok` only on success. The two fixture files remain in the published generation for inspection. Its manifest uses fixture ID `oot-build-probe.snapshot-c.v1`; `verify_generation` accepts this ID and the original `oot-build-probe.synthetic-c.v1`. The verifier checks only manifest structure and the executable's size and SHA-256. The compiled snapshot fixture performs the asset readback check before publication.

`compute_cache_key(&CacheKeyInputs)` returns a base-neutral SHA-256 cache key for one synthetic build. It covers the key schema version, the artifact record format version, the fixture ID, every staged fixture file under its fixed relative name with its exact bytes, the target triple, the compiler identity, the fixed `COMPILER_OPTIONS` and an ABI version. `staged_fixture` returns the exact file set the plain and snapshot builds write, and the staged build passes `COMPILER_OPTIONS` itself. `build_synthetic_keyed` and `build_synthetic_snapshot_keyed` opt into a separate bounded `artifact.key` receipt; the v1 `artifact.manifest` stays unchanged. `verify_keyed_generation` uses the same artifact checks as `verify_generation` and requires a strict receipt with the expected key and SHA-256 of the exact manifest bytes. The receipt and manifest are published together by the existing staging-directory rename. An absent, malformed or mismatched receipt, a different key, a mixed receipt/manifest, or a damaged executable fails verification. The verifier takes a caller-selected generation path.

The caller supplies target, compiler identity and ABI version. These facts are assertions about the trusted compiler/configuration: the build does not attest them or force the compiler target, and the compiler inherits the caller environment and may invoke other tools. Verification assumes a trusted immutable private generation without concurrent writers. The receipt detects accidental artifact/receipt mixing; it is not an authenticity mechanism for untrusted directories and cannot bind ambient compiler environment. Callers must ensure the compiler and its effective configuration match the facts they pass. The key encoding is a domain tag followed by u64 little-endian length-prefixed fields, with a count before each list. `CompilerIdentity::from_version_output` keeps only the first line of `--version` output and drops lines such as `InstalledDir:`. A `/` inside a token is allowed, so a Clang repository URL stays in the identity. Recorded fields reject host-path forms: backslashes, leading `/`, `~`, `./` or `../`, drive letters, `file:` URLs, control characters and `..` segments. Identity tokens are also split on `=` and `,`. Options may use only `[A-Za-z0-9._=+,-]`, so `-I/usr` is rejected.

`lookup_verified_generation` is a read-only lookup in that trusted private root. It considers only direct regular `generation-*` directories, ignores staging and other entries, sorts names lexicographically, and returns the first candidate that passes `verify_keyed_generation` for the expected key. Missing roots, nonmatching generations, and corrupt generations are misses. The lookup caps the scan at 1,024 directory entries and 128 eligible generation directories. The native keyed-generation check exercises lookup using compiled authored fixtures. It does not publish, execute, remove, or evict generations, and callers must not modify the root concurrently.

Cancellation is checked before staging, while the compiler or synthetic executable runs, after each child exits, and before publication. On Windows, each compiler and probe runs inside a Job Object. The build drains the job after direct-child exit or cancellation before it inspects output or removes staging. Other hosts stop and reap the direct child. Compiler diagnostics and probe output are captured in temporary staging files to avoid pipe backpressure.

Run the isolated crate checks from the repository root:

```sh
cargo fmt --manifest-path crates/build/Cargo.toml -- --check
cargo test --manifest-path crates/build/Cargo.toml
cargo clippy --manifest-path crates/build/Cargo.toml --all-targets -- -D warnings
```

Run an actual host compiler smoke build (Linux example, using an explicit compiler path):

```sh
cargo run --manifest-path crates/build/Cargo.toml --example smoke -- /usr/bin/cc /tmp/oot-synthetic-output
```

The hosted Windows job runs the same smoke example with Clang and an output path containing spaces, then runs the published executable. From the repository root, run `./tools/probes/build/run-windows-smoke.ps1` in PowerShell to reproduce it.

The Windows packaging smoke runs `./tools/probes/build/package-windows-smoke.ps1 [-OutputPath <zip-path>]`. It calls the crate verifier, runs the verified executable, and creates a fresh private package stage for `artifact.manifest` and `probe.exe`. It deliberately injects an unexpected compiler-source extra and requires the stage check to reject it. Before any extraction, `verify-windows-package.ps1 -ArchivePath <zip-path>` independently checks the supplied synthetic-format ZIP against the exact two-entry allowlist, rejects duplicate, extra, missing, traversal, oversized, corrupt, and bad-manifest/byte cases, extracts only into a private temporary directory, and calls the crate verifier without executing the supplied executable. The packaging smoke then extracts the known locally built archive, verifies those files again, and runs that locally built fixture. After those checks pass, it publishes the ZIP at the output path without replacing an existing file. Without an output path, it leaves a uniquely named ZIP in the system temporary directory. Hosted CI uploads the ZIP as a short-lived synthetic validation artifact.

The job also runs native regression tests that require a compiler, including building a staged snapshot from framed assets. To run these tests, set `OOT_BUILD_TEST_COMPILER` to the absolute path of a compatible host compiler and run:

```sh
cargo test --locked -p oot-build-probe --test native_failures --test compressed_snapshot --test setup -- --ignored
```

The tests check that compiler exit, a staged executable failure, incorrect output, and cancellation during or after compilation, during probe execution, or before publication each preserve the prior generation and remove staging. Windows native tests hold staging files open from descendants during compiler exit and during compiler and probe cancellation. The compressed snapshot native test passes the bounded decoded fixture to the normal staging entry point and runs the published executable. Native Windows coverage verifies the record and rejects altered or truncated metadata and executable files. Tests also check that simultaneous successful builds publish two separate runnable generations to one output root. A native cache key test reads the compiler's `--version` and `-dumpmachine` output and checks that the identity and target hold no part of the compiler path and that the key is stable.

Use the setup example with an authored fixture directory, an absolute host compiler path and a private output directory. The fixture directory contains `fixture/manifest.bin` with the exact bytes `oot-synthetic-fixture-v1\n` and `fixture/payload.bin` with bytes `4f 4f 54 00 01 7f 80 ff`.

```text
cargo run --locked -p oot-build-probe --example setup -- 0400486024DEC000 v131072 e0f3ccfa <fixture-directory> <absolute-compiler-path> <output-directory>
```

The example reports the transition to the synthetic build and the final state. The runner API also supports cancellation and explicit retry with a new attempt.


On Windows, `build_relink_dll` and the `relink_dll` example run the pinned
ProjectReLink synthetic DLL probe through the crate's existing private staging
and same-volume generation publication path. The PowerShell worker writes only
inside that staging directory; Rust checks an exact two-file allowlist and a
separate bounded DLL SHA-256 manifest (`artifact_id`, `dll_size`) before
publication. DLL records use `oot-build-probe.relink-dll.v1` and a separate
`DllArtifactRecord`, leaving the executable manifest format unchanged. The worker
process and descendants are contained by the same Windows
Job Object cancellation path as compiler and executable work. Run from the
repository root:

```powershell
cargo +1.100.0 run --locked -p oot-build-probe --example relink_dll -- <absolute-clang.exe> <absolute-repository-root> <output-root>
```

The compiler must be a host compiler that accepts the fixed options and produces an executable runnable on the current host. This proves only a local synthetic C build and execution. It does not invoke a real game recompiler, consume an `oot-copy` token, build a game library, establish a selected-base interface, or prove mobile toolchain behavior.

On Linux x86-64, `build_relink_so` and the `relink_so` example run the same
pinned emitted ProjectReLink ADD/STR/LDR bridge through U04 staging. The worker
keeps its Cargo home and Rust target, generated emitter source and temporary
files in a scratch directory under its owned stage. Cancellation removes that
stage after the worker process group has drained. The builder never sweeps
other `staging-*` directories in a shared output root. The worker publishes
only `oot-bridge.so` and a separate bounded SHA-256 manifest; Rust
rejects symlinks, extra entries, malformed metadata, size and digest changes
before atomically renaming the same-filesystem generation. Bash, Python, Clang
and their ordinary descendants share a dedicated Linux process group, which
the builder kills and drains before staging cleanup on cancellation or worker
exit. This containment covers descendants that remain in the worker's process
group and assumes the explicitly supplied compiler is trusted. A 120-second
worker deadline bounds runs without a cancellation signal; stdout and stderr are
drained concurrently while retaining at most 64 KiB each. The verifier
checks the complete bounded 64-bit little-endian x86-64 ELF header and program
header table, validates program segment file extents, requires `PT_LOAD` and
`PT_DYNAMIC`, rejects `PT_INTERP`, and does not execute the file. If
process-group drain cannot be confirmed, the
builder reports that failure and leaves its owned stage in place. Run with
Rust 1.100.0 and a trusted absolute Clang path:

```sh
cargo +1.100.0 run --locked -p oot-build-probe --example relink_so -- /absolute/path/to/clang /absolute/repository/root /absolute/output/root
```

The compiler must have a matching `clang++` beside it. The explicit native
acceptance check is
`OOT_BUILD_TEST_COMPILER=/absolute/path/to/clang cargo +1.100.0 test --locked -p oot-build-probe --test relink_so -- --ignored --nocapture`.
It requires the pinned import Git objects and exercises emission, verification,
truncated/rehashed ELF and PIE rejection, tampering, worker failure, cancellation
during real scratch allocation, descendant termination, foreign-stage
preservation, cleanup and last-good preservation. The regular workspace tests
also exercise a stalled worker deadline and bounded diagnostic retention. This
remains a synthetic local library build, not a production game build.

## Linux toolchain preflight

`toolchain::probe_toolchain(&ToolchainSpec)` checks an explicit toolchain root before any staging starts and returns a `ToolchainReport` or a `ToolchainFailure` listing every `ToolchainProblem` found (never just the first). Tools are found only in `search_dirs`, never through the ambient `PATH`, and run with a cleared environment, a deadline and a 64 KiB output cap. Checks: `clang`, `clang++` and `ld.lld` report one LLVM major, at least the ruled 22; `python3` is version 3 and imports `capstone`, `lz4`, `numpy` and `zstandard` (`unicorn` is named by the pinned README, but at the pinned commit only the `test_insn`, `test_leaf` and `test_dll` scripts import it and the build scripts do not, so it is only reported); SDL2 and the four FFmpeg libraries resolve through `pkg-config` (with `PKG_CONFIG_LIBDIR` set to the named directories when any are given, so host `.pc` files cannot answer), or an explicit FFmpeg prefix with `include` and `lib`; Vulkan-Headers, SPIRV-Headers and VMA headers exist under `RX_CPM`; the CPU lists `avx2`; and about 60 GB is free (`df -Pk`). The report holds a `CompilerIdentity` (first `--version` line only) and a `TargetTriple` (`-dumpmachine`) for the cache key. A tool or pkg-config directory that cannot be put into a path list (for example a name holding `:`) is a `SearchPathInvalid` problem. Problems and errors never echo a host path.

`ToolchainSpec::flatpak_user_dirs` gives the tool directories of the user Flatpak `org.freedesktop.Sdk` and its `llvm22` extension. Provisional, unverified on a device: the on-disk layout, the `RX_CPM` file layout (found by header-file suffix, bounded walk, no symlinks) and whether host-run SDK tools resolve their libraries outside the sandbox. Tests use fake shell scripts and a fake directory tree only.

## Game-free renderer build

`build_relink_renderer(&RendererBuildSpec, output_root, cancelled)` builds the pinned ProjectReLink `relink_vk.so` with no game input: `RX_VK_ONLY=1 RX_RELEASE=1 python -I -u nx2/build.py --standalone --jobs N` in the staged, patched source (see `relink_source`). The worker runs through the contained runner with a cleared environment (`PATH`, `HOME`, `TMPDIR`, `LANG`, `RX_*`, `OOT_WORK`, `RELINK_VERSION`, and `PKG_CONFIG_*` when named). `RendererSandbox::Flatpak` starts it as `flatpak run --devel --unshare=network --nofilesystem=host --nofilesystem=home` of the user SDK, granting only the scratch directory and read-only source, `RX_CPM` and named directories; `RendererSandbox::Direct` is for tests or a caller already inside the SDK. The output must be an ELF64 x86-64 `ET_DYN` whose `DT_NEEDED` sonames are all in an allowlist (default: glibc); it is published as a generation holding only `relink_vk.so` and `artifact.manifest` (size, SHA-256, needed list). `verify_relink_renderer_generation` re-checks it. `RX_CPM` is laid out by `tools/probes/steamos/prepare_cpm.sh <abs dest>`, which fetches Vulkan-Headers v1.4.345, SPIRV-Headers vulkan-sdk-1.4.341.0 and VMA v3.3.0 by SHA and refuses any other commit; run it on the host, it needs the network.

Default tests use a fake worker and authored ELF files. The real compile is `cargo test --locked -p oot-build-probe --test relink_renderer -- --ignored` with `OOT_RENDERER_SOURCE`, `OOT_RENDERER_CPM`, `OOT_RENDERER_PYTHON` (and optionally `OOT_RENDERER_VENV`, `OOT_RENDERER_FLATPAK`, `OOT_RENDERER_TOOL_PATH`) set. Do not run it during device measurements. Provisional: the allowlist, the Flatpak argument list and a clean-tree run are not yet shown on a device.
