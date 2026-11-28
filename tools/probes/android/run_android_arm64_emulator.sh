#!/usr/bin/env bash
set -euo pipefail

apk=${1:?pass the packaged ARM64 APK}
adb="${ANDROID_HOME:?set ANDROID_HOME}/platform-tools/adb"
emulator="$ANDROID_HOME/emulator/emulator"
aapt2="$ANDROID_HOME/build-tools/37.0.0/aapt2"
log=${ANDROID_EMULATOR_LOG:?set ANDROID_EMULATOR_LOG}
serial="emulator-5554"
if [[ ! -x "$aapt2" ]]; then
  echo "Expected Android SDK Build-Tools 37.0.0 at $aapt2." >&2
  exit 1
fi

if "$emulator" -accel-check; then
  acceleration=on
else
  # GitHub-hosted macOS ARM64 VMs do not expose nested virtualization.
  acceleration=off
  export ANDROID_I_WANT_MY_TCG=yes
fi

"$emulator" -avd oot-arm64 -port 5554 -accel "$acceleration" \
  -no-window -no-snapshot -no-boot-anim -gpu swiftshader -verbose -show-kernel >"$log" 2>&1 &
emulator_pid=$!

# Called by the EXIT trap.
# shellcheck disable=SC2329
cleanup() {
  local result=$1
  trap - EXIT
  kill "$emulator_pid" 2>/dev/null || true
  if kill -0 "$emulator_pid" 2>/dev/null; then
    sleep 2
    kill -KILL "$emulator_pid" 2>/dev/null || true
  fi
  wait "$emulator_pid" 2>/dev/null || true
  if (( result != 0 )); then
    tail -n 80 "$log"
  fi
  exit "$result"
}
trap 'cleanup "$?"' EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

boot_completed() {
  python3 - "$adb" "$serial" "$1" <<'PY'
import subprocess
import sys

adb, serial, timeout = sys.argv[1:]
try:
    result = subprocess.run(
        [adb, "-s", serial, "shell", "getprop", "sys.boot_completed"],
        capture_output=True,
        text=True,
        timeout=int(timeout),
    )
except subprocess.TimeoutExpired:
    sys.exit(1)

sys.exit(0 if result.returncode == 0 and result.stdout.strip() == "1" else 1)
PY
}

SECONDS=0
boot_deadline=420
while (( SECONDS < boot_deadline )); do
  if ! kill -0 "$emulator_pid" 2>/dev/null; then
    echo "Android ARM64 emulator exited before completing boot." >&2
    exit 1
  fi
  remaining=$((boot_deadline - SECONDS))
  if boot_completed "$((remaining < 5 ? remaining : 5))"; then
    PATH="$ANDROID_HOME/platform-tools:$PATH" \
      python3 tools/probes/android/run_android_abi.py --apk "$apk" --serial "$serial" --aapt2 "$aapt2"
    exit 0
  fi
  remaining=$((boot_deadline - SECONDS))
  if (( remaining > 0 )); then
    sleep "$((remaining < 5 ? remaining : 5))"
  fi
done

echo "Android ARM64 emulator did not complete boot within 420 seconds." >&2
exit 1
