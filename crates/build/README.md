# Synthetic staged build probe

This crate is an isolated orchestration probe. It compiles only the bundled `fixtures/synthetic.c`, invokes the configured compiler directly from staging with fixed relative filenames, runs the resulting executable, and requires the exact self-test output before publishing. After the self-test succeeds, staging receives an `artifact.manifest` containing format version 1, fixed fixture ID `oot-build-probe.synthetic-c.v1`, executable byte length, and lowercase SHA-256. The record contains no host paths. `verify_generation` strictly validates the record and executable bytes with a 256-byte metadata cap and a 64 MiB executable hashing cap, returning typed metadata, size, digest, and I/O failures. Temporary work lives in a unique 0700 staging directory on Unix below the output root. Successful output is published with a same-filesystem directory rename to a new generation that later probe runs leave untouched; cancellation is checked before publication, and a failed or cancelled run attempts to remove its staging directory. Use a trusted, private output root and a trusted compiler. The compiler inherits the caller environment and may invoke other tools. The probe coordinates with other probe runs sharing the root, while unrelated writers have unrestricted access there.

`build_synthetic_snapshot(&BuildConfig, &OwnedSyntheticAcceptance, cancelled)` adds a separate synthetic path. It writes the snapshot's already-validated bytes as `fixture/manifest.bin` and `fixture/payload.bin` under the private staging directory, then compiles `fixtures/snapshot.c` with that directory as its current working directory. The C fixture compares every byte against the authored fixture, checks EOF after each expected byte sequence, and emits `synthetic-snapshot-ok` only on success. The two fixture files remain in the published generation for inspection. Its manifest uses fixture ID `oot-build-probe.snapshot-c.v1`; `verify_generation` accepts this ID and the original `oot-build-probe.synthetic-c.v1`. The verifier checks only manifest structure and the executable's size and SHA-256. The compiled snapshot fixture performs the asset readback check before publication.

`compute_cache_key(&CacheKeyInputs)` returns a base-neutral SHA-256 cache key for one synthetic build. It covers the key schema version, the artifact record format version, the fixture ID, every staged fixture file under its fixed relative name with its exact bytes, the target triple, the compiler identity, the fixed `COMPILER_OPTIONS` and an ABI version. `staged_fixture` returns the exact file set the plain and snapshot builds write, and the staged build passes `COMPILER_OPTIONS` itself, so the keyed files and options match what the build stages and passes. The caller supplies the target, compiler identity and ABI version. The encoding is a domain tag followed by u64 little-endian length-prefixed fields, with a count before each list. `CompilerIdentity::from_version_output` keeps only the first line of `--version` output and drops lines such as `InstalledDir:`. A `/` inside a token is allowed, so a Clang repository URL stays in the identity. Recorded fields reject host-path forms: backslashes, leading `/`, `~`, `./` or `../`, drive letters, `file:` URLs, control characters and `..` segments. Identity tokens are also split on `=` and `,`. Options may use only `[A-Za-z0-9._=+,-]`, so `-I/usr` is rejected. The inputs take no compiler path, output root or staging directory. The key is calculated only: no cache lookup or reuse exists yet, and `artifact.manifest` is unchanged.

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
cargo test --locked -p oot-build-probe --test native_failures --test compressed_snapshot -- --ignored
```

The tests check that compiler exit, a staged executable failure, incorrect output, and cancellation during or after compilation, during probe execution, or before publication each preserve the prior generation and remove staging. Windows native tests hold staging files open from descendants during compiler exit and during compiler and probe cancellation. The compressed snapshot native test passes the bounded decoded fixture to the normal staging entry point and runs the published executable. Native Windows coverage verifies the record and rejects altered or truncated metadata and executable files. Tests also check that simultaneous successful builds publish two separate runnable generations to one output root. A native cache key test reads the compiler's `--version` and `-dumpmachine` output and checks that the identity and target hold no part of the compiler path and that the key is stable.

No production game-build CLI is exposed.

The compiler must be a host compiler that accepts the fixed options and produces an executable runnable on the current host. This proves only a local synthetic C build and execution. It does not invoke a real game recompiler, consume an `oot-copy` token, build a game library, establish a selected-base interface, or prove mobile toolchain behavior.
