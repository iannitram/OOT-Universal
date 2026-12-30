#!/usr/bin/env bash
# SPDX-License-Identifier: MIT
# From iannitram/ACNH-Universal tools/build_android.sh at b7cc8f74405e32454a227ebd36d80239091b688a (MIT), L107-131, L196-217, L256-260.
#
# Packs and signs a -Universal port's Android APK (arm64-v8a) from pieces the port has already built. It never builds
# native code: the port builds its .so files first (cargo with android_env.sh's settings, CMake, or both), then
# calls this. Copy templates/android/ into the port (tools/android/, say) and call it from the port's own build.
#
# usage: build_apk.sh --slug NAME --manifest FILE --version-name NAME --version-code N --out DIR [options]
#        build_apk.sh --preflight [--new-key]
#   --slug NAME          the port's short name (the one it gives universal_core::app::set): names the key folder,
#                        the key's environment variables and the APK (<slug>.apk)
#   --manifest FILE      AndroidManifest.xml
#   --version-name NAME  versionName (or VERSION_NAME=); --version-code N: versionCode, 1 to 2100000000 (or VERSION_CODE=)
#   --out DIR            where the APK is made. The script empties it first: give it a folder of its own. It refuses a
#                        folder that holds anything it did not make.
#   --lib FILE.so        a ready-built arm64-v8a library, repeatable; --libs DIR: every .so in DIR
#   --no-strip           keep the libraries as they are (default: llvm-strip --strip-unneeded)
#   --cxx-shared         add the NDK's libc++_shared.so (a library built with ANDROID_STL=c++_shared needs it) and
#                        its NOTICE.toolchain
#   --java DIR           Java sources: javac (-source 8) and d8 (--min-api 29) into classes.dex. Without it, the
#                        manifest must say android:hasCode="false".
#   --res DIR            resources (aapt2 compile); --assets DIR: copied into assets/
#   --license FILE       the port's own licence, as assets/licenses/LICENSE.txt
#   --licenses DIR       every other licence text the APK must carry, copied into assets/licenses/
#   --new-key            make the signing key when there is none (see below)
#   --preflight          check the toolchain only, print what is missing with its install line, and stop
#
# The signing key. Android installs an APK over the one on a phone only when both carry the same key; the way round
# is an uninstall, which removes the game and the saves. So every build of a port, from any checkout, signs with one
# keystore outside any checkout:
#   <SLUG>_ANDROID_KEYSTORE (the slug in capitals, - as _: the names my first port already used), else
#   <config>/<slug>-universal/android.keystore, the folder universal-core's AppDirs::android_keystore names:
#   ${XDG_CONFIG_HOME:-~/.config} on Linux, ~/Library/Application Support on a Mac, %APPDATA% on Windows.
# Its password and alias: <SLUG>_ANDROID_KEYSTORE_PASS (default android) and <SLUG>_ANDROID_KEY_ALIAS (default debug).
# The password goes to keytool and apksigner through the environment, never on a command line.
# When the key is not there the build stops, unless --new-key says to make one: a second key made by mistake would
# block every update on the phones that have the first. Release builds happen only on the computer that holds the
# release key. Back the key file up.
set -euo pipefail

HERE=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
# shellcheck source-path=SCRIPTDIR source=android_env.sh
. "$HERE/android_env.sh"

die() {
  echo "error: $*" >&2
  exit 1
}

