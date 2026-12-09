# SteamOS GPU pass timing procedure — 2026-12-09

This is a diagnostic procedure for issue #169 using the selected
ProjectReLink v0.7.9.2 source pin
`16cba0845075868d211c63674156fa37401d852e`. It does not establish a gameplay
performance result, optimization, rendering correctness, or normal frame
pacing. Keep correctness work (#159) and matched benchmarks/soak (#109)
separate.

## Capture

Use one unchanged build and one unchanged device for the capture. Record the
build revision, device model, RADV/driver version and Mesa version. Set the
SteamOS platform profile to `performance`, verify the one-minute host load is
below `1.5`, and stop concurrent CPU builds. Warm both runtime and Mesa caches
before the measured run. Record which of `RX_VK_PASS_TIMING=1` or
`RX_VK_GPU_PROFILE=1` enabled profiling and preserve the startup line
`vk: cooperative matrices in software (...)` (or the exact fallback diagnostic
the build prints) as configuration evidence. Do not edit or paraphrase that
diagnostic into a performance result.

Capture one uninterrupted run through at least one complete report, which is
emitted every 600 presents. Use `RX_VK_PASS_TIMING=1` for the default pass
rows; level 2 adds draw-program timing and is a separate diagnostic setting.
Preserve the raw capture only in the authorized local evidence location. Do not
commit raw logs or publish home paths, save data, game-derived labels, or other
private capture contents. The parser emits numeric rows without their labels.

An optional JSON metadata sidecar passed with `--metadata` must contain exactly
these fields: `build_revision` (the captured build's 7–40 digit hex revision),
`device_model`, `driver_version`, `mesa_version`, `loadavg_1m`,
`platform_profile`, `runtime_cache_warm`, `mesa_cache_warm`, `same_build`,
`same_device`, `presents`, and `profiling_setting`. It enforces a finite load
below `1.5`, the `performance` profile, warm caches, same build/device, at
least 600 presents, and one of the two enabled profiling settings. Version and
device fields are restricted to short path-free tokens. These are asserted
capture metadata, not independently measured by the parser. For multiple
reports, `presents` must cover the total reported presents.

## Parse

```sh
python3 tools/benchmark/parse_gpu_pass_timing.py CAPTURE.log --metadata CAPTURE.json
```

The standard-library parser accepts only the report grammar from the pinned
`gpu/vk/vk_gprof.cpp`/`.h`. It requires the exact profiling-on marker and at
least one complete report, validates numeric and summary consistency, and
rejects truncation, dropped spans, unknown report lines, and bounds violations
with a nonzero exit. It never turns missing data into zero. Tests use authored
minimal synthetic grammar fixtures; those fixtures are not game logs or
measurements.

## Reading the report

The report’s "all" total combines recording and upload command buffers. The
first is active time between its first and last timestamp; per-pass spans omit
unnamed gaps. Upload timing includes uploads, decodes, the page table and
unnamed gaps. The present blit to the window is not timed. `RX_VK_PASS_TIMING`
and `RX_VK_GPU_PROFILE` enable timestamp profiling, and each timestamp waits
for preceding GPU work. The replay scheduler switches to serial replay while
profiling; timestamp waits can make measured spans sum to more than an
unprofiled frame and prevent measurement of overlap that narrower barriers
could permit. Reported pass cost can locate work, but it does not isolate
software matrix-multiply instruction cost or represent normal parallel CPU
timing, frame pacing, or an optimization win.
