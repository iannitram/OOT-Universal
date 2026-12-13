# 0003 Launcher toolkit

**Status** Decided by the owner on 2026-12-12. SPEC approval is a separate owner step and remains open.

**Decision** The launcher UI uses Slint 1.18.1, under its GPL-3.0-only option. Controller input uses gilrs 0.11.2. Patterns from the sibling launcher are reused. Its source is not copied.

**Why** The [Slint candidate audit](../validation/slint-controller-candidate.md) records the pinned interfaces. It shows the view models keep Slint types out, the input path is a seven-event wire, and the Windows headless tests passed (21 of 21). The pinned gilrs path covers desktop controllers. The audit lists the Linux/SteamOS gilrs path as shared non-Android code, with build and Game Mode proof still open on the owner handheld.

**Licence** The three pinned Slint crates offer GPL-3.0-only, a royalty-free licence and a software licence. The owner chose the GPL-3.0-only option. gilrs offers Apache-2.0 or MIT. Licence sign-off for the full dependency census is the owner's step after the census (R30) and is not decided here.

**Ruled out** Using the royalty-free Slint option. Copying sibling source instead of reusing its patterns. Choosing a different controller library for this leg.

**Still open** Controller device sessions, hot plug, prompts, and launch and settings delivery are not proven by this ADR. Each platform's evidence is listed in the audit's table.
