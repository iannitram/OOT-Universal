# SteamOS rendering check — 2026-12-10

## Outcome

Issue #159 remains unresolved. This lane did not establish a valid matched
rendering sample, identify a cause, change renderer policy, or verify a fix.
The issue was closed on December 9 even though its latest comment said quiet
captures, visual inspection and any justified fix were still owed. It has been
reopened for this follow-up.

## Provenance and runtime boundary

The retained provenance record was checked before using the retained native
output: its public source tree matches ProjectReLink
`16cba0845075868d211c63674156fa37401d852e` plus the reviewed #151 portability
patch. The bounded retained wrapper used an isolated test user, kept the
original install read-only, unshared the network, and recorded the
`performance` platform profile. No owner save was read or changed. No source
build, test, extraction, or install mutation was performed in this lane.

## Attempts and blocker

- The retained handoff said runtime and Mesa shader caches had been cleared.
  A single bounded 300-second run was used to warm them; it ended at its
  expected timeout. The retained runtime and Mesa cache outputs together were
  about 6.8 GB afterward.
- One default-policy runtime attempt followed and was interrupted before the
  retained wrapper could finish or write its result record. The final retained
  frame-timing CSV has 8,040 data rows; its present-clock column runs from
  `0.0000` to `136.0465` seconds. That clock measures logged presents, not
  wall-clock runtime. Actual wall-clock elapsed time was not recorded because
  the wrapper was interrupted before writing its result record. The CSV is not
  an image sample. The scene and camera were not verified, so this is not a
  completed measurement.
- During the active runtime, observed one-minute host load values ranged from
  1.13 to 2.27, repeatedly exceeding the comparator's strict `<1.5` gate.
- A compositor screenshot through Spectacle captured the active game window,
  but its rendered viewport was black. A later active-window capture selected
  the wrong window and was discarded. A bounded Spectacle recording attempt
  initialized its encoder but produced no video file before timeout. No
  ScreenCast selection or valid Wayland-native video stream was established.
- No `RX_VK_WAIT_GPU=0` capture was attempted. The retained 24-frame result
  remains too short to qualify. The existing
  `compare_wait_gpu_samples.py` comparator was not run because no compliant
  image summaries or matched pair existed.

The host was idle below the load gate after the runtime stopped, but that does
not repair the missing in-scene video capture. No renderer patch is justified
by this run. In particular, it provides no basis to widen `amd_igpu()`, alter
ASTC or unswizzle behavior, or claim correct rendering.

## Still owed

- Establish a supported Wayland-native compositor recording path and confirm
  the resulting stream shows the intended runtime window rather than a black
  frame or another window.
- With warmed caches, the performance profile, identical stationary scene and
  camera, and load below 1.5 at capture time, collect at least 60 rapid frames
  each for default and `RX_VK_WAIT_GPU=0`.
- Keep raw captures, per-frame summaries, logs and local metadata private;
  run the existing comparator on the matched pair.
- If the `WAIT_GPU=0` sample still drops out, investigate
  `RX_VK_FAST_SYNC=0` as a separate diagnostic. If evidence supports a narrow
  wait-policy change, obtain explicit file ownership before implementing it,
  add an authored regression, build the native output, and recheck the same
  scene visually.
- Complete owner visual confirmation and the separate performance and #109
  soak gates. No runtime acceptance is claimed here.
