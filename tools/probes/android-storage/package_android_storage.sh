#!/usr/bin/env bash
# Builds, signs (with an ephemeral test keystore), and verifies the synthetic
# ARM64 NativeActivity storage-probe APK. Does not execute on a device.
set -euo pipefail
root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../../.." && pwd)"
cd "$root"
# Locate Android NDK/SDK compilers, APK packaging tools, and JDK keytool.
ndk="${ANDROID_NDK_HOME:-${ANDROID_NDK_LATEST_HOME:-}}"
sdk="${ANDROID_SDK_ROOT:-${ANDROID_HOME:-}}"
if [[ -z "$ndk" || -z "$sdk" ]]; then
  echo "Set ANDROID_NDK_HOME and ANDROID_SDK_ROOT to installed Android tools." >&2
  exit 2
fi
if [[ -n "${JAVA_HOME:-}" ]]; then export PATH="$JAVA_HOME/bin:$PATH"; fi
tc="$ndk/toolchains/llvm/prebuilt/linux-x86_64/bin"
clang="$tc/aarch64-linux-android24-clang"; readelf="$(command -v readelf || true)"; nm="$tc/llvm-nm"
keytool="$(command -v keytool || true)"
bt="$sdk/build-tools/$(find "$sdk/build-tools" -mindepth 1 -maxdepth 1 -type d -printf '%f\n' | sort -V | tail -n1)"
jar="$(find "$sdk/platforms" -mindepth 2 -maxdepth 2 -name android.jar -printf '%p\n' | sort -V | tail -n1)"
for f in "$clang" "$readelf" "$nm" "$keytool" "$bt/aapt2" "$bt/zipalign" "$bt/apksigner" "$jar"; do [[ -n "$f" && ( -x "$f" || -f "$f" ) ]] || { echo "Missing Android tool: $f" >&2; exit 2; }; done
# Prepare non-clobbering output APK destination and isolated temp workspace.
out="$root/target/android-storage"; mkdir -p "$out"; apk="$out/OotStorageProbe.apk"
[[ ! -e "$apk" && ! -L "$apk" ]] || { echo "Refusing to replace existing APK: $apk" >&2; exit 1; }
tmp="$(mktemp -d "${TMPDIR:-/tmp}/oot-android-storage.XXXXXX")"; trap 'rm -rf "$tmp"' EXIT
# Cross-compile the Rust storage probe staticlib and link the 16 KiB-aligned NativeActivity shared library.
export CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER="$clang"
cargo +1.100.0 build --locked --manifest-path tools/probes/android-storage/Cargo.toml --release --target aarch64-linux-android --target-dir "$tmp/target"
"$clang" -std=c11 -Wall -Wextra -Werror -fPIC -c tools/probes/android-storage/android/NativeActivity.c -o "$tmp/activity.o"
"$clang" -shared -Wl,--no-undefined -Wl,-z,relro,-z,now -Wl,-z,max-page-size=16384,-z,common-page-size=16384 "$tmp/activity.o" "$tmp/target/aarch64-linux-android/release/liboot_android_storage_probe.a" -llog -lunwind -lm -lc -o "$tmp/liboot_storage_probe.so"
# Verify ELF64 AArch64 DYN headers, >= 16 KiB LOAD segment alignment, and exported entry symbols.
elf_header="$("$readelf" -h "$tmp/liboot_storage_probe.so")"
grep -E 'Class:[[:space:]]+ELF64' <<<"$elf_header" >/dev/null
grep -E 'Type:[[:space:]]+DYN' <<<"$elf_header" >/dev/null
grep -E 'Machine:[[:space:]]+AArch64' <<<"$elf_header" >/dev/null
load_alignments="$("$readelf" -lW "$tmp/liboot_storage_probe.so" | awk '$1 == "LOAD" { print $NF }')"
[[ -n "$load_alignments" ]] || { echo "ELF has no LOAD segments." >&2; exit 1; }
while IFS= read -r align; do [[ "$align" =~ ^0x[[:xdigit:]]+$ ]] && ((align >= 16384)) || { echo "ELF LOAD alignment is below 16 KiB: $align" >&2; exit 1; }; done <<<"$load_alignments"
symbols="$("$nm" -D --defined-only "$tmp/liboot_storage_probe.so")"
grep -E '[[:space:]]ANativeActivity_onCreate$' <<<"$symbols" >/dev/null
grep -E '[[:space:]]oot_storage_probe$' <<<"$symbols" >/dev/null
# Package, zipalign (16 KiB), sign with an ephemeral keystore, and verify APK contents before publishing.
mkdir -p "$tmp/apk/lib/arm64-v8a"; cp "$tmp/liboot_storage_probe.so" "$tmp/apk/lib/arm64-v8a/"
"$bt/aapt2" link -o "$tmp/unsigned.apk" -I "$jar" --manifest tools/probes/android-storage/android/AndroidManifest.xml
(cd "$tmp/apk" && zip -0 -q "$tmp/unsigned.apk" lib/arm64-v8a/liboot_storage_probe.so)
"$bt/zipalign" -P 16 -f 4 "$tmp/unsigned.apk" "$tmp/aligned.apk"
store="$(openssl rand -hex 24)"; key="$(openssl rand -hex 24)"
"$keytool" -genkeypair -noprompt -keystore "$tmp/test.jks" -storetype JKS -storepass "$store" -keypass "$key" -alias synthetic -keyalg RSA -keysize 2048 -validity 2 -dname 'CN=Synthetic Storage Probe, O=Local Test, C=ZZ' >/dev/null 2>&1
"$bt/apksigner" sign --ks "$tmp/test.jks" --ks-key-alias synthetic --ks-pass "pass:$store" --key-pass "pass:$key" --out "$tmp/signed.apk" "$tmp/aligned.apk"
"$bt/apksigner" verify --verbose --print-certs "$tmp/signed.apk"; "$bt/zipalign" -c -P 16 -v 4 "$tmp/signed.apk"
badging="$("$bt/aapt2" dump badging "$tmp/signed.apk")"
grep -Fq "package: name='dev.ootuniversal.storageprobe'" <<<"$badging"
grep -Fxq "native-code: 'arm64-v8a'" <<<"$badging"
sha256sum "$tmp/liboot_storage_probe.so" "$tmp/signed.apk"
xmltree="$("$bt/aapt2" dump xmltree "$tmp/signed.apk" --file AndroidManifest.xml)"
grep -F 'package="dev.ootuniversal.storageprobe"' <<<"$xmltree" >/dev/null
grep -F 'android.app.NativeActivity' <<<"$xmltree" >/dev/null
grep -F 'oot_storage_probe' <<<"$xmltree" >/dev/null
unzip -p "$tmp/signed.apk" lib/arm64-v8a/liboot_storage_probe.so | cmp - "$tmp/liboot_storage_probe.so"
install -m 0644 "$tmp/signed.apk" "$apk"
echo "PASS: ARM64 ELF, manifest, package identity, alignment and temporary test signature verified; no device execution performed."
echo "Built $apk"
