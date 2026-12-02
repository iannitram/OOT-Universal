# Slint controller and focus candidate audit

Windows source audit for G6 and U09 on 2026-12-01. Toolkit selection and source reuse remain separate decisions.

## Source and scope

The authoritative public sibling is `iannitram/totk-universal` `main` at
`62aa12dc499d6a1a58cbcbf745d6617b6db7ccdc`, verified with:

```text
git ls-remote https://github.com/iannitram/totk-universal.git refs/heads/main
62aa12dc499d6a1a58cbcbf745d6617b6db7ccdc  refs/heads/main
```

The audit used a detached clone at the verified pin. The sibling `app/` crate
contains plain Rust view models, a Slint UI and an input adapter. Its workspace
manifest and license identify the repository as MIT. Retain the MIT notice
and attribution in any reused source.

## Boundary observed at the pinned revision

`app/src/vm/` contains one stateful Rust type per page (`ContinueVm`,
`FirstRunVm`, `SavesVm`, `SettingsVm`, `FleetVm`, `AboutVm`). `app/src/vm/mod.rs`
explicitly keeps the view models free of Slint types. `app/src/lib.rs` owns the
`ViewModels` collection, dispatches one `Nav` event to the current page, and
copies view-model state into generated Slint properties/models. The `.slint` files draw those values and emit the integer `nav` callback. The pinned bindings project Saves, Settings and About. Continue, First Run and Fleet have empty navigation handlers.

The input wire is seven events (`Up`, `Down`, `Left`, `Right`, `Confirm`, `Back`, `Menu`) with codes 0 through 6. Unknown callback codes are ignored. A Slint `FocusScope` handles keyboard navigation through the same callback. On desktop,
`gilrs` polls every 16 ms and maps D-pad to directions, South to Confirm, East
to Back and Start to Menu. Other buttons are ignored. On Android the pinned code's `poll_gamepad` is a no-op. The sibling ADR describes an Android key-event bridge that still needs implementation and device proof at this pin. The sibling architecture assigns iOS to a separate port app.

Saves handles Back by cancelling a pending restore. A global Back action
remains open. A Slint headless test wires `MainWindow` to the view models,
invokes Down and checks the projected About focus. Another checks the About
version. Physical controller input and game launch require separate tests.

## Windows validation

On Windows, from the detached clone at the verified pin, I ran:

```text
cargo test -p totk-app --locked
```

On Windows x86-64 all 21 authored tests passed. The pinned lockfile resolves
Slint, slint-build and i-slint-backend-testing at 1.18.1, with gilrs at 0.11.2.
These are Windows host results.

## License and attribution

The three pinned Slint crates offer GPL-3.0-only,
LicenseRef-Slint-Royalty-free-2.0, or LicenseRef-Slint-Software-3.0. The
sibling's ADR 0004 records its royalty-free choice, and the pinned About view
renders `AboutSlint`. The pinned gilrs crate offers Apache-2.0 or MIT.
OOT must review its own dependency terms and transitive licenses before
adoption. [Sibling ADR 0004](https://github.com/iannitram/totk-universal/blob/62aa12dc499d6a1a58cbcbf745d6617b6db7ccdc/docs/adr/0004-launcher-all-rust-slint.md)

## Platform evidence and remaining gates

| Target | Evidence in the pinned source | Still required for OOT Universal |
| --- | --- | --- |
| Windows | `gilrs` desktop polling and authored mapping/VM tests; Slint headless binding test | Real Xbox/PlayStation/Switch/generic controller session, hot plug, prompts and launch/settings delivery |
| SteamOS/Linux | Shared non-Android `gilrs` path in source | Build and Game Mode test on the owner handheld; controller/audio, focus, package and save-safe launch |
| macOS | Shared non-Android `gilrs` path in source | Apple controller API behavior, hot plug, packaging and native lifecycle on Apple hardware |
| iOS/iPadOS | No adapter in this crate; sibling architecture assigns iOS to the port app | Physical controller mapping, lifecycle, signing and re-sign on the device |
| Android | `poll_gamepad` is explicitly a no-op; no Android key-event bridge is present here | Android input-event adapter, controller mapping and device session; Slint backend/package and lifecycle checks |

## Pinned source links

- [`app/src/lib.rs`](https://github.com/iannitram/totk-universal/blob/62aa12dc499d6a1a58cbcbf745d6617b6db7ccdc/app/src/lib.rs)
- [`app/src/input.rs`](https://github.com/iannitram/totk-universal/blob/62aa12dc499d6a1a58cbcbf745d6617b6db7ccdc/app/src/input.rs)
- [`app/src/vm/`](https://github.com/iannitram/totk-universal/tree/62aa12dc499d6a1a58cbcbf745d6617b6db7ccdc/app/src/vm)
- [`app/Cargo.toml`](https://github.com/iannitram/totk-universal/blob/62aa12dc499d6a1a58cbcbf745d6617b6db7ccdc/app/Cargo.toml)
- [`Cargo.toml`](https://github.com/iannitram/totk-universal/blob/62aa12dc499d6a1a58cbcbf745d6617b6db7ccdc/Cargo.toml)
- [`LICENSE`](https://github.com/iannitram/totk-universal/blob/62aa12dc499d6a1a58cbcbf745d6617b6db7ccdc/LICENSE)
