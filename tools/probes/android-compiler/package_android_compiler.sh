#!/usr/bin/env bash
# Cross-compiles pinned TinyCC libtcc.so and the permission-gated ARM64
# NativeActivity compiler-probe APK, signing with an ephemeral local test key
# (output APK bytes are not bit-for-bit deterministic across runs). Does not
# touch or execute on any connected Android device.
set -euo pipefail

# Resolve repository paths and required environment inputs.
root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../../.." && pwd)"
probe="$root/tools/probes/android-compiler"
ndk="${ANDROID_NDK_HOME:-${ANDROID_NDK_LATEST_HOME:-}}"
sdk="${ANDROID_SDK_ROOT:-${ANDROID_HOME:-}}"
tinycc="${TINYCC_SOURCE_DIR:-}"
pin="79ba990875c3c316f8cd06672896063e38f40887"
api="${ANDROID_API_LEVEL:-24}"

# Validate pinned clean TinyCC checkout, target API floor, and Linux x86_64 host.
if [[ -z "$ndk" || -z "$sdk" || -z "$tinycc" ]]; then
  echo "Set ANDROID_NDK_HOME, ANDROID_SDK_ROOT and TINYCC_SOURCE_DIR (pinned source checkout)." >&2
  exit 2
fi
if [[ "$(git -C "$tinycc" rev-parse HEAD 2>/dev/null || true)" != "$pin" ]]; then
  echo "TINYCC_SOURCE_DIR must be an exact checkout of $pin." >&2
  exit 2
fi
if [[ -n "$(git -C "$tinycc" status --porcelain --untracked-files=all 2>/dev/null)" ]]; then
  echo "TINYCC_SOURCE_DIR must be clean; the build uses only tracked pinned sources." >&2
  exit 2
fi
if [[ ! "$api" =~ ^[0-9]+$ ]] || (( api < 24 )); then
  echo "ANDROID_API_LEVEL must be an integer >= 24." >&2
  exit 2
fi
if [[ "$(uname -s)-$(uname -m)" != "Linux-x86_64" ]]; then
  echo "This packaging script supports the Linux x86_64 Android NDK host." >&2
  exit 2
fi

# Locate NDK cross-compilation binaries, SDK APK packaging tools, and JDK keytool.
toolchain="$ndk/toolchains/llvm/prebuilt/linux-x86_64"
clang="$toolchain/bin/aarch64-linux-android${api}-clang"
ar="$toolchain/bin/llvm-ar"
readelf="$toolchain/bin/llvm-readelf"
make_bin="$ndk/prebuilt/linux-x86_64/bin/make"
host_cc="${HOST_CC:-/usr/bin/cc}"
sdk_tools="$sdk/build-tools"
build_tools="$(find "$sdk_tools" -mindepth 1 -maxdepth 1 -type d -printf '%f\n' | sort -V | tail -n1)"
bt="$sdk_tools/$build_tools"
jar="$(find "$sdk/platforms" -mindepth 2 -maxdepth 2 -name android.jar -printf '%p\n' | sort -V | tail -n1)"
keytool="$(command -v keytool || true)"
for item in "$clang" "$ar" "$readelf" "$make_bin" "$host_cc" "$bt/aapt2" "$bt/zipalign" "$bt/apksigner" "$keytool" "$jar"; do
  [[ -n "$item" && ( -x "$item" || -f "$item" ) ]] || { echo "Missing Android tool: $item" >&2; exit 2; }
done

# Prepare non-clobbering output APK path and isolated build workspace exported from git archive.
out="$root/target/android-compiler"
apk="$out/OotCompilerProbe.apk"
mkdir -p "$out"
[[ ! -e "$apk" && ! -L "$apk" ]] || { echo "Refusing to replace existing APK: $apk" >&2; exit 1; }
tmp="$(mktemp -d "${TMPDIR:-/tmp}/oot-android-compiler.XXXXXX")"
trap 'rm -rf "$tmp"' EXIT
tinycc_build="$tmp/tinycc"
mkdir -p "$tinycc_build"
git -C "$tinycc" archive "$pin" | tar -x -C "$tinycc_build"

# Build only the compiler library for the APK host target. This is a cross
# compile; no compiler executable is copied to or run on the device.
(cd "$tinycc_build" && \
  CC="$clang" AR="$ar" ./configure --cpu=arm64 --targetos=Android \
    --sysroot="$toolchain/sysroot" --cc="$clang" --ar="$ar" \
    --prefix=/usr --disable-static --config-pthread=no \
    --extra-ldflags='-Wl,-z,max-page-size=16384,-z,common-page-size=16384')
# c2str is a build-time source generator: compile that one helper for the
# build host, while all compiler/runtime objects use the Android NDK target.
"$host_cc" -DC2STR "$tinycc_build/conftest.c" -o "$tinycc_build/c2str.exe"
"$make_bin" -C "$tinycc_build" -j2 libtcc.so
libtcc="$tinycc_build/libtcc.so"
[[ -f "$libtcc" ]] || { echo "TinyCC build did not create libtcc.so." >&2; exit 1; }

# Compile and link the NativeActivity JNI harness against libtcc.so with 16 KiB page alignment.
"$clang" -std=c11 -Wall -Wextra -Werror -fPIC -I"$tinycc_build" \
  -c "$probe/android/NativeActivity.c" -o "$tmp/activity.o"
