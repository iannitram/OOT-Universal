# Spec

**1.0 means:** I finish The Legend of Zelda: Ocarina of Time (Switch 2 remake) at 100% completion from my own copy on my SteamOS handheld (ROG Flow Z13), play it on my RTX 3090 Ti Windows PC desktop, my Samsung Galaxy Tab S12 (`SM-X840`, MediaTek/Mali), and my Google Pixel Fold (Tensor/Mali) with a controller, and the same save loads on every one of them through the launcher's built-in `save-relay`. *(Superseded on 2026-12-21: macOS / `M16` / Metal / MetalFX moved off the 1.0 roadmap to Post-1.0; existing macOS code remains in-tree.)*

**Approved by me:** not yet

A project is Spec'd only when the line above has a date and a link. Change a Must or a Won't after approval and the approval line goes back to "not yet" until I approve again.

This draft carries my answers from the interview of 2026-11-21 (listed at the end). The base and GPL-3.0 licence are decided.

## 1.0 in one sentence

See the top of this page. The version is the one both bases already support (see Supported versions).

## Base

ProjectReLink and Longshot support the same game build. The table records their desktop benchmark results. Longshot stays a reference.

Use the [G1 benchmark procedure](docs/validation/base-benchmark.md) to capture comparable results and record the revisions tested.

The owner selected [ProjectReLink v0.7.9.2](docs/adr/0001-select-projectrelink.md) on 2026-12-01. SteamOS handheld validation remains open.

| Check (same scene, same settings, upscaler and frame generation off, 60 FPS cap) | Relink (pixl27/ProjectReLink) | Longshot (Recomper/Longshot) |
|---|---|---|
| Average frame rate, AMD handheld | | |
| Average frame rate, RTX 3090 Ti desktop | 59.994 FPS | 59.999 FPS |
| Crashes or hangs in a 30-minute soak, AMD handheld | | |
| Crashes or hangs in a 30-minute soak, RTX 3090 Ti desktop | No crash or hang | Incomplete. Windows reported low virtual memory during the rerun and the desktop was rebooted. |
| Platforms the base builds for | Windows only (its README) | Windows and Linux, AppImage (its README) |