SLUG="" MANIFEST="" OUT="" JAVA="" RES="" ASSETS="" LICENSE="" LICENSES=""
VNAME=${VERSION_NAME:-} VCODE=${VERSION_CODE:-}
STRIP=1 CXX_SHARED=0 NEW_KEY=0 PREFLIGHT=0
LIBS=()
need() { [ "$1" -ge 2 ] || die "$2 needs a value"; }
while [ $# -gt 0 ]; do
  case $1 in
    --slug) need $# "$1"; SLUG=$2; shift ;;
    --manifest) need $# "$1"; MANIFEST=$2; shift ;;
    --version-name) need $# "$1"; VNAME=$2; shift ;;
    --version-code) need $# "$1"; VCODE=$2; shift ;;
    --out) need $# "$1"; OUT=$2; shift ;;
    --lib) need $# "$1"; LIBS+=("$2"); shift ;;
    --libs)
      need $# "$1"
      [ -d "$2" ] || die "--libs $2 is not a folder"
      while IFS= read -r -d '' f; do LIBS+=("$f"); done < <(find "$2" -maxdepth 1 -name '*.so' -print0 | sort -z)
      shift ;;
    --no-strip) STRIP=0 ;;
    --cxx-shared) CXX_SHARED=1 ;;
    --java) need $# "$1"; JAVA=$2; shift ;;
    --res) need $# "$1"; RES=$2; shift ;;
    --assets) need $# "$1"; ASSETS=$2; shift ;;
    --license) need $# "$1"; LICENSE=$2; shift ;;
    --licenses) need $# "$1"; LICENSES=$2; shift ;;
    --new-key) NEW_KEY=1 ;;
    --preflight) PREFLIGHT=1 ;;
    -h | --help) sed -n '2,/^set -euo/p' "$0" | sed '$d'; exit 0 ;;
    *) die "unknown option $1 (--help lists them)" ;;
  esac
  shift
done

if [ $PREFLIGHT = 1 ]; then
  if [ $NEW_KEY = 1 ]; then android_preflight --keytool; else android_preflight; fi
  exit
fi