"$clang" -shared -Wl,--no-undefined -Wl,-z,relro,-z,now \
  -Wl,-z,max-page-size=16384,-z,common-page-size=16384 \
  "$tmp/activity.o" -L"$(dirname "$libtcc")" -ltcc -landroid -llog -ldl -lm -lc \
  -o "$tmp/liboot_compiler_probe.so"

# Verify ELF64 AArch64 DYN headers and >= 16 KiB LOAD segment alignment on both shared libraries.
for library in "$libtcc" "$tmp/liboot_compiler_probe.so"; do
  header="$("$readelf" -h "$library")"
  grep -E 'Class:[[:space:]]+ELF64' <<<"$header" >/dev/null
  grep -E 'Type:[[:space:]]+DYN' <<<"$header" >/dev/null
  grep -E 'Machine:[[:space:]]+AArch64' <<<"$header" >/dev/null
  alignments="$("$readelf" -lW "$library" | awk '$1 == "LOAD" { print $NF }')"
  [[ -n "$alignments" ]] || { echo "ELF has no LOAD segments: $library" >&2; exit 1; }
  while IFS= read -r alignment; do
    [[ "$alignment" =~ ^0x[[:xdigit:]]+$ ]] && (( alignment >= 16384 )) || {
      echo "ELF LOAD alignment below 16 KiB: $library ($alignment)" >&2; exit 1;
    }
  done <<<"$alignments"
done

# Extract and verify the verbatim arm64-gen.c permissive notice from the pinned archive.
arm64_notice="$tmp/TinyCC-arm64-gen-NOTICE"
sed -n '1,10p' "$tinycc_build/arm64-gen.c" >"$arm64_notice"
grep -Fq "Copyright (c) 2014-2015 Edmund Grimley Evans" "$arm64_notice"
grep -Fq "provided the copyright" "$arm64_notice"

# Assemble APK contents, including fixture asset and complete license/provenance notices.
mkdir -p "$tmp/apk/lib/arm64-v8a" "$tmp/apk/assets/licenses"
install -m 0644 "$libtcc" "$tmp/apk/lib/arm64-v8a/libtcc.so"
install -m 0644 "$tmp/liboot_compiler_probe.so" "$tmp/apk/lib/arm64-v8a/liboot_compiler_probe.so"
install -m 0644 "$probe/compiler_fixture.c" "$tmp/apk/assets/compiler_fixture.c"
install -m 0644 "$probe/TINYCC_PROVENANCE.md" "$tmp/apk/assets/licenses/TinyCC-PROVENANCE.md"
install -m 0644 "$tinycc_build/COPYING" "$tmp/apk/assets/licenses/TinyCC-COPYING"
install -m 0644 "$tinycc_build/RELICENSING" "$tmp/apk/assets/licenses/TinyCC-RELICENSING"
install -m 0644 "$arm64_notice" "$tmp/apk/assets/licenses/TinyCC-arm64-gen-NOTICE"
"$bt/aapt2" link -o "$tmp/unsigned.apk" -I "$jar" --manifest "$probe/android/AndroidManifest.xml"
(cd "$tmp/apk" && zip -0 -q "$tmp/unsigned.apk" \
  lib/arm64-v8a/libtcc.so lib/arm64-v8a/liboot_compiler_probe.so assets/compiler_fixture.c \
  assets/licenses/TinyCC-PROVENANCE.md assets/licenses/TinyCC-COPYING \
  assets/licenses/TinyCC-RELICENSING assets/licenses/TinyCC-arm64-gen-NOTICE)

# Align to 16 KiB, sign with an ephemeral local test keystore, and verify manifest restrictions.
"$bt/zipalign" -P 16 -f 4 "$tmp/unsigned.apk" "$tmp/aligned.apk"
store="$(openssl rand -hex 24)"; key="$(openssl rand -hex 24)"
"$keytool" -genkeypair -noprompt -keystore "$tmp/test.jks" -storetype JKS \
  -storepass "$store" -keypass "$key" -alias synthetic -keyalg RSA -keysize 2048 \
  -validity 2 -dname 'CN=Synthetic Compiler Probe, O=Local Test, C=ZZ' >/dev/null 2>&1
"$bt/apksigner" sign --ks "$tmp/test.jks" --ks-key-alias synthetic \
  --ks-pass "pass:$store" --key-pass "pass:$key" --out "$tmp/signed.apk" "$tmp/aligned.apk"
"$bt/apksigner" verify --verbose --print-certs "$tmp/signed.apk" >/dev/null
"$bt/zipalign" -c -P 16 -v 4 "$tmp/signed.apk" >/dev/null
badging="$("$bt/aapt2" dump badging "$tmp/signed.apk")"
grep -Fq "package: name='dev.ootuniversal.compilerprobe' versionCode='1' versionName='0.1'" <<<"$badging"
grep -Fxq "native-code: 'arm64-v8a'" <<<"$badging"
if grep -Fq "launchable-activity:" <<<"$badging"; then
  echo "Compiler probe APK must not expose an unguarded launchable-activity." >&2
  exit 1
fi
xmltree="$("$bt/aapt2" dump xmltree "$tmp/signed.apk" --file AndroidManifest.xml)"
grep -Fq "android.permission.DUMP" <<<"$xmltree"
mkdir -p "$out"
install -m 0644 "$tmp/signed.apk" "$apk"
sha256sum "$libtcc" "$tmp/liboot_compiler_probe.so" "$apk"
echo "Built $apk; no device execution performed."
