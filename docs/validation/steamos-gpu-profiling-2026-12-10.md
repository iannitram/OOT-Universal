# SteamOS GPU profiling — 2026-12-10

## Result

An actual bounded ProjectReLink GPU timing capture produced seven separate
600-present reports (4,200 presents total). This is diagnostic evidence from
the selected runtime, not a qualified quiet-host/gameplay performance result:
the scene was not visually verified and the one-minute host load rose above
the required 1.5 threshold during the capture.

The parser reports 0.46–0.83 ms/frame for the combined command-buffer and
upload-buffer intervals across the seven windows (mean 0.73 ms/frame). These
intervals include the profiler's between-span glue; the JSON keeps measured
spans and between-span time separate. The largest anonymous command-buffer
category accounted for 37.1%, 35.0%, then 53.8–54.8% of command-buffer work in
the remaining five windows (0.171–0.445 ms/frame). Category names and startup
fallback details remain in a private local attribution file; the published
parser output uses anonymous IDs. These timings do not isolate the software
matrix multiply instructions, so they do not establish an MMA bottleneck or
justify an optimization.

The per-window values are in
[`steamos-gpu-profiling-2026-12-10-results.json`](steamos-gpu-profiling-2026-12-10-results.json).
The pinned profiler accumulates 120-present increments, emits and resets at
600 presents, so the seven records are independent windows, not one 4,200-
present accumulation.

## Capture conditions and limits

- The installed runtime source matched selected ProjectReLink v0.7.9.2 at
  `16cba0845075868d211c63674156fa37401d852e` plus the retained #151 portability
  patch (1,146 public source files checked). The original install remained
  read-only; the run used the retained isolated test user, network isolation,
  and private cache directories.
- The power profile was `performance`. A bounded warm-up had completed and
  the runtime/Mesa cache directories were retained. The capture did not record
  per-cache hit telemetry, so fully warm execution is not independently
  established.
- At start, load averages were 0.23 / 0.99 / 1.03. During the 76.74-second
  profiled run, the one-minute load sample reached 1.76; at collection it was
  1.49. No competing build process was observed, but the sustained `<1.5`
  quiet-host gate was not met.
- The capture log contained the pinned `RX_VK_PASS_TIMING=1` marker and seven
  complete reports. The host logger prepended `[hos <thread>] ` to log
  messages; a private parser-input copy removed only that anchored transport
  prefix. The retained raw capture was not modified. The existing bounded
  parser accepted the normalized actual capture.
- The Link-house camera/scene was not visually verified. The earlier black
  viewport and wrong-app screenshots were rejected. This run therefore cannot
  attribute its anonymous pass rows to gameplay, a particular scene, or the
  fallback network.

The profiler serializes replay and timestamp waits constrain overlap; its
spans can sum to more than an unprofiled frame. The present blit is excluded.
These numbers are not normal-mode FPS, frame pacing, a matched benchmark, or
proof of a rendering/performance fix. No shader, MMA, or submission change is
proposed from this capture. A future causal attribution needs a verified
stationary scene, sustained quiet-host conditions, and a controlled comparison.