# The inputs, before any tool runs.
[[ ${#SLUG} -le 64 && $SLUG =~ ^[a-z0-9]([a-z0-9-]*[a-z0-9])?$ ]] || die "--slug needs the port's short name (lower-case letters, digits, internal -, <=64 chars)"
case $SLUG in
  con | prn | aux | nul | com[0-9] | lpt[0-9]) die "--slug '$SLUG' is a reserved Windows device name" ;;
esac
[ -f "$MANIFEST" ] || die "--manifest needs the AndroidManifest.xml (got '${MANIFEST}')"
[ -n "$VNAME" ] || die "--version-name (or VERSION_NAME) is not set"
[[ $VCODE =~ ^[1-9][0-9]{0,9}$ ]] && [ "$VCODE" -le 2100000000 ] || die "--version-code needs a number from 1 to 2100000000 (got '${VCODE}')"
[ -n "$OUT" ] || die "--out needs a folder of its own"
[ ! -L "$OUT" ] || die "--out $OUT must not be a symlink"
[ ${#LIBS[@]} -gt 0 ] || die "no library: --lib FILE.so or --libs DIR"
for f in "${LIBS[@]}"; do [ -f "$f" ] || die "the library $f is not there"; done
for d in "$JAVA" "$RES" "$ASSETS" "$LICENSES"; do [ -z "$d" ] || [ -d "$d" ] || die "$d is not a folder"; done
[ -z "$LICENSE" ] || [ -f "$LICENSE" ] || die "--license $LICENSE is not there"
# --out is emptied later, so only a folder that is empty, missing, or one this script made.
MARK=.universal-apk-out
if [ -e "$OUT" ]; then
  [ -d "$OUT" ] || die "--out $OUT is a file"
  [ -z "$(ls -A "$OUT")" ] || [ -f "$OUT/$MARK" ] || die "--out $OUT holds files this script did not make; give it a folder of its own"
fi

# Safely reads HANGAR_ANDROID_{KEYSTORE,KEYSTORE_PASS,KEY_ALIAS} from $1 without executing shell code,
# preserving any values already exported in the caller's environment.
load_hangar_env_file() {
  local env_file=$1 line k v
  [ ! -L "$env_file" ] || die "refusing symlinked Hangar env file $env_file"
  while IFS= read -r line || [ -n "$line" ]; do
    line=${line%$'\r'}
    line="${line#"${line%%[![:space:]]*}"}"
    line="${line%"${line##*[![:space:]]}"}"
    [ -z "$line" ] && continue
    case $line in \#*) continue ;; esac
    case $line in
      export[[:space:]]*)
        line=${line#export}
        line="${line#"${line%%[![:space:]]*}"}" ;;
    esac
    case $line in *=*) ;; *) die "invalid line in $env_file (expected KEY=VALUE)" ;; esac
    k=${line%%=*}
    v=${line#*=}
    k="${k%"${k##*[![:space:]]}"}"
    v="${v#"${v%%[![:space:]]*}"}"
    v="${v%"${v##*[![:space:]]}"}"
    case $v in
      \"*)
        local inner=${v#\"}
        case $inner in *\"*) ;; *) die "unterminated double-quoted value in $env_file" ;; esac
        local tail=${inner#*\"}
        inner=${inner%%\"*}
        tail="${tail#"${tail%%[![:space:]]*}"}"
        case $tail in "" | \#*) ;; *) die "unexpected trailing characters in $env_file" ;; esac
        v=$inner
        case $v in *'$'* | *'`'*) die "shell expansion is not permitted in $env_file" ;; esac ;;
      \'*)
        local inner=${v#\'}
        case $inner in *\'*) ;; *) die "unterminated single-quoted value in $env_file" ;; esac
        local tail=${inner#*\'}
        inner=${inner%%\'*}
        tail="${tail#"${tail%%[![:space:]]*}"}"
        case $tail in "" | \#*) ;; *) die "unexpected trailing characters in $env_file" ;; esac
        v=$inner ;;
      *)
        case $v in *[[:space:]]\#*) v=${v%%[[:space:]]\#*} ;; esac
        v="${v%"${v##*[![:space:]]}"}"
        case $v in *'$'* | *'`'* | *';'* | *'|'* | *'&'*) die "shell expansion is not permitted in $env_file" ;; esac ;;
    esac
    case $k in
      HANGAR_ANDROID_KEYSTORE)
        case $v in *'$'* | *'`'* | *';'*) die "shell expansion is not permitted in HANGAR_ANDROID_KEYSTORE" ;; esac
        [ -n "${HANGAR_ANDROID_KEYSTORE:-}" ] || HANGAR_ANDROID_KEYSTORE=$v ;;
      HANGAR_ANDROID_KEYSTORE_PASS)
        [ -n "${HANGAR_ANDROID_KEYSTORE_PASS:-}" ] || HANGAR_ANDROID_KEYSTORE_PASS=$v ;;
      HANGAR_ANDROID_KEY_ALIAS)
        case $v in -* | *'$'* | *'`'* | *';'*) die "invalid HANGAR_ANDROID_KEY_ALIAS in $env_file" ;; esac
        [ -n "${HANGAR_ANDROID_KEY_ALIAS:-}" ] || HANGAR_ANDROID_KEY_ALIAS=$v ;;
    esac
  done < "$env_file"
}

# The signing key (priority: <SLUG>_ANDROID_KEYSTORE -> shared Hangar release keystore -> per-app keystore).
VAR=$(printf '%s' "$SLUG" | tr '[:lower:]-' '[:upper:]_')_ANDROID
KEY_VAR=${VAR}_KEYSTORE
PASS_VAR=${VAR}_KEYSTORE_PASS
ALIAS_VAR=${VAR}_KEY_ALIAS
SHARED_KEY_DIR=""
if [ -n "${XDG_CONFIG_HOME:-}" ]; then
  SHARED_KEY_DIR="$XDG_CONFIG_HOME/craft-launcher/keys"
else
  case "$NDK_HOST" in
    windows-*)
      if [ -n "${APPDATA:-}" ]; then
        _apk_appdata=$APPDATA
        command -v cygpath > /dev/null 2>&1 && _apk_appdata=$(cygpath -u "$_apk_appdata")
        [ -f "$_apk_appdata/craft-launcher/keys/android-release.keystore" ] && SHARED_KEY_DIR="$_apk_appdata/craft-launcher/keys"
      fi
      if [ -z "$SHARED_KEY_DIR" ] && [ -n "${USERPROFILE:-}" ]; then
        _apk_prof=$USERPROFILE
        command -v cygpath > /dev/null 2>&1 && _apk_prof=$(cygpath -u "$_apk_prof")
        [ -f "$_apk_prof/.config/craft-launcher/keys/android-release.keystore" ] && SHARED_KEY_DIR="$_apk_prof/.config/craft-launcher/keys"
      fi ;;
    darwin-*)
      if [ ! -f "$HOME/.config/craft-launcher/keys/android-release.keystore" ] && [ -f "$HOME/Library/Application Support/craft-launcher/keys/android-release.keystore" ]; then
        SHARED_KEY_DIR="$HOME/Library/Application Support/craft-launcher/keys"
      fi ;;
  esac
  [ -n "$SHARED_KEY_DIR" ] || SHARED_KEY_DIR="$HOME/.config/craft-launcher/keys"
fi
if [ -n "${!KEY_VAR:-}" ]; then
  KEY=${!KEY_VAR}
  [ ! -L "$KEY" ] || die "refusing symlinked signing key $KEY"
  [ -f "$KEY" ] || die "$KEY_VAR names $KEY, which is not there"
  export UNIVERSAL_APK_KEY_PASS=${!PASS_VAR:-android}
  KEY_ALIAS=${!ALIAS_VAR:-debug}
elif [ -L "$SHARED_KEY_DIR/android-release.keystore" ] || [ -f "$SHARED_KEY_DIR/android-release.keystore" ]; then
  [ ! -L "$SHARED_KEY_DIR/android-release.keystore" ] || die "refusing symlinked Hangar release keystore"
  if [ -L "$SHARED_KEY_DIR/android-release.env" ] || [ -f "$SHARED_KEY_DIR/android-release.env" ]; then
    load_hangar_env_file "$SHARED_KEY_DIR/android-release.env"
  fi
  KEY=${HANGAR_ANDROID_KEYSTORE:-$SHARED_KEY_DIR/android-release.keystore}
  [ ! -L "$KEY" ] || die "refusing symlinked Hangar signing key $KEY"
  [ -f "$KEY" ] || die "HANGAR_ANDROID_KEYSTORE names $KEY, which is not there"
  export UNIVERSAL_APK_KEY_PASS=${!PASS_VAR:-${HANGAR_ANDROID_KEYSTORE_PASS:-android}}
  KEY_ALIAS=${!ALIAS_VAR:-${HANGAR_ANDROID_KEY_ALIAS:-hangar-release}}
else
  case "$NDK_HOST" in
    darwin-*) KEYDIR="$HOME/Library/Application Support/$SLUG-universal" ;;
    windows-*)
      [ -n "${APPDATA:-}" ] || die "APPDATA is not set"
      KEYDIR=$APPDATA/$SLUG-universal
      command -v cygpath > /dev/null 2>&1 && KEYDIR=$(cygpath -u "$KEYDIR") ;;
    *) KEYDIR=${XDG_CONFIG_HOME:-$HOME/.config}/$SLUG-universal ;;
  esac
  KEY=$KEYDIR/android.keystore
  [ ! -L "$KEY" ] || die "refusing symlinked signing key $KEY"
  export UNIVERSAL_APK_KEY_PASS=${!PASS_VAR:-android}
  KEY_ALIAS=${!ALIAS_VAR:-debug}