Facts from the two READMEs: Relink's README reports Steam Deck and SteamOS as untested; Longshot's README lists a SteamOS freeze in Kokiri Forest and the Great Deku Tree with a workaround (issue #817). Both need Vulkan 1.3 with mesh shaders and a CPU with AVX2.

## A copy, built our way

Once the base is approved, this repo becomes a copy (not a GitHub fork, R18) of the chosen base's code, with its licence and credit kept. The base's recompiler is a C++/Python build tool. It stays as it is and turns the game's own code into C on my machine, from my copy of the game. The game's C then calls our Rust runtime through a C ABI. Our launcher and tools are Rust. Release builds hold no game code: each device builds its game library from its own copy.

Our delta is most of the project:

| Delta | Upstream? |
|---|---|
| Our runtime in Rust, replacing the base's C++ runtime (M11) | rewritten, so the base's runtime stops syncing from upstream |
| Our renderer in Rust on each platform's native API: Vulkan on Windows, SteamOS and Android (Metal on macOS deferred to Post-1.0) (M12) | rewritten, so the base's renderer stops syncing from upstream |
| Continue screen launcher, Rust, controller-first (M5) | keep on ours |
| Each device builds its game library from my copy, no build hubs in 1.0 (M6) | keep on ours |
| Android thin installer (`M18`): zero game files in the APK; first start installs into app-private storage with Google Drive, Nextcloud, or Dropbox sync (Mac `M16` deferred to Post-1.0) | our own work |
| Built-in shared saves through `save-relay` (`M2`: Google Drive, Nextcloud, Dropbox; no external `save-relay.exe` required) | keep on ours |
| Steam shortcut and artwork for the handhelds (M14) | keep on ours |
| Correctness fixes (crashes, renderer bugs found on my devices) | bug reports upstream only at my word |

The base's recompiler and its tools keep syncing from upstream. The runtime and renderer do not, once rewritten. Upstream's own tests run unchanged where they still apply.

## Musts

Device checks are `needs-owner-device`: they need my machines and my copy.

| # | Must | Done looks like | Check |
|---|---|---|---|
| M1 | The game is finished at 100% completion on the AMD handheld | All main dungeons are done, Ganon is defeated, the credits roll, and every side quest, collectible and Gold Skulltula is collected, with no crash or hang | a playthrough log (`playthrough.jsonl`) across the whole run; needs-owner-device |
| M2 | One save everywhere | A save made on one device loads on each of the other three 1.0 devices after a restart; the launcher embeds `save-relay` (`e570b46b8facd1b0caed4c88680732a6dee8c99a`, `v1.0.0-rc.5`, MIT — `features = ["http", "keyring"]` on desktop, `features = ["ffi"]` on Android) with no external `save-relay.exe` required, pulls the save before the game starts and pushes it after it quits, syncing only the game's save folder over **Google Drive** (OAuth requires build-time `SAVE_RELAY_GOOGLE_DESKTOP_SECRET`), **Nextcloud**, or **Dropbox** | save-relay manifest & built-in backend tests; the round trip on all four 1.0 devices |
| M3 | Frame rate on the handheld | 60 FPS on the ROG Flow Z13 (SteamOS) at its own screen size; 30 FPS is the fallback and never the normal state | frame stats over a 30-minute soak |
| M4 | Every merge is verified in CI | `cargo test` passes on Linux and Windows for each merge to `main`; the Android target cross-builds; macOS CI remains non-gating (Post-1.0); CI never holds game files, so it builds the runtime and the launcher, never the game library | CI green |
| M5 | A controller-first Continue screen on every device | The launcher shows the latest save, its file name, how far it is, the device it was played on and when, with one button to sync and play; first run is a setup driven by the controller; Settings, Saves and About are one button away | view-model tests with fake saves; on each device |
| M6 | Each device builds from my copy | On first setup each desktop device builds its own game library from my copy of the game; Android uses an ACNH-style thin installer (zero game files in the APK; first start installs into app-private storage with choice to pull and save-sync via Google Drive, Nextcloud, or Dropbox); no device takes a prebuilt library from the repo | core test with a fake copy; one real build per device |
| M7 | Only the supported version runs | My copy is accepted only if it is program `0400486024DEC000`, update `v131072`, build `e0f3ccfa`; any other copy is refused before anything installs, with a plain message | core tests with fake copies |
| M8 | The launcher starts the game with my settings | Resolution, upscaler, frame cap, and my controller mapping & positional button prompts (`Auto` default adapting to connected `Xbox`, `PlayStation`/`PS5`, `Switch`, or `Steam Deck` controllers — converting buttons by physical location, e.g. Xbox `A` = PS Cross `✕` = Switch `B`, with live in-game HUD cross & ocarina hot-swap plus launcher/in-game override) apply from the launcher on every device; the base's extras are present, off by default, and never required | start the game from the launcher; on each device |
| M9 | Known play-breaking bugs are fixed | Each crash or hang that the chosen base lists as open at approval is fixed here or upstream, or ruled not reproducible on my devices, one by one | each issue's own check |
| M10 | No game files, ever | Nothing from my copy, my keys, the compiled game library or game-binary analysis is in the repo, a release, a log, CI or an issue | review of every PR; the release file list |
| M11 | Our code is Rust | The launcher, the tools and the runtime ship as Rust; the base's recompiler stays as it is and emits C that calls the Rust runtime through a C ABI | `git ls-files` of our folders shows no shipped C or Python of ours outside the recompiler; the game boots at each step |
| M12 | A native renderer on each platform | Vulkan on Windows, SteamOS and Android through Rust bindings *(Metal on macOS deferred to Post-1.0)* | the game boots and draws on each 1.0 device |
| M13 | Upscaling on each platform | FSR runs in the Rust renderer on the Vulkan platforms *(MetalFX deferred to Post-1.0)* | a session on each Vulkan device |
| M14 | ON the ROG Flow Z13 (SteamOS), THE LAUNCHER SHALL add itself to Steam with the game's artwork, so handheld Game Mode opens the Continue screen, and THE GAME SHALL play on the built-in controls | Steam's library shows the artwork; an hour from Game Mode with no crash | on the device |
| M15 | ON the RTX 3090 Ti desktop, THE GAME SHALL play from the launcher on Windows with a controller | An hour of play, no crash | on the device |
| M16 | *(Deferred to Post-1.0 on 2026-12-21)* ON my Mac, THE LAUNCHER SHALL build and run the game natively on Apple silicon, with no Rosetta | Existing macOS code stays in-tree for future post-1.0 work; not a 1.0 release gate | deferred (Post-1.0) |
| M18 | ON my Samsung Galaxy Tab S12 (`SM-X840`, MediaTek/Mali) and Google Pixel Fold (Tensor/Mali), THE LAUNCHER SHALL ship as an ACNH-style thin installer (zero game files in the APK; first start installs into app-private storage with choice to pull and save-sync via Google Drive, Nextcloud, or Dropbox) and play with a controller | A session with no crash on each Android device *(Adreno/Turnip helpers remain optional library code)* | on each device |
| M19 | WHEN I update the launcher or the port, THE LAUNCHER SHALL back up my saves first and keep them | Saves intact after an update | core test with a fake build; on one device |

Touch controls are not a Must in 1.0: phones and tablets play with a paired controller.

## Won'ts (1.0)

- Any game data, keys, firmware or the compiled game library in this repo, its releases, CI, logs or issues, ever.
- Game versions other than program `0400486024DEC000`, update `v131072`, build `e0f3ccfa`.
- iOS (iPhone and iPad) builds.
- macOS (`M16`, Metal, MetalFX) in 1.0 — deferred to Post-1.0 on 2026-12-21; existing code stays in-tree.
- Online play, multiplayer and netplay.
- Build hubs, pairing a device to another for its build, or a fleet view: each device builds from my copy.
- Touch controls on phones and tablets.
- Rewriting the base's recompiler in Rust.
- Required mods or cheats. The base's optional extras (randomizer, cheats, save editor and the like) ship as they do upstream, off by default, never required.
- Frame rates above 60 FPS.
- An emulator route.

## Prior art

The upstream and the peer list are in [`PEERS.md`](PEERS.md) at the repo root.

## Problem

I want to play Ocarina of Time on the devices I actually use. The two PC recompilations run on Windows, and Longshot also on Linux; neither has a Mac or Android build. A save made on one machine does not follow me to another. *(My draft from the facts; the reason in my own words is still to come.)*

## Solution

One Rust launcher and runtime on each of my four 1.0 devices across three platforms (Windows PC, SteamOS, Android), opening on a Continue screen, in front of the chosen base's recompiled game. Built-in `save-relay` (Google Drive, Nextcloud, Dropbox) keeps one save across all of them.

## User stories

1. As the owner, I want to pick up any of my devices and continue the same save, so that I never copy saves by hand.
2. As the owner, I want to start the game from Game Mode on my handhelds, so that I never need the desktop.
3. As the owner, I want to play on my Android device with a controller, so that I can play away from home.
4. As the owner, I want one button on any device to put me back where I left Link.
5. As a contributor, I want one language for everything of ours, so that a fix is a fix, and I can read the whole launcher.

## Implementation decisions

- **Base** ProjectReLink at the revision pinned under Base.
- **Rust:** the launcher, the tools and the runtime are Rust, behind a C ABI that the base's recompiler's C calls. The recompiler stays C++/Python.
- **Renderer:** native per platform through Rust bindings: Vulkan on Windows, SteamOS and Android *(Metal on macOS deferred to Post-1.0)*.
- **Upscaler:** FSR written in the Rust renderer on Vulkan platforms *(MetalFX deferred to Post-1.0)*.
- **Frame rate:** 60 FPS target on the handheld; 30 FPS as the fallback.
- **Builds:** each desktop device builds its game library from my copy. Android uses an ACNH-style thin installer (zero game files in the APK; first start installs into app-private storage with choice to pull and save-sync via Google Drive, Nextcloud, or Dropbox). No build hubs, no pairing, no fleet in 1.0.
- **Saves:** built-in `save-relay` (`e570b46b8facd1b0caed4c88680732a6dee8c99a`, `v1.0.0-rc.5`, MIT) compiled directly into the launcher (`features = ["http", "keyring"]` on desktop, `features = ["ffi"]` on Android) with no external `save-relay.exe` required. Supports **Google Drive** (requires build-time `SAVE_RELAY_GOOGLE_DESKTOP_SECRET`), **Nextcloud**, and **Dropbox** (both work out of the box). A format-2 manifest names only the game's save folder on each platform.
- **Shared pieces** from the other -Universal repos, where they exist and their licence allows: save-relay (`iannitram/save-relay`), the launcher modules from `iannitram/totk-universal` (MIT), and `iannitram/FSR-Vulkan` for the FSR path (optional, never required).
- **Extras:** the base's optional extras stay, off by default.
- **Launcher UI toolkit:** to choose in the Roadmap. The sibling repos use Slint.

## Testing decisions

- Core logic (the version gate, copy checks, the build steps, the save manifest and round trip) is tested with fake game folders in `cargo test` on Linux, Windows and macOS.
- Launcher pages are tested through their view models: button presses in, page state out.
- Everything that runs the game on hardware is a device check (`needs-owner-device`).

## Platforms

| | SteamOS | Windows | Android | macOS (Post-1.0) |
|---|---|---|---|---|
| 1.0 device | ROG Flow Z13 (plus handheld Game Mode flow) | RTX 3090 Ti desktop (`x86_64`) | Samsung Galaxy Tab S12 (`SM-X840`, MediaTek/Mali) & Google Pixel Fold (Tensor/Mali), with controller | Deferred to Post-1.0 *(existing code stays in-tree)* |
| Game build | from my copy, on the device | from my copy, on the device | ACNH-style thin installer (`M18`): zero game files in APK; first start installs into app-private storage | Deferred |
| Renderer | Vulkan | Vulkan | Vulkan *(Adreno/Turnip helpers optional)* | Metal (Post-1.0) |
| Upscaler | FSR (Rust renderer) | FSR (Rust renderer) | FSR (Rust renderer) | MetalFX (Post-1.0) |
| Launcher | Rust, controller-first, built-in `save-relay` | Rust, built-in `save-relay` | Rust, thin installer & `save-relay` (`ffi`) | Rust (Post-1.0) |
| Signing | none | none | not decided | Post-1.0 |

## Supported versions

| Version | State |
|---|---|
| Program `0400486024DEC000`, update `v131072`, build `e0f3ccfa` | my copy; the only one in 1.0 (both bases support it) |

## Open for me

The project spec remains open for approval.

## Questions I answered (2026-11-21)

1. **Finish:** 100% completion on the AMD handheld.
2. **Extras:** ported as they ship, off by default.
3. **Online:** no, offline only.
4. **Base:** benchmark both on my devices, decide at approval.
5. **Upscaler:** native Vulkan FSR in the Rust renderer.
6. **Touch:** controller only in 1.0.
7. **Shared pieces:** reuse them from the other -Universal repos where they exist.
8. Earlier rounds: versions Relink's only; all five platforms in 1.0; saves through save-relay; Rust all the way, runtime included; each device builds from my copy; the six device families of the sibling repos; a Rust launcher, controller-first; the base's recompiler stays and its output calls the Rust runtime; native graphics per platform; a free Apple ID with a 7-day re-sign; 60 FPS on the handhelds with a 30 FPS fallback. *(Superseded on 2026-12-17: iOS/iPhone/iPad removed from 1.0 scope. Superseded on 2026-12-21: macOS / `M16` / Metal / MetalFX moved to Post-1.0; 1.0 active targets are Windows RTX 3090 Ti, SteamOS ROG Flow Z13, and Android Galaxy Tab S12 `SM-X840` + Pixel Fold Mali with ACNH-style thin installer and built-in `save-relay`.)*

## Further notes

Android Mali (Galaxy Tab S12 `SM-X840` and Google Pixel Fold) is the active mobile target in 1.0 with no peer build to start from; macOS (`M16`, Metal, MetalFX) remains in-tree for Post-1.0.
