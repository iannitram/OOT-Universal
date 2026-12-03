# NUP application and patch title identity

The supported application remains `0400486024DEC000`, update `v131072`, build
`e0f3ccfa`. This change distinguishes that application identity from the
container title ID of its patch. It does not select a new game version.

## Public source evidence

The selected ProjectReLink source is still
`16cba0845075868d211c63674156fa37401d852e` (v0.7.9.2).
Its [NUP parser](https://github.com/pixl27/ProjectReLink/blob/16cba0845075868d211c63674156fa37401d852e/nx2/nup.py)
retains the raw title-table ID and version (`Nup.__init__`, lines 87–91), and
`pick_title` selects the highest version by default (lines 381–386).
Its [builder](https://github.com/pixl27/ProjectReLink/blob/16cba0845075868d211c63674156fa37401d852e/nx2/make_game.py)
separately validates the NSO build ID in `check_supported_build` (lines 386–389).

The exact application/patch relationship is independently documented by
[nxdumptool at 5ca8cd5e](https://github.com/DarkMatterCore/nxdumptool/blob/5ca8cd5e491fb0d7c196b06e7ceeee5c0dcc6a26/include/core/title.h#L200-L213):
`TITLE_PATCH_ID_OFFSET` is `0x800` (line 33),
`titleGetPatchIdByApplicationId` adds that offset, and
`titleCheckIfPatchIdBelongsToApplicationId` tests exact equality.
This is source evidence for the relationship; no donor implementation is copied.

## Selection contract

Accept exactly one title row whose version is `131072` and whose ID is either
the supported canonical application ID or its exact patch ID `0400486024DEC800`.
Return the canonical application ID in `NupUpdate`, retaining the selected
row index and directory references. Both representations together, or duplicate
rows of either representation, are ambiguous and must be rejected. Do not mask
arbitrary IDs or choose the newest arbitrary title. Preserve TOC digest and
bounds checks, read budgets and the independent NSO build gate.

## Acceptance limits

Regression inputs are authored synthetic NUP fixtures. No private copy bytes,
headers, paths, asset names, keys or game-derived test inputs are included.
Passing title selection establishes only the stated metadata decision. Complete
owner-copy acceptance, extraction, game build, SteamOS runtime benchmark,
Android execution, signing and production first boot remain separate gates.

## SteamOS verification — 2026-12-02

SteamOS 3.9.5 x86-64, Rust/Cargo 1.100.0. These checks passed:

```sh
cargo test --locked -p oot-copy --test nup_metadata --test nup_main
cargo build --locked --workspace --all-targets
cargo test --locked --workspace
cargo fmt --all --check
cargo clippy --locked --workspace --all-targets --all-features -- -D warnings
git diff --check
```

The focused suite has 36 tests; new cases cover both exact representations,
complete canonical metadata/index/roots, nearby and foreign patch IDs, wrong
versions, duplicate and mixed-order ambiguity, bounded NSO prefix reads and
patch-form wrong-build rejection. The normal workspace run retains the existing
nine compiler-dependent ignored checks.

Independent Sol review requested additional regression coverage and a source
helper-name correction. Luna addressed those findings; final Sol re-review
approved the finished diff with no findings. Sol independently repeated the
36 focused tests, formatting, strict all-features Clippy for the copy package,
and whitespace checks.

The lead separately ran the read-only `inspect_nup` and `inspect_nup_identity`
examples on owner-selected local input: both passed. Only this pass/fail summary
is recorded; private paths, bytes and raw output remain local. No extraction or
key access occurred. This does not establish complete owner-copy acceptance.
Windows, macOS and iOS jobs were not started or retried. Automatically triggered
hosted checks remain outside device acceptance.
