#!/usr/bin/env bash
# SPDX-License-Identifier: MIT
# From iannitram/ACNH-Universal tools/build_version.sh at commit b7cc8f74405e32454a227ebd36d80239091b688a
# (templates/LICENSE has the copyright lines). Copy it to <port>/tools/: it reads ../Cargo.toml and does not run in place.
#
# Computes the build version for every platform from git state, the workspace version and UNIVERSAL_RELEASE_VERSION:
# Android versionName/versionCode, iOS CFBundleShortVersionString/CFBundleVersion, and the desktop builds' version.
# Run it (prints three KEY=value lines) or source it (sets the three variables).
#
# Sets:
#   BASE_VER  - base semver without a leading 'v': the [workspace.package] version in ../Cargo.toml (0.0.0 only when
#               that is unreadable). A git-less source's BUILD_VERSION file, then UNIVERSAL_RELEASE_VERSION, win over it.
#   VNAME     - display version: clean <BASE_VER> when HEAD is tagged v<BASE_VER> and the tree is clean, or a clean
#               UNIVERSAL_RELEASE_VERSION; otherwise <BASE_VER>+<short-sha>[-dirty]
#   VCODE     - a rising integer for versionCode and CFBundleVersion:
#               (MAJOR*10000 + MINOR*100 + PATCH) * 1000 + COMMIT_COUNT when that base is above 0,
#               else 10000 + COMMIT_COUNT
#
# VCODE limits:
#   - MINOR and PATCH must be at most 99, or they spill into the next field.
#   - More than 999 commits spill into the PATCH digit (0.12.0 with 1029 commits gives 1201029, as 0.12.1 with 29).
#   - Android refuses a versionCode above 2100000000 (MAJOR 210 and up): the script fails there.
#   - The 0.0.0 fallback (10000 + commits) sorts above the codes of 0.0.1 to 0.0.9.
#
# UNIVERSAL_RELEASE_VERSION (the release workflow sets it, e.g. from the tag): v1.2.3 or 1.2.3 sets the base and gives a
# clean name; a pre-release such as 1.2.3-rc1 sets the base but keeps the +<sha> name; anything not starting with
# <digits>.<digits> (a dev run name) is ignored. A port that already has its own variable for this sets
# UNIVERSAL_RELEASE_VERSION from it, or renames it here and in tests/build_version_test.sh.
#
# Git is trusted only when ../ (the folder above this script's) is the top of a work tree. A source tarball without .git
# (git archive) may sit inside some other repository: there BASE_VER and the commit count come from a BUILD_VERSION file
# beside Cargo.toml (BASE_VER=... and COMMITS=... lines) and the short sha from a SOURCE file (the full commit sha),
# else the fallbacks 0.0.0 and 10000.
_bv_root=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)
_bv_top=$(git -C "$_bv_root" rev-parse --show-toplevel 2>/dev/null || true)
[ -z "$_bv_top" ] || _bv_top=$(cd "$_bv_top" 2>/dev/null && pwd -P || true)
_bv_git=0
[ "$_bv_top" = "$_bv_root" ] && _bv_git=1
_bv_g() { if [ "$_bv_git" = 1 ]; then git -C "$_bv_root" "$@"; else return 1; fi; }
_bv_file_ver=""
_bv_file_commits=""
if [ "$_bv_git" = 0 ] && [ -f "$_bv_root/BUILD_VERSION" ]; then
  _bv_file_ver=$(tr -d '\r' < "$_bv_root/BUILD_VERSION" | sed -n 's/^BASE_VER=//p' | head -n 1)
  _bv_file_commits=$(tr -d '\r' < "$_bv_root/BUILD_VERSION" | sed -n 's/^COMMITS=//p' | head -n 1)
  _bv_file_ver=${_bv_file_ver%%[-+]*}  # a pre-release suffix does not count (as for a checkout)
  [[ $_bv_file_ver =~ ^[0-9]+(\.[0-9]+){1,2}$ ]] || _bv_file_ver=""
  [[ $_bv_file_commits =~ ^[0-9]+$ ]] || _bv_file_commits=""
