# G1 base benchmark

Use the [supported game build](../../SPEC.md#supported-versions) on the RTX 3090 Ti desktop and AMD handheld. The [benchmark table](../../SPEC.md#base) records average FPS and 30-minute soak outcomes for both candidates on both devices.

## Candidate source

| Candidate | Imported revision | Recompiler entry points | License evidence |
|---|---|---|---|
| ProjectReLink | `16cba0845075868d211c63674156fa37401d852e` | `nx2/build.py`, `nx2/lift.py`, `third_party/a64-kit/` | `LICENSE`, `NOTICE.md`, dependency notices in the import |
| Longshot | `fa2cc03aa5c2369dea53856d4b11bdb9d0299b3b` | `nx2/build.py`, `nx2/lift.py`, `third_party/a64-kit/` | `LICENSE` and dependency notices in the import |

Keep each install, cache, and test save separate. Disable automatic updates for the benchmark and record the executable's source revision alongside its results. If a runnable build comes from a different revision, record the actual revision and verify its source before comparing results. See [PEERS.md](../../PEERS.md#base-selection) for the lineage and the base decision.

Fetch the imported revisions and verify both candidate emitters using the [G2 probe](../../tools/probes/g2/README.md). On Windows x86-64 with Clang 23.1.5 and Python 3.12.10, both imports passed the synthetic branch, direct and indirect call, memory and vector checks and compiled the synthetic AArch64 object.

## Matched runs

1. Record the OS, GPU and driver, display refresh rate, render and output resolutions, and power profile on each device. Compare candidates at the same settings on that device. Use native render resolution, a 60 FPS cap, and disable upscaling and frame generation in both the application and driver.
2. Start both candidates from equivalent test saves in the same scene. Use the same movement and camera sequence and warm up both shader caches before timing. Repeat the route and alternate candidate order to check repeatability. Keep the capture in gameplay with the same window and display mode throughout.
3. On Windows, capture the game process after warm-up with the [PresentMon Console Application](https://github.com/GameTechDev/PresentMon/blob/main/README-ConsoleApplication.md). Use the same PresentMon version and capture duration for both candidates. The example uses a 60-second FPS sample and separate 30-minute soak.

   ```powershell
   & $presentMon --process_id $gamePid --v1_metrics --timed 60 --terminate_after_timed --output_file $capturePath
   python tools/benchmark/summarize_frames.py --expected-duration-seconds 60 $capturePath
   ```

   The summary divides the count of intervals by their elapsed time and reports the 99th percentile and longest frame times. It uses application present intervals and rejects mixed processes or swap chains. For a timed run, pass `--expected-duration-seconds 60`; the command permits at most 0.5 seconds of endpoint sampling loss and refuses shorter captures. Renderer-log mode also requires a record at or beyond the stop bound. It checks the producer's `time_s` and `frametime_ms` agree within their output precision. Missing stop coverage or a shorter span is incomplete. Repeat interrupted captures. If the handheld runs another OS, establish one capture method for both candidates on that device and record the metric and tool version. If either candidate cannot run there, record the startup outcome and leave its FPS cell empty.

   When PresentMon cannot capture presents, both benchmarked revisions also support the Vulkan renderer's `RX_VK_FRAME_LOG` CSV. Set that environment variable to a different local file for each session, and use the same capture method for both candidates. Use timestamps relative to each log's first present to select an equal-length interval after warm-up. For example:

   ```powershell
   python tools/benchmark/summarize_frames.py --renderer-log --start-seconds 90 --stop-seconds 150 --expected-duration-seconds 60 --duration-tolerance-seconds 0.5 $capturePath
   ```

   The renderer measures when the application presents a frame. Keep frame generation and pacing off and check the observed span against the window before comparing results.
4. Observe a separate 30-minute gameplay soak per candidate and device. Record the elapsed time and any crash or hang. Leave raw captures, test saves, and build outputs outside the repo. Put the results and verified revision in the spec, then document the chosen base, dependency and license inventory, and integration boundary in an ADR.

Run the summary tests with `python -B -m unittest discover -s tools/benchmark`.

## Windows desktop evidence

Both pinned import builders accepted the owner copy as build `e0f3ccfa`. The Windows desktop runs use ProjectReLink v0.7.9.2 at `16cba0845075868d211c63674156fa37401d852e` and Longshot `nightly-837-7015105c` at `7015105c64ba1d248dec559ce045b9b0e52c5b85`. The Longshot nightly is the maintained revision identified in the peer survey and differs from the earlier GitHub import. Both release package checksums matched before use.

The desktop was running Windows 11 build 26200 on a Core i7-13700K and RTX 3090 Ti with driver 621.40. Both runs use the same isolated Castle Town Market entrance save, a 1280×720 game window on a 60 Hz display, fixed 100% render resolution, a 60 FPS cap, and frame generation, external upscaling and frame pacing disabled. The requested game output is 2048×1152. PresentMon returned no rows in the Vulkan capture preflight, so desktop frame intervals come from `RX_VK_FRAME_LOG` in both candidates.

The timed windows start after initial shader preparation and loading the save. The camera stays at the save's starting view while timing. Shader preparation and gameplay at other locations are outside this measurement.

| Desktop measurement | ProjectReLink | Longshot |
|---|---:|---:|
| Average FPS over 60 seconds | 59.994 | 59.999 |
| 99th-percentile frame time over 60 seconds | 19.467 ms | 20.405 ms |
| Longest frame time over 60 seconds | 42.319 ms | 37.242 ms |
| 30-minute Market soak | No crash or hang | Incomplete. The first attempt closed at 14 min 36 s. The rerun ended during a Windows low-virtual-memory incident and the desktop was rebooted. |

During the rerun, the Windows Resource Exhaustion Detector twice identified Longshot as the largest virtual-memory consumer, reaching about 30.7 GB at the second event. WSL was also using about 10.6 GB at that event. These are virtual-memory figures. The evidence establishes host memory exhaustion during the run. The cause of Longshot's memory growth remains unverified.

## SteamOS owner-device evidence

SteamOS results are pending. The source tree and Windows measurements do not establish that either candidate launches or performs correctly on an owner handheld. Do not start a run until the owner has supplied the inputs below and selected the local candidate installations. Keep all executable paths, game data, saves and captures on the device or another private location; publish only the redacted environment, revisions, summaries and outcomes.

### Inputs needed from the owner

- Which authorized handheld(s) to include in this pass, and confirmation that each has the selected ProjectReLink build and the Longshot reference installed at the intended revisions. Record actual executable revisions; do not infer them from a label or an old package.
- The approved local launch method for each candidate and an isolated test save already at the same scene. Do not copy or modify the owner's source save.
- The capture destination outside the repository and confirmation that the candidate supports `RX_VK_FRAME_LOG` on the installed build. Keep a separate file per run. If the logger is unavailable, agree on one equivalent capture method for both candidates before measuring; do not compare unlike tools.
- The matched settings to use and record: game render resolution, output resolution, display refresh rate, frame cap, current power profile, upscaling/frame-generation/frame-pacing state, and controller/input route. Do not change system power or display settings as part of this procedure.

### Bounded run plan

Run the following for each owner-authorized device and each candidate, in alternating candidate order. Use the same scene, save, route, window/display mode and matched settings. Warm shader caches before measurement. Capture two 60-second windows per candidate after warm-up, with the same start and stop offsets and capture method. If a run is interrupted, discard it and repeat only that run. Do not extend the timed sample or soak to investigate unrelated problems.

For the renderer log, set `CAPTURE` to the private output file, then export it as `RX_VK_FRAME_LOG` before starting the candidate through its owner-approved launch method. Keep the chosen local path out of notes and artifacts:

```sh
export RX_VK_FRAME_LOG="$CAPTURE"
```

After the run, summarize the same 60-second window for each capture. Use offsets relative to the first present in that capture, and verify `Observed span (s)` is at least 59.5 before accepting the result. The renderer capture must also contain a timestamp at or beyond the requested stop bound:

```sh
python tools/benchmark/summarize_frames.py --renderer-log --start-seconds 90 --stop-seconds 150 --expected-duration-seconds 60 --duration-tolerance-seconds 0.5 "$CAPTURE"
```

   The offsets above are an example only: choose the identical post-warm-up interval for both candidates and confirm the capture includes the full interval. Report each run's average FPS, p99 frame time, longest frame time and observed span; retain both summaries rather than averaging away an outlier. Then perform one separate 30-minute gameplay soak per candidate and device, recording elapsed time and any crash or hang. Stop at 30 minutes or on a crash/hang. Keep raw frame logs, saves, logs containing local paths, and build outputs out of GitHub, CI and the repository.

Manifest version 1 is scoped to Linux/SteamOS because its idle-host record uses `/proc/loadavg`; it does not validate Windows PresentMon records. The complete synthetic schema example is `make_manifest()` in [test_validate_manifest.py](../../tools/benchmark/test_validate_manifest.py). To materialize and validate that fixture, run:

```sh
PYTHONPATH=tools/benchmark python -c 'import json; from test_validate_manifest import make_manifest; print(json.dumps(make_manifest(), indent=2))' > /tmp/benchmark-example.json
python -B tools/benchmark/validate_manifest.py /tmp/benchmark-example.json
```

That example contains synthetic hashes and caller records; it is only a schema demonstration. For actual validation, copy its structure, replace every fixture value with a redacted caller record, save the JSON outside the repository, and pass that path to the same validator command.

The validator checks exact selected source revisions and distinct artifact SHA-256 values. ProjectReLink records a local build and either a patch record or an explicitly unpatched build. Longshot separately records the signed checksum-list verification and the exact candidate SHA-256 matched to a signed artifact entry. The two capture pairs are fixed to `PresentMonV1`/`MsBetweenPresents` or `RX_VK_FRAME_LOG`/`RX_VK_FRAME_LOG`. Settings, idle-host and warm-cache records, and the 60-frame render-correctness confirmation must be present and matched. Each candidate retains two distinct windows and a separate soak record. Window interval count, span, mean FPS and boundaries must agree within three-decimal summary rounding and 0.5-second endpoint tolerance. A successful soak records `completion: completed_30m` and at least 1800 seconds; a crash or hang before then records its actual duration with `completion: stopped_on_failure` and does not count as a completed soak. The checker prints only schema-validity and always reports `benchmark_acceptance: false`. All physical and provenance fields are caller-reported and are not independently verified. Do not put local paths, serials, raw captures, game files, or private save details in the manifest. Existing Windows evidence remains described above and outside this Linux/SteamOS manifest validator.

### Evidence to record

Record the device model without a personal device name or serial, SteamOS version, GPU/driver and Vulkan details available from the system, display refresh rate, render/output resolutions, current power profile, cap and disabled/enabled graphics features, candidate name and verified source revision, capture tool/method and version, scene/route description, both sample summaries with observed spans, and the soak duration/outcome. Leave FPS blank for a candidate that does not start; record the startup outcome and error category without private paths. A missing candidate, mismatched settings, incomplete capture, missing provenance, or unrun soak is incomplete evidence, not a pass. Summarizer unit tests prove only CSV handling and are not device evidence.

### Preparation status — 2026-12-02

The summary unit suite passes (6 tests), and configured `ruff check tools/benchmark` passes. Owner-selected local inputs are available. The current SteamOS host is the ROG Flow Z13 with Radeon 8060S; its isolated compiler/linker probe passed. The selected native base build was interrupted at the owner pause after 292.7 seconds; its resumed unmodified attempt failed after 2294.2 seconds. PR #151 carries the reviewed portability patch; its full native build and ELF/SDK/host linkage passed, with final independent Sol approval. The compiled installation is retained after guarded scratch cleanup. No candidate launch, FPS sample or soak was completed. The isolated save/scene, verified Longshot reference installation, runtime startup, capture destination and matched run conditions still need to be established before measurement. Both handheld acceptance gates remain open. See the [current handoff](phase-handoff-2026-12-02.md) for exact source/tooling conditions and next steps.

### Longshot provenance preflight — 2026-12-10

The exact [nightly-837-7015105c release](https://git.magicbean.dev/MagicBeanDev/Longshot/releases/tag/nightly-837-7015105c) is the only allowed Longshot reference. On 2026-12-10, the public release API returned tag `nightly-837-7015105c`, target commit `7015105c64ba1d248dec559ce045b9b0e52c5b85`, and an exact Linux x64 builder artifact entry named `longshot-builder-nightly-837-7015105c-linux-x64` (174,358,954 bytes). The returned release metadata also listed `SHA256SUMS` and `SHA256SUMS.sig`. This identifies the intended candidate entry; it does not authenticate its bytes.

The exact source commit's [`scripts/release_keys.json`](https://git.magicbean.dev/MagicBeanDev/Longshot/src/commit/7015105c64ba1d248dec559ce045b9b0e52c5b85/scripts/release_keys.json) was retrieved through the public source API. The file's embedded public key was reported as matching the key published in [Longshot's release verification instructions](https://longshot.magicbean.dev/help/verify/); the file's recorded last-change time precedes this release. No key fingerprint or blob SHA was recorded at the time, so this comparison is not reproducible from this note and must be recorded before any measurement relies on it. This establishes the source location of the key file only. Key continuity is not established, and no signature was verified in this preflight.

The official [retained-checksum instructions](https://git.magicbean.dev/MagicBeanAdmin/Release) specify retrieving the tag's `SHA256SUMS` and `.sig`, verifying the signed list with the historical keyring, then comparing the candidate file's SHA-256 with its exact manifest entry. At this check, requests for both retained package files at `https://git.magicbean.dev/api/packages/MagicBeanDev/generic/longshot-checksums/nightly-837-7015105c/` returned HTTP 404. The release asset download requests for `SHA256SUMS` and `SHA256SUMS.sig` also returned HTTP 404; a retry of the CDN release metadata endpoint returned 404 after an earlier successful metadata response. These are observed endpoint results for this check, not evidence that the release or records were permanently removed.

The retained local validation inventory was inspected before reuse. It contains the ProjectReLink installation but no Longshot executable, candidate checksum record, or signature to hash and verify. Therefore there is no independent signed-manifest verification, candidate digest, or installed-revision confirmation yet. Do not use a manifest caller's `signature_result` or `artifact_entry_match` fields as independent evidence: `validate_manifest.py` validates redacted caller-reported records and always returns `benchmark_acceptance: false`. Keep #109 open with `Refs #109` and a `Still owed` entry for exact Longshot signature and artifact-digest verification, #159 rendering correctness, two matched 60-second windows per candidate, and separate 30-minute soaks. No runtime benchmark was run in this preflight.
