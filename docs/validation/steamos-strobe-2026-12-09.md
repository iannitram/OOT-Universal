# SteamOS strobe comparison tooling — 2026-12-09

Issue #159 has a reported 60-frame default capture with localized luma jumps,
but its host load was about 21 while a build was running. That sample is not a
quiet-host comparison and cannot authorize a default-policy change. The prior
`RX_VK_WAIT_GPU=0` sample had only 24 frames. No new runtime measurement was
made for this change, and the current host load (~3.3) does not meet the
documented `<1.5` gate.

This contribution adds an offline, fail-closed comparator for two Wayland-native
capture summaries. Metadata values, including each raw capture's SHA-256,
`host_load`, warm-cache status, camera and settings, are caller attestations;
the parser does not inspect the raw captures or independently verify those
claims. It requires matching scene, camera, performance profile,
resolution, render scale, frame cap, disabled upscaler/frame generation, warm
caches, at least 60 frames per sample, equal sample lengths, distinct capture
hashes and host load below 1.5 for both runs. It counts adjacent luma jumps
above the issue's existing 1.5 full-frame and 3.0 localized-region thresholds.
These counts describe image summaries only; they do not determine visual
correctness, identify causality, establish policy eligibility or prove a fix.
There is no automatic policy/default change in this contribution.

## Offline comparison

Keep the raw captures and metadata local. Extract one luma average per frame
from the full frame and the same fixed fairy/ambient crop in each Wayland-native
capture, then write CSV files with this exact header and zero-based contiguous
frame numbers:

```csv
frame,time_s,full_yavg,region_yavg
```

Use zero-based contiguous frame numbers and finite monotonically increasing
timestamps starting at 0. A rapid capture is bounded to 0.5–6 seconds total,
with no adjacent-frame gap above 0.5 seconds. The two captures must have the
same number of frames, total spans within 250 ms or 10% of the longer span
(whichever allows more), and corresponding frame timestamps within 250 ms.
Luma averages are expected on the 0–255 scale.

For each run, keep a local JSON metadata file with these fields:

```json
{
  "scene": "stationary-link-house",
  "camera": "describe the fixed camera framing",
  "profile": "performance",
  "resolution": "1280x720-window/2048x1152-output",
  "render_scale": "100%",
  "fps_cap": "60",
  "upscaler": "off",
  "frame_generation": "off",
  "warm_cache": true,
  "capture_backend": "wayland-native",
  "policy": "default",
  "host_load": 0.8,
  "capture_sha256": "64-character SHA-256 of the local raw capture"
}
```

Set `policy` to `wait_gpu_0` for the second run. Do not put raw captures, game
data, private paths or machine identifiers in the repository. Run:

```sh
python3 tools/probes/steamos/compare_wait_gpu_samples.py \
  /private/default.json /private/default.csv \
  /private/wait_gpu_0.json /private/wait_gpu_0.csv
```

The tool reads no more than 32 KiB of metadata and 10 MiB of CSV data (using
bounded reads, not file-size checks), and rejects mismatched metadata,
non-performance profile/settings,
non-Wayland capture, cold-cache attestations, load at or above 1.5, short or
unequal or slowly sampled frame sequences, out-of-envelope timing,
malformed/oversized inputs, invalid values and identical capture hashes.
Passing these checks means only that the supplied
pair is structurally comparable; it does not validate the extraction, verify
the capture hashes against files, measure host load, or establish the claimed
scene/camera/cache/settings. The owner still needs to inspect the paired clips
and confirm the stationary scene, then separately verify rebuilt native output
and its performance. The 30-minute soak and benchmark acceptance tracked by
#109 remain separate.

**Still owed for #159:** quiet-host paired captures (load below 1.5) with warm
caches and matching Link-house scene/settings; owner inspection of Wayland
clips; and a separately measured native rebuild/recheck before any rendering
fix or default-policy change can be claimed. GPU performance and the #109 soak
remain independent gates.

## Renderer-side capture route (screenshots)

