# SPDX-License-Identifier: MIT
# shellcheck shell=bash
# From iannitram/ACNH-Universal tools/build_android.sh at b7cc8f74405e32454a227ebd36d80239091b688a (MIT), L32-61, L80-105, L147-157.
#
# The Android toolchain, for a -Universal port's own build scripts and for build_apk.sh. Source it, do not run it:
#
#   . templates/android/android_env.sh     # sets the variables below, exports the cargo NDK settings
#   android_preflight || exit 1            # lists every missing piece with its install line, then fails
#   cargo build --release --target aarch64-linux-android -j "$JOBS"
#
# It sets:
#   ANDROID_SDK      ANDROID_HOME, else ANDROID_SDK_ROOT, else Android Studio's default folder for this computer
#                    (%LOCALAPPDATA%/Android/Sdk on Windows, ~/Library/Android/sdk on a Mac, ~/Android/Sdk on Linux),
#                    the same order as potn-dev templates/universal/tools/check_toolchain.py
#   ANDROID_NDK, ANDROID_BT (build-tools), ANDROID_JAR (the platform), NDK_BIN (the NDK's clang and llvm tools)
#   NDK_HOST         darwin-x86_64, linux-x86_64 or windows-x86_64 (Git Bash or MSYS2 on Windows)
#   EXE, BAT, CMD    the file endings of the SDK's programs on this computer (".exe", ".bat", ".cmd" on Windows, else "")
#   JOBS             compile jobs: JOBS when set, else as many cores as the free memory holds, MB_PER_JOB each
#                    (default 700, a C or C++ compile) with 1000 MB left over, at least 1. universal-core's
#                    platform::compile_jobs is the same rule: change both together.
# and exports CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER, CC_aarch64_linux_android and AR_aarch64_linux_android
# (API 29), so cargo builds the port's Rust for the phone with the NDK's clang.
#
# check_toolchain.py stays my full toolchain check (emulator, adb, system images, AVDs); android_preflight checks only
# what an APK build needs. When the versions here change, change them there and in universal-android too.

ANDROID_NDK_VERSION=28.2.13676358
ANDROID_BUILD_TOOLS=35.0.0
ANDROID_PLATFORM=35
ANDROID_MIN_API=29

EXE=""
BAT=""
CMD=""
case "$(uname -s)" in
  Darwin)
    NDK_HOST=darwin-x86_64
    _ae_default_sdk=$HOME/Library/Android/sdk ;;
  MINGW* | MSYS* | CYGWIN*)
    NDK_HOST=windows-x86_64
    EXE=.exe
    BAT=.bat
    CMD=.cmd
    _ae_local=${LOCALAPPDATA:-$HOME/AppData/Local}
    command -v cygpath > /dev/null 2>&1 && _ae_local=$(cygpath -u "$_ae_local")
    _ae_default_sdk=$_ae_local/Android/Sdk ;;
  *)
    NDK_HOST=linux-x86_64
    _ae_default_sdk=$HOME/Android/Sdk
    # sdkmanager's own lower-case name
    [ -d "$_ae_default_sdk" ] || [ ! -d "$HOME/Android/sdk" ] || _ae_default_sdk=$HOME/Android/sdk ;;
esac

if [ -n "${ANDROID_HOME:-}" ]; then
  ANDROID_SDK=$ANDROID_HOME
  _ae_sdk_from=ANDROID_HOME
elif [ -n "${ANDROID_SDK_ROOT:-}" ]; then
  ANDROID_SDK=$ANDROID_SDK_ROOT
  _ae_sdk_from=ANDROID_SDK_ROOT
else
  ANDROID_SDK=$_ae_default_sdk
  _ae_sdk_from="Android Studio's default folder"
fi
command -v cygpath > /dev/null 2>&1 && ANDROID_SDK=$(cygpath -u "$ANDROID_SDK")
ANDROID_NDK=$ANDROID_SDK/ndk/$ANDROID_NDK_VERSION
ANDROID_BT=$ANDROID_SDK/build-tools/$ANDROID_BUILD_TOOLS
ANDROID_JAR=$ANDROID_SDK/platforms/android-$ANDROID_PLATFORM/android.jar
NDK_BIN=$ANDROID_NDK/toolchains/llvm/prebuilt/$NDK_HOST/bin

# A Mac with Homebrew's JDK 17 and no JAVA_HOME: use it.
if [ -z "${JAVA_HOME:-}" ] && [ -d /opt/homebrew/opt/openjdk@17 ]; then export JAVA_HOME=/opt/homebrew/opt/openjdk@17; fi
if [ -n "${JAVA_HOME:-}" ]; then
  _ae_java_home=$JAVA_HOME
  command -v cygpath > /dev/null 2>&1 && _ae_java_home=$(cygpath -u "$_ae_java_home")
  PATH=$_ae_java_home/bin:$PATH
fi

export CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER=$NDK_BIN/aarch64-linux-android$ANDROID_MIN_API-clang$CMD
export CC_aarch64_linux_android=$NDK_BIN/aarch64-linux-android$ANDROID_MIN_API-clang$CMD
export AR_aarch64_linux_android=$NDK_BIN/llvm-ar$EXE

# Compile jobs. Linux and Git Bash: MemAvailable (MemFree where there is none); a Mac: half of the memory.
if [ -z "${JOBS:-}" ]; then
  _ae_free_mb=""
  _ae_cores=1
  if [ -r /proc/meminfo ]; then
    _ae_free_mb=$(awk '/^MemAvailable:/ { a = int($2 / 1024) } /^MemFree:/ { f = int($2 / 1024) }
      END { if (a != "") print a; else if (f != "") print f }' /proc/meminfo)
    _ae_cores=$(nproc 2> /dev/null || echo 1)
  elif [ "$(uname -s)" = Darwin ]; then
    _ae_free_mb=$(($(sysctl -n hw.memsize) / 2097152))
    _ae_cores=$(sysctl -n hw.ncpu)
  fi
  if [ -n "$_ae_free_mb" ]; then
    JOBS=$(((_ae_free_mb - 1000) / ${MB_PER_JOB:-700}))
    [ "$JOBS" -gt "$_ae_cores" ] && JOBS=$_ae_cores
  else
    JOBS=$_ae_cores
  fi
  [ "$JOBS" -lt 1 ] && JOBS=1
fi

# Everything an APK build needs, each missing piece on one line with how to get it. Returns 1 when any is missing.
# --keytool: a new signing key is to be made, so keytool is needed too.
android_preflight() {
  local missing=() sm=sdkmanager ui=" (or Android Studio > SDK Manager)"
  if [ ! -d "$ANDROID_SDK" ]; then
    missing+=("the Android SDK at $ANDROID_SDK ($_ae_sdk_from): install Android Studio or the command-line tools and set ANDROID_HOME")
  fi
  [ -d "$ANDROID_NDK" ] || missing+=("the NDK $ANDROID_NDK_VERSION: $sm 'ndk;$ANDROID_NDK_VERSION'$ui")
  [ -d "$NDK_BIN" ] || [ ! -d "$ANDROID_NDK" ] || missing+=("the NDK's $NDK_HOST tools: this NDK has none for this computer ($NDK_BIN)")
  local tool
  for tool in "aapt2$EXE" "zipalign$EXE" "d8$BAT" "apksigner$BAT"; do
    [ -f "$ANDROID_BT/$tool" ] || { missing+=("build-tools $ANDROID_BUILD_TOOLS ($tool): $sm 'build-tools;$ANDROID_BUILD_TOOLS'$ui"); break; }
  done
  [ -f "$ANDROID_JAR" ] || missing+=("platform $ANDROID_PLATFORM: $sm 'platforms;android-$ANDROID_PLATFORM'$ui")
  local jdk="a JDK 17 or later on PATH or JAVA_HOME (Android Studio's bundled JBR works)"
  if ! command -v javac > /dev/null 2>&1; then
    missing+=("javac: $jdk")
  else
    local v
    v=$(javac -version 2>&1 | sed -n 's/^javac \([0-9]*\).*/\1/p' | head -n 1)
    [ -n "$v" ] && [ "$v" -ge 17 ] || missing+=("javac ${v:-of unknown version} is too old: $jdk")
  fi
  if [ "${1:-}" = --keytool ] && ! command -v keytool > /dev/null 2>&1; then
    missing+=("keytool (to make the signing key): $jdk")
  fi
  command -v cargo > /dev/null 2>&1 || missing+=("cargo: Rust from https://rustup.rs")
  if command -v rustup > /dev/null 2>&1; then
    local targets
    targets=$(rustup target list --installed 2> /dev/null || true)
    case $'\n'"$targets"$'\n' in
      *$'\n'aarch64-linux-android$'\n'*) ;;
      *) missing+=("the Rust target for the phone: rustup target add aarch64-linux-android") ;;
    esac
  fi
  if ! command -v zip > /dev/null 2>&1; then
    case "$NDK_HOST" in
      darwin-*) missing+=("zip: brew install zip") ;;
      windows-*) missing+=("zip: Git for Windows has none; pacman -S zip in MSYS2, or build in WSL") ;;
      *) missing+=("zip: sudo apt install zip (or your distribution's zip package)") ;;
    esac
  fi
  if [ ${#missing[@]} -gt 0 ]; then
    echo "error: the Android build needs:" >&2
    printf '  - %s\n' "${missing[@]}" >&2
    return 1
  fi
  echo "Android toolchain: SDK $ANDROID_SDK ($_ae_sdk_from), NDK $ANDROID_NDK_VERSION ($NDK_HOST), build-tools $ANDROID_BUILD_TOOLS, platform $ANDROID_PLATFORM, $JOBS jobs"
}
