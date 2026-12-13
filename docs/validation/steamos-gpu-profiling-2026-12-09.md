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

Capture one uninterrupted run through at least one complete report. The replay
calls `gprof_report(120)` once per 120 presents. The profiler adds those calls
until 600, emits a report whose header says `600 presents`, then resets its
accumulator to zero. Thus each report is one 600-present window; a `1200`
header is not a valid report in this pin. `vk_main.cpp` formats one message per
`logf` call and passes it to the `MkwVkHost.log(const char *line)` callback
declared in `vk_api.h`. `logf` does not add a newline; the parser treats each
captured callback line as a message boundary.
Use `RX_VK_PASS_TIMING=1` for the default pass rows; level 2 adds draw-program
timing and is a separate diagnostic setting.

Preserve the raw capture only in the authorized local evidence location. Do
not commit raw logs or publish home paths, save data, game-derived labels, or
other private capture contents. By default the parser writes a redacted public
JSON summary: numeric category and pass rows have stable local IDs, with no
labels or startup software-matrix fallback text. To keep attribution while
sharing that redacted summary, write the ID lookup and exact startup diagnostic
to an explicitly local-only file:

```sh
python3 tools/benchmark/parse_gpu_pass_timing.py CAPTURE.log \
  --metadata CAPTURE.json --local-only-output PRIVATE-LOOKUP.json
```

The lookup file is created exclusively with mode `0600`; an existing file,
including the capture, metadata sidecar, or a hard-link alias, is left intact
and causes an error. A partial new lookup is removed if writing fails. It
contains pass/category labels, program keys, and the exact software-matrix
fallback diagnostic when present. Keep it beside the authorized local evidence;
never commit or share it. Public JSON is safe to share only after reviewing
user-supplied metadata as well.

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
least one exact 600-present report, validates numeric and summary consistency,
category/pass row counts, the printed row cap, and optional program-row counts.
It rejects truncation, dropped spans, malformed later report headers, unknown
report lines, and bounds violations with a nonzero exit. Category names use
`%-9s`, whose width is a minimum: longer category names are valid and are
covered by a synthetic fixture. An empty report is accepted only when every
printed active, span, gap, recording, and program total is zero; missing rows
cannot hide positive work. Tests use authored minimal synthetic grammar
fixtures; those fixtures are not game logs or measurements.

The first bounded capture under this procedure is recorded in
[`steamos-gpu-profiling-2026-12-10.md`](steamos-gpu-profiling-2026-12-10.md).
It did not use `--metadata`, did not meet the load gate, and is diagnostic
evidence only.

## Reading the report

The producer accumulates five calls to `gprof_report(120)` before emitting a
600-present report, then resets the count and running totals. The report’s
"all" total combines recording and upload command buffers. The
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