The compositor screenshot path produced a black viewport on SteamOS (see
[the 2026-12-10 rendering record](steamos-rendering-2026-12-10.md)), so a
second evidence route reads the renderer's own screenshots. The pinned
renderer's `RX_VK_SHOTS` writes PNG shots, bounded by its SHOT_EVERY,
FROM, TO and GO companion settings (pin `vk_replay.cpp`, around lines 3468
and 3540-3549; read the exact variable names there before a run). `RX_VK_FLASH` makes the renderer log
`vk: flash at present` lines (around line 3715), but it also stops the
every-frame shots: with it set, a normal `vk_` shot is written only every
300th present (the comment at that line says so) and `flash_<present>_{a,b,c}.png`
triplets appear. A flash run therefore cannot supply the contiguous shots the
CSV needs, and the extractor refuses a directory that mixes them
(also `RX_VK_SHOT_MADE`'s `vk_NNNNNN_made.png`).

Procedure, to be run only on the owner's install:

1. Set `RX_VK_SHOTS` to a new private directory. The renderer shoots every
   `RX_VK_SHOT_EVERY`th present (default 300) and also every present in the
   `RX_VK_SHOT_FROM`..`RX_VK_SHOT_TO` window; the window adds shots and never
   stops the periodic ones. So set RX_VK_SHOT_EVERY larger than the last
   present of the run (it is only a number, for example 1000000), and set
   `RX_VK_SHOT_FROM`/`RX_VK_SHOT_TO` to a window of at least 60 presents. The
   directory then holds one contiguous run, extracted with `--shot-every 1`.
   Do not use `RX_VK_SHOT_EVERY=1`: it shoots every present of the whole run
   and exceeds the extractor's 600-file limit. Leaving the default 300 beside a
   window gives a mixed spacing that the extractor refuses. Leave
   `RX_VK_FLASH` and `RX_VK_SHOT_MADE` unset for this run; count flash lines in
   a separate run.
   Pick the fixed crop (`w:h:x:y`)
   over the fairy/ambient region once, and reuse it for both policies.
2. Run each policy (default and `RX_VK_WAIT_GPU=0`) on the same stationary
   scene and camera, under the quiet-host gate, keeping the renderer log.
3. Extract each run (only `vk_<present>.png` files are read; present numbers
   must advance by exactly `--shot-every`, which is 1 for the layout in step 1, otherwise the tool refuses):
   `python3 tools/probes/steamos/extract_shot_luma.py --shots <dir> --crop w:h:x:y --output <run>.csv --shot-every 1 --log <renderer log>`.
   The CSV has the `frame,time_s,full_yavg,region_yavg` header above and
   `ffmpeg` (signalstats YAVG, full range 0-255) must be on the path. The output file is never
   overwritten. `time_s` is labelled from `--shot-every` and the nominal
   `--fps`, so it is a label, not a measurement.
4. `--log` prints the number of `vk: flash at present` lines; for a shot run
   without `RX_VK_FLASH` it is expected to be 0. Flash counts come from a
   separate `RX_VK_FLASH=1` run whose directory is not passed to the extractor.

Caveats. The header comment at pin `vk_replay.cpp:11` describes shots under
`HOS_HEADLESS`, while the gate near line 3543 looks unconditional, so shots
with a live window are unproven until a run shows them. A shot run perturbs
timing, so it never counts for FPS or performance. The comparator accepts only
`capture_backend` `wayland-native`; whether renderer shots are acceptable
evidence is owner ruling R20 and is not decided here, so the comparator is
unchanged and these CSVs are not yet comparator input.

## Tool validation

The comparator's regression suite exercises successful paired summaries,
real full-frame and crop luma jumps at and above both strict thresholds,
60-frame slow-cadence refusal, mismatched pair timing, malformed and
non-finite inputs, strict numeric host-load typing, byte limits, and CLI
refusal without a success summary. On the follow-up revision, the 21 Python
tests, Ruff, `cargo fmt --all --check`,
`cargo test --locked --workspace --all-features`,
`cargo clippy --locked --workspace --all-features --all-targets -- -D warnings`,
and `git diff --check` passed.

For the initial PR revision only, the builder also ran host Rust cross-compiles
for `aarch64-linux-android`, `aarch64-apple-ios`, and
`aarch64-apple-ios-sim`. Those checks compile Rust targets on the Linux host;
they are not native Apple jobs or device checks. They were not repeated for
this Python-only follow-up.

## Change boundary

No renderer policy, Vulkan source, game runtime, device state, installed output,
or private capture was changed. The wait-policy patch remains unapplied until a
quiet-host paired comparison meets the documented gate. A later default change
must remain limited to the wait policy for RADV integrated GPUs; do not edit
`amd_igpu()`, ASTC decode or GPU unswizzle as part of it.
