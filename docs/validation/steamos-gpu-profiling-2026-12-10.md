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
- The power profile was `performance`. The author reports a bounded warm-up
  before the measured run and retained runtime/Mesa cache directories. The
  capture did not record per-cache hit telemetry, so fully warm execution is
  not independently established.
- At start, load averages were 0.23 / 0.99 / 1.03. During the 76.74-second
  profiled run, the one-minute load sample reached 1.76; at collection it was
  1.49. No competing build process was observed, but the sustained `<1.5`
  quiet-host gate was not met.
- The capture log contained the pinned `RX_VK_PASS_TIMING=1` marker and seven
  complete reports. The host logger prepended `[hos <thread>] ` to log
  messages; a private parser-input copy removed only that anchored transport
  prefix. The retained raw capture was not modified. The committed JSON is
  the parser output for that normalized private copy, not for the raw log
  (see the parser gap below).
- The Link-house camera/scene was not visually verified. The earlier black
  viewport and wrong-app screenshots were rejected. This run therefore cannot
  attribute its anonymous pass rows to gameplay, a particular scene, or the
  fallback network.

## Provenance gate: `--metadata` was not used

The parser's provenance gate runs only when a metadata sidecar is passed with
`--metadata` (see `docs/validation/steamos-gpu-profiling-2026-12-09.md`). That
gate enforces a load below 1.5, the `performance` profile, warm caches,
same build and device, and at least 600 presents. The sidecar was not passed,
so the committed JSON has no `capture` key and carries no gate-validated
provenance. Its values are parser output only.

The gate would have failed for this run. The one-minute load reached 1.76,
and the warm state of the runtime and Mesa caches was not recorded. The sidecar
also requires device model, driver version and Mesa version, which this run
did not record (see the configuration table), so a truthful sidecar could not
be written. The run therefore is not a gate-accepted capture and must not be
cited as one.

## Configuration evidence

The 2026-12-09 procedure requires these fields. Values not recorded here are
marked as such; none has been inferred.

| Field | Value |
| --- | --- |
| Build revision | `16cba0845075868d211c63674156fa37401d852e` plus the retained #151 portability patch (as above) |
| Device model | Not recorded (owner-supplied). Other runs are not provenance for this capture. |
| RADV / driver version | Not recorded |
| Mesa version | Not recorded |
| Profiling setting | `RX_VK_PASS_TIMING=1` (marker present in the capture log) |
| Software cooperative-matrix fallback line present | Not recorded in this public document. The startup line is kept in the private local attribution file, and the yes/no answer must be supplied from that file. No line text is quoted here. |
| Platform profile | `performance` |
| One-minute load | 1.76 during the profiled run (above 1.5) |

## Window and ID notes

- Category IDs (`category-N`) and pass IDs (`pass-N`) are assigned per report.
  The same ID in two windows does not refer to the same category or pass.
- Windows 1 and 2 (0.46 and 0.62 ms/frame; top m-category 37.1% and 35.0%)
  differ clearly from windows 3–7 (0.78–0.83 ms/frame; top m-category
  53.8–54.8%). The scene is therefore not treated as stationary across the run, and
  windows 1–2 are not averaged with windows 3–7 as a steady state.
- Upload (`kind: u`) rows exist only in windows 1-3. Their `ms_per_frame`
  is tiny and rounded to three decimals: most are 0.0, the largest are 0.001
  (window 2) and 0.003 (window 3), while their `share_of_active_pct` ranges
  from 0.0 to 86.6. Read those shares as the parser's relative figures, not
  as millisecond values. Windows 4-7 have no upload rows.

## Known parser gap

`tools/benchmark/parse_gpu_pass_timing.py` matches report and marker lines
with anchored patterns that expect the bare `vk: ...` form. It therefore
rejects real host output that carries the `[hos <thread>] ` logger prefix.
The prefix strip used for this capture was applied to a private copy of the
input, outside the repository, and cannot be reproduced from the repository
alone. The fix belongs in the parser: an optional, anchored, bounded prefix
strip with a fixture test. It is tracked as the parser follow-up in the #169
stack. Until that lands, the prefix removal is a manual step and not a
parser feature.

The profiler serializes replay and timestamp waits constrain overlap; its
spans can sum to more than an unprofiled frame. The present blit is excluded.
These numbers are not normal-mode FPS, frame pacing, a matched benchmark, or
proof of a rendering/performance fix. No shader, MMA, or submission change is
proposed from this capture. A future causal attribution needs a verified
stationary scene, sustained quiet-host conditions, and a controlled comparison.
