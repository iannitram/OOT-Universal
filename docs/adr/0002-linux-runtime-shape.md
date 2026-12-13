# 0002 Linux runtime shape

**Status** Decided by the owner on 2026-12-12. SPEC approval is a separate owner step and remains open. Production work for the Linux/SteamOS leg may proceed while SPEC.md is unapproved.

**Decision** The Linux/SteamOS leg ships the pinned ProjectReLink C/C++ host runtime and the gpu/vk renderer behind OOT Universal's Rust launcher, build, save and Steam code. The Rust code owns the user-facing surface and the lifecycle. The base runtime does the game execution.

**Deferred for this leg** U05, U06 and SPEC M11, M12 and M13 are deferred. They are not blockers for this leg.

**Source** The base is fetched by SHA at build time into private staging. The pin is `16cba0845075868d211c63674156fa37401d852e` (ProjectReLink v0.7.9.2, see [0001](0001-select-projectrelink.md)). Changes to the base are an ordered series of patches, each verified by hash before it is applied. The first patch is the four-file portability patch. Later patches are added only for justified #159 fixes. The pin SHA, the patch series and the recipe together are the corresponding source. The source tree is not vendored into this repository.

**Why** The owner ruled on this runtime shape on 2026-12-12. The runtime is the base that [0001](0001-select-projectrelink.md) selected and benchmarked ([base benchmark](../validation/base-benchmark.md)). Keeping the launcher, build, save and Steam code in Rust keeps those parts separate from the base. Fetching by SHA with hash-verified patches keeps the corresponding source reproducible without copying the tree.

**Ruled out** Vendoring the base tree into this repository. Moving the base runtime or renderer into Rust for this leg. Changing the base pin for this leg.

**Consequences** U05 and U06 and SPEC M11, M12 and M13 wait for a later decision and are not required for the Linux/SteamOS leg. Each patch in the series needs its own hash entry. Recipe and patch changes update the corresponding-source record together.