fi

if [ -f "$KEY" ]; then
  android_preflight
else
  [ $NEW_KEY = 1 ] || die "no signing key at $KEY. If the phones already have this app, put its key there (or set $KEY_VAR); a new key cannot update them. Only for a first build: --new-key."
  android_preflight --keytool
  mkdir -p "$(dirname "$KEY")"
  chmod 700 "$(dirname "$KEY")" 2> /dev/null || true
  keytool -genkeypair -keystore "$KEY" -storepass:env UNIVERSAL_APK_KEY_PASS -keypass:env UNIVERSAL_APK_KEY_PASS \
    -alias "$KEY_ALIAS" -keyalg RSA -keysize 2048 -validity 10000 -dname "CN=$SLUG-universal debug" > /dev/null 2>&1 ||
    { rm -f "$KEY"; die "keytool could not make the signing key $KEY"; }
  chmod 600 "$KEY" 2> /dev/null || true
  echo "== a new signing key: $KEY. An APK signed with it cannot be installed over one signed with another key"
  echo "   (only an uninstall, which removes the game and the saves). Back this file up."
fi

# The output folder, emptied now that everything is checked.
rm -rf "$OUT"
mkdir -p "$OUT/lib/arm64-v8a"
: > "$OUT/$MARK"

echo "== package $SLUG.apk, version $VNAME ($VCODE)"
for f in "${LIBS[@]}"; do
  if [ $STRIP = 1 ]; then
    "$NDK_BIN/llvm-strip$EXE" --strip-unneeded -o "$OUT/lib/arm64-v8a/$(basename "$f")" "$f"
  else
    cp "$f" "$OUT/lib/arm64-v8a/"
  fi
