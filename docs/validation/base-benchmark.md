# G1 base benchmark

Use the [supported game build](../../SPEC.md#supported-versions) on the RTX 3090 Ti desktop and AMD handheld. The [benchmark table](../../SPEC.md#base) records average FPS and 30-minute soak outcomes for both candidates on both devices.

## Candidate source

| Candidate | Imported revision | Recompiler entry points | License evidence |
|---|---|---|---|
| ProjectReLink | `16cba0845075868d211c63674156fa37401d852e` | `nx2/build.py`, `nx2/lift.py`, `third_party/a64-kit/` | `LICENSE`, `NOTICE.md`, dependency notices in the import |
| Longshot | `fa2cc03aa5c2369dea53856d4b11bdb9d0299b3b` | `nx2/build.py`, `nx2/lift.py`, `third_party/a64-kit/` | `LICENSE` and dependency notices in the import |

Keep each install, cache, and test save separate. Disable automatic updates for the benchmark and record the executable's source revision alongside its results. If a runnable build comes from a different revision, record the actual revision and verify its source before using that result to select a base. See [PEERS.md](../../PEERS.md#best-base-candidates) for the lineage and the newer Longshot source to consider before final selection.

Fetch the imported revisions and verify both candidate emitters using the [G2 probe](../../tools/probes/g2/README.md). On Windows x86-64 with Clang 23.1.5 and Python 3.12.10, both imports passed the synthetic branch, direct and indirect call, memory and vector checks and compiled the synthetic AArch64 object.

## Matched runs

1. Record the OS, GPU and driver, display refresh rate, render and output resolutions, and power profile on each device. Compare candidates at the same settings on that device. Use native render resolution, a 60 FPS cap, and disable upscaling and frame generation in both the application and driver.
2. Start both candidates from equivalent test saves in the same scene. Use the same movement and camera sequence and warm up both shader caches before timing. Repeat the route and alternate candidate order to check repeatability. Keep the capture in gameplay with the same window and display mode throughout.
3. On Windows, capture the game process after warm-up with the [PresentMon Console Application](https://github.com/GameTechDev/PresentMon/blob/main/README-ConsoleApplication.md). Use the same PresentMon version and capture duration for both candidates. The example uses a 60-second FPS sample and separate 30-minute soak.

   ```powershell
   & $presentMon --process_id $gamePid --v1_metrics --timed 60 --terminate_after_timed --output_file $capturePath
   python tools/benchmark/summarize_frames.py $capturePath
   ```

   The summary divides the count of intervals by their elapsed time and reports the 99th percentile and longest frame times. It uses application present intervals and rejects mixed processes or swap chains. Check the observed span against the intended sample duration and repeat interrupted captures. If the handheld runs another OS, establish one capture method for both candidates on that device and record the metric and tool version. If either candidate cannot run there, record the startup outcome and leave its FPS cell empty.

   When PresentMon cannot capture presents, both benchmarked revisions also support the Vulkan renderer's `RX_VK_FRAME_LOG` CSV. Set that environment variable to a different local file for each session, and use the same capture method for both candidates. Use timestamps relative to each log's first present to select an equal-length interval after warm-up. For example:

   ```powershell
   python tools/benchmark/summarize_frames.py --renderer-log --start-seconds 90 --stop-seconds 150 $capturePath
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

The SteamOS handheld runs are deferred for this pass.
