#!/usr/bin/env bash
# SPDX-License-Identifier: MIT
# iannitram/universal-libs templates/android/tools/render.sh, written for iannitram/universal-libs.
# Copies templates/android's manifest and res/ into OUT and fills in the port's names. With no options it
# renders the sample app the lint's self-test checks.
# usage: render.sh OUT [--package NAME] [--label TEXT] [--lib NAME] [--launcher CLASS] [--game-dir DIR]
set -euo pipefail

usage='usage: render.sh OUT [--package NAME] [--label TEXT] [--lib NAME] [--launcher CLASS] [--game-dir DIR]'
here=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
out=${1:?$usage}
shift
package=org.example.universal
label='Example Universal'
lib=example
launcher=org.example.universal.Launcher
game_dir=game
while [ $# -gt 0 ]; do
    [ $# -ge 2 ] || { printf '%s\n' "$usage" >&2; exit 2; }
    case $1 in
        --package) package=$2 ;;
        --label) label=$2 ;;
        --lib) lib=$2 ;;
        --launcher) launcher=$2 ;;
        --game-dir) game_dir=$2 ;;
        *) printf 'render.sh: unknown option %s\n%s\n' "$1" "$usage" >&2; exit 2 ;;
    esac
    shift 2
done
# The values go into sed replacements and XML attributes: refuse the characters that would break either.
for v in "$package" "$label" "$lib" "$launcher" "$game_dir"; do
    case $v in
        '' | *'|'* | *'&'* | *'\'* | *'<'* | *'"'*)
            printf 'render.sh: %s is empty or holds a character the template cannot take\n' "${v:-a value}" >&2
            exit 2 ;;
    esac
done

mkdir -p "$out"
(cd "$here" && find AndroidManifest.xml.in res -type f) | while IFS= read -r f; do
    dest="$out/${f%.in}"
    mkdir -p "$(dirname "$dest")"
    sed -e "s|@PACKAGE@|$package|g" -e "s|@LABEL@|$label|g" -e "s|@LIB@|$lib|g" \
        -e "s|@LAUNCHER_ACTIVITY@|$launcher|g" -e "s|@GAME_DIR@|$game_dir|g" "$here/$f" > "$dest"
done
printf 'render.sh: rendered %s for %s\n' "$out" "$package"