done
if [ $CXX_SHARED = 1 ]; then
  cp "$NDK_BIN/../sysroot/usr/lib/aarch64-linux-android/libc++_shared.so" "$OUT/lib/arm64-v8a/"
fi

ZIP_CODE=(lib)
if [ -n "$JAVA" ]; then
  SOURCES=()
  while IFS= read -r -d '' f; do SOURCES+=("$f"); done < <(find "$JAVA" -name '*.java' -print0 | sort -z)
  [ ${#SOURCES[@]} -gt 0 ] || die "--java $JAVA holds no .java file"
  mkdir -p "$OUT/classes"
  javac -nowarn -Xlint:-options -source 8 -target 8 -bootclasspath "$ANDROID_JAR" \
    -classpath "$ANDROID_BT/core-lambda-stubs.jar" -d "$OUT/classes" "${SOURCES[@]}"
  CLASSES=()
  while IFS= read -r -d '' f; do CLASSES+=("$f"); done < <(find "$OUT/classes" -name '*.class' -print0 | sort -z)
  "$ANDROID_BT/d8$BAT" --release --min-api "$ANDROID_MIN_API" --lib "$ANDROID_JAR" --output "$OUT" "${CLASSES[@]}"
  ZIP_CODE+=(classes.dex)
fi

LINK=(-o "$OUT/base.apk" --manifest "$MANIFEST" -I "$ANDROID_JAR")
if [ -n "$RES" ]; then
  "$ANDROID_BT/aapt2$EXE" compile --dir "$RES" -o "$OUT/res.zip"
  LINK+=("$OUT/res.zip")
fi
"$ANDROID_BT/aapt2$EXE" link "${LINK[@]}" --version-name "$VNAME" --version-code "$VCODE" --replace-version

mkdir -p "$OUT/assets"
[ -z "$ASSETS" ] || cp -R "$ASSETS/." "$OUT/assets/"
if [ -n "$LICENSE$LICENSES" ] || [ $CXX_SHARED = 1 ]; then
  mkdir -p "$OUT/assets/licenses"
  [ -z "$LICENSES" ] || cp -R "$LICENSES/." "$OUT/assets/licenses/"
  [ -z "$LICENSE" ] || cp "$LICENSE" "$OUT/assets/licenses/LICENSE.txt"
  [ $CXX_SHARED = 0 ] || cp "$ANDROID_NDK/NOTICE.toolchain" "$OUT/assets/licenses/NOTICE-ndk-toolchain.txt"
fi

(cd "$OUT" && zip -q -r base.apk "${ZIP_CODE[@]}" && if [ -n "$(ls -A assets)" ]; then zip -q -r -0 base.apk assets; fi)
"$ANDROID_BT/zipalign$EXE" -f -P 16 4 "$OUT/base.apk" "$OUT/aligned.apk"
"$ANDROID_BT/apksigner$BAT" sign --ks "$KEY" --ks-key-alias "$KEY_ALIAS" --ks-pass env:UNIVERSAL_APK_KEY_PASS \
  --key-pass env:UNIVERSAL_APK_KEY_PASS --out "$OUT/$SLUG.apk" "$OUT/aligned.apk"
ls -la "$OUT/$SLUG.apk"
