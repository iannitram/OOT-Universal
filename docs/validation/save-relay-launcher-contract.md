# save-relay launcher contract audit

Audited on Windows against public save-relay revision [`1bb84b888f43c531afe3181b0888098979df71cb`](https://github.com/iannitram/save-relay/tree/1bb84b888f43c531afe3181b0888098979df71cb) (issue #136). The owning plan and inventory are [ROADMAP.md](../../ROADMAP.md) and the [code map](../code-map.md). The audit uses public source and authored test fixtures.

## Selection and license

The pinned package reports version `1.0.0-rc.3` in its Cargo manifest and is MIT-licensed ([manifest](https://github.com/iannitram/save-relay/blob/1bb84b888f43c531afe3181b0888098979df71cb/Cargo.toml), [license](https://github.com/iannitram/save-relay/blob/1bb84b888f43c531afe3181b0888098979df71cb/LICENSE)). The GitHub release tag `v1.0.0-rc.3` resolves to that commit. Its assets include a Windows x86-64 executable, Linux x86-64 static executable, macOS arm64 executable, iOS arm64 archive and `SHA256SUMS`. Distribution and verification of a release binary are separate checks. [Release assets](https://github.com/iannitram/save-relay/releases/tag/v1.0.0-rc.3)

## Manifest and save scope

The manifest is one JSON object per game ([format](https://github.com/iannitram/save-relay/blob/1bb84b888f43c531afe3181b0888098979df71cb/docs/manifest.md), [validator](https://github.com/iannitram/save-relay/blob/1bb84b888f43c531afe3181b0888098979df71cb/src/manifest.rs)). Required fields are `format`, `id`, `name`, `saves`, and a non-empty `include`; `exclude` defaults to empty. `id` is 1–64 lowercase ASCII letters, digits, or hyphens, starts with a letter or digit, and rejects Windows device names. `name` is non-empty. `saves` has at least one platform template unless `saves_from: "launcher"` is present. Only `{home}`, `{data}`, `{config}`, and `{documents}` placeholders are accepted. Patterns are relative, use `/`, and may not start with `/`, contain `\`, or contain a `..` segment.

Format 1 selects files by `include` minus `exclude`. It has an important cross-machine limit: a pull can write a remote file outside the local patterns. A later push refuses to proceed if that revision's file is missing locally. Clients sharing a game should use identical patterns. Format 2 is the opt-in strict form: `format` is serialized as the string `"2"` and `strict_scope` must be `true`; pull, push, status, and restore refuse a remote revision containing an out-of-scope path. Every client must understand format 2 before it is used; older clients reject it. The manifest never names a service or an arbitrary remote root.

The save scanner excludes reserved `.save-relay-*` names. The optional `.save-relay-meta.json` sidecar supplies display metadata and can reference a JPEG or PNG up to 512 KiB for the history card. History prunes ordinary entries on a best-effort basis and protects marked conflict backups, so the history can exceed ten entries.

For a launcher-owned folder, set `saves_from: "launcher"`, use `saves: {}`, and pass `--saves-dir` to commands that operate on the local folder. The override wins over a template. Dedicated slot-aware commands accept `--slot` values 1 through 10. Keep the same slot folder on retries and verify the suffixed identity `<game>-slot-<n>`. History and repair accept the slot and operate without a save-folder argument.

## Desktop CLI contract

The dedicated launcher commands take the positional game ID, with an additional history entry for restore. The local save commands accept `--manifest` and `--saves-dir`. Pull and push accept `--resolve keep-server|keep-local`. In JSON mode these commands emit one envelope with `ok`, `command`, and either `data` or `error`. Status and history have their own result shapes. [CLI](https://github.com/iannitram/save-relay/blob/1bb84b888f43c531afe3181b0888098979df71cb/src/cli.rs) · [API](https://github.com/iannitram/save-relay/blob/1bb84b888f43c531afe3181b0888098979df71cb/src/api.rs)

A sync report carries the effective `data.game` including any slot suffix, an action, revision and side information, optional backup and card fields, counts and a message. Validate the response identity. Conflict and held outcomes are `ok:true` reports with exit codes 3 and 6. Conflict requires explicit resolution and preserves the losing side in history. When another device holds the save, a user can wait or explicitly request `pull --anyway`.

Offline pull can use local saves and offline push defers upload. These are exit 0 reports and do not advance the synced revision. Other exit classes include usage or manifest errors (2), authentication or setup (4), server or state errors (5), and local failures (1). Use the report and exit status together.

The separate `wrap` entry point has its own arguments and exit behavior. It can launch offline and can attempt a push after a nonzero child exit. OOT's proposed launcher runs separate pull and push operations and gates push on a clean exit.

## Client routes and OOT boundary

The desktop route is the CLI binary. The C interface exposes `save_relay_pull`, `save_relay_push`, and `save_relay_status`, returning the same JSON envelope; it takes a manifest JSON string, saves directory and synchronous credential and HTTP callbacks supplied by `SaveRelayHost`. Slot and `--anyway` arguments are available on the applicable CLI route. The Kotlin/JNI and Swift wrappers mirror that C surface ([header](https://github.com/iannitram/save-relay/blob/1bb84b888f43c531afe3181b0888098979df71cb/include/save_relay.h), [Android](https://github.com/iannitram/save-relay/tree/1bb84b888f43c531afe3181b0888098979df71cb/bindings/android), [iOS](https://github.com/iannitram/save-relay/blob/1bb84b888f43c531afe3181b0888098979df71cb/bindings/ios/SaveRelay.swift)).

The pinned source documents Windows x86_64 as an unsigned desktop binary (SmartScreen may warn), with no Windows arm64 build. The iOS archive supplies an arm64 device static library. An iOS Simulator slice, XCFramework and device round trip still need evidence. Android has source bindings and cross-build checks. A published Android `.so` or `.aar` and a device run remain open. Both mobile routes need verified library packaging, host callbacks, lifecycle handling, and owner-device evidence.

## Verification

On Windows, from the pinned public source checkout, the following authored-fixture tests passed:

```text
cargo test --locked --test manifest --test manifest_doc --test manifest_drift --test manifest_saves_from --test cli_parse --test api_contract --test cli_run
```

The run exercised manifest validation and documentation drift, launcher argument parsing, envelope compatibility and fake-backed sync. A live adapter and per-platform OOT save locations remain separate work.
