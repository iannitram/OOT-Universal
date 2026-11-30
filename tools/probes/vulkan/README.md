# Synthetic Vulkan probes

These standalone probes default to a Vulkan physical device whose type is
`CPU` (Lavapipe in the Linux script). The compute probe compiles `compute.comp`,
dispatches one workgroup, and verifies mapped storage-buffer readback. The draw
probe compiles the authored triangle vertex and fragment shaders, renders into an offscreen RGBA image,
copies it to mapped host-visible coherent memory, and checks both a covered
red center pixel and a black untouched corner. Both fail on tool errors,
missing required Vulkan capabilities, API errors, or mismatched readback. The
workflow selects Mesa Lavapipe and the probes independently confirm CPU-device
evidence before running.

From the repository root on Ubuntu 24.04, install `build-essential`,
`libvulkan-dev`, `mesa-vulkan-drivers`, and `glslc`, then run:

```sh
bash tools/probes/vulkan/run.sh
```

To explicitly request a hardware device, run:

```sh
bash tools/probes/vulkan/run.sh --hardware
```

Hardware mode considers only Vulkan integrated and discrete GPU candidates,
prefers discrete when multiple suitable candidates are present, and never
falls back to CPU or virtual devices. It removes Lavapipe ICD overrides so the
loader can enumerate the host's normal Vulkan drivers. A suitable compute or
graphics queue must be present; the draw probe also requires optimal-tiling
`R8G8B8A8_UNORM` color-attachment and transfer-source support. Both probes
require host-visible coherent memory for mapped readback. If no candidate
meets those requirements, the probe fails with an explicit selection error.
Each run reports the selected device type, Vulkan API version, queue family
and flags, and the checked format or memory capabilities relevant to that
probe. Successful runs report the verified compute value `0x13579bdf` and
confirm the covered and background draw pixels.
Default mode sets `VK_ICD_FILENAMES` and `VK_DRIVER_FILES` to the x86-64
Lavapipe manifest. Hosted Linux Lavapipe checks demonstrate software Vulkan
compute and offscreen drawing with mapped readback. Default mode also invokes
both binaries directly with `--hardware` while retaining the Lavapipe ICD
and checks that each rejects the CPU device. Hardware mode proves only
the selected host GPU's execution of these fixtures when run there; it does
not establish Adreno support, renderer integration or presentation coverage,
validation-layer cleanliness, or device performance.

The Android ARM64 workflow separately cross-links the same compute and draw C
probes with the Android NDK at API 24 and compiles these authored shader
fixtures. It verifies the ELF architecture, Android interpreter, and
`libvulkan.so` dependency. Run it locally on Linux x86-64 with an installed
NDK and `glslc` using `ANDROID_NDK_HOME=/path/to/ndk bash
tools/probes/android/build-android-vulkan.sh`. This checks SDK link
availability only. Both fixtures accept `--hardware` at runtime; linking them
for Android leaves device selection, Vulkan execution, Adreno graphics,
presentation, and performance unverified. No Adreno execution is claimed by
the hosted CPU run.

To run those existing ARM64 binaries and SPIR-V fixtures on an explicitly
authorized Android target, first run the link script, then provide the target's
ADB serial to the host-side runner. Set `ANDROID_SERIAL` to that device's serial:

```sh
python3 tools/probes/android/run_android_vulkan.py \
  --serial "$ANDROID_SERIAL" \
  --compute target/android-arm64-vulkan/vulkan-compute-probe \
  --draw target/android-arm64-vulkan/vulkan-draw-probe \
  --compute-shader target/android-arm64-vulkan/compute.spv \
  --vertex-shader target/android-arm64-vulkan/triangle.vert.spv \
  --fragment-shader target/android-arm64-vulkan/triangle.frag.spv
```

The runner addresses only that serial, requires an online ARM64 device, stages
all five authored files in a unique private temporary directory, runs both
probes in `--hardware` mode, requires their distinct mapped-readback results,
and attempts to remove its confirmed staging directory on success or failure.
Cleanup has a separate 15-second timeout, including after the device run
deadline. Successful runs print both probes' Vulkan device and readback output.
The serial is an explicit
operator authorization boundary; no device is discovered or selected by the
workflow. SDK link output, mocked ADB tests, and Lavapipe output are not
hardware evidence. Use `python3 -m unittest
tools.probes.android.test_run_android_vulkan` for the mocked failure, staging,
readback, and cleanup checks.