fi

# The base version is tracked in the repo: the workspace version in Cargo.toml ([workspace.package] version), the same
# in every clone, shallow or tagless or not. Git tags are never read for it (a clone may hold another remote's tags, or
# none). CR is stripped first, so a Windows checkout reads the same version. The awk program is the same as in
# check_release_tag.sh (tests/release_tag_test.sh checks that).
_bv_manifest=$( { tr -d '\r' < "$_bv_root/Cargo.toml"; } 2>/dev/null | awk '/^\[/{p=($0=="[workspace.package]")} p&&/^version[ \t]*=/{gsub(/^[^"]*"|".*$/,""); print; exit}' \
  2>/dev/null || true)
[[ $_bv_manifest =~ ^[0-9]+(\.[0-9]+){1,2}$ ]] || _bv_manifest=""
BASE_VER=${_bv_file_ver:-${_bv_manifest:-0.0.0}}

_bv_is_release=0
if [[ ${UNIVERSAL_RELEASE_VERSION:-} =~ ^v?[0-9]+\.[0-9]+ ]]; then
  BASE_VER=${UNIVERSAL_RELEASE_VERSION#v}
  # Keep a clean versionName only for an exact release version (no pre-release/dev suffix).
  if [[ $BASE_VER =~ ^[0-9]+\.[0-9]+(\.[0-9]+)?$ ]]; then
    _bv_is_release=1
  fi
elif [ "$BASE_VER" != 0.0.0 ] \
  && _bv_g describe --tags --exact-match --match "v$BASE_VER" HEAD >/dev/null 2>&1 \
  && _bv_g diff-index --quiet HEAD -- 2>/dev/null; then
  # HEAD carries the repo's own release tag, v<manifest version>.
  _bv_is_release=1
fi

_bv_sha=$(_bv_g rev-parse --short HEAD 2>/dev/null || true)
[ -n "$_bv_sha" ] || _bv_sha=$(head -c 7 "$_bv_root/SOURCE" 2>/dev/null || true)
_bv_sha=${_bv_sha:-unknown}
_bv_dirty=""
if [ "$_bv_git" = 1 ] && ! _bv_g diff-index --quiet HEAD -- 2>/dev/null; then
  _bv_dirty="-dirty"
fi

if [ "$_bv_is_release" = 1 ]; then
  VNAME=$BASE_VER
else
  VNAME="${BASE_VER%%+*}+${_bv_sha}${_bv_dirty}"
fi

_bv_core=${BASE_VER%%-*}
_bv_core=${_bv_core%%+*}
IFS=. read -r _bv_maj _bv_min _bv_pat <<<"$_bv_core"
_bv_maj=$(( 10#${_bv_maj:-0} ))
_bv_min=$(( 10#${_bv_min:-0} ))
_bv_pat=$(( 10#${_bv_pat:-0} ))
_bv_base_code=$(( _bv_maj * 10000 + _bv_min * 100 + _bv_pat ))
_bv_commits=$(_bv_g rev-list --count HEAD 2>/dev/null || echo "${_bv_file_commits:-0}")
_bv_commits=$(( 10#${_bv_commits:-0} ))

if [ "$_bv_base_code" -gt 0 ]; then
  VCODE=$(( _bv_base_code * 1000 + _bv_commits ))
else
  VCODE=$(( 10000 + _bv_commits ))
fi

if [ "$VCODE" -gt 2100000000 ]; then
  echo "build_version.sh: VCODE $VCODE for $BASE_VER is above Android's versionCode ceiling 2100000000" >&2
  if [ "${BASH_SOURCE[0]:-}" = "$0" ]; then exit 1; else return 1; fi
fi

if [ "${BASH_SOURCE[0]:-}" = "$0" ]; then
  printf 'BASE_VER=%s\nVNAME=%s\nVCODE=%s\n' "$BASE_VER" "$VNAME" "$VCODE"
fi
