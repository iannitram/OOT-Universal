#!/usr/bin/env bash
# SPDX-License-Identifier: MIT
# From iannitram/ACNH-Universal tools/check_release_files.sh at b7cc8f74405e32454a227ebd36d80239091b688a, made
# game-neutral: the allowed paths and the rule families come from the repo's no-game-data.conf.
# The no-game-data check over a release's file list: reads one path per line on stdin (an archive listing, an
# AppDir's find output) and refuses game data, keys, packs, shaders, game folders and saves.
# usage: <list files> | check_release_files.sh
#        check_release_files.sh <list file>
# An empty list is refused too: a release with no files listed was not checked.
self=${BASH_SOURCE[0]}
while [ -L "$self" ]; do
  link=$(readlink "$self")
  case "$link" in /*) self=$link ;; *) self=$(dirname "$self")/$link ;; esac
done
# shellcheck source=templates/tools/no-game-data/game_data_rules.sh
. "$(cd "$(dirname "$self")" && pwd -P)/game_data_rules.sh" || exit 2
if [ $# -gt 0 ]; then
  [ -f "$1" ] || { echo "release refused: no file list at $1" >&2; exit 1; }
  exec < "$1"
fi
bad=0
count=0
while IFS= read -r f || [ -n "$f" ]; do
  f=${f%$'\r'}
  p=${f//\\//}
  p=${p#./}
  [ -n "$p" ] || continue
  count=$((count + 1))
  lf=/$(printf '%s' "$p" | tr '[:upper:]' '[:lower:]')
  if game_data_dir_blocked "$lf"; then
    echo "BLOCKED (game folder, recompiled code or saves): $f"; bad=1; continue
  fi
  # A Universal app's own game, save and backup folders never ship.
  case "$lf" in
    */game/*|*/device_save/*|*/backups/*|*/saves/*)
      echo "BLOCKED (game folder, recompiled code or saves): $f"; bad=1; continue ;;
  esac
  ngd_allowed "$p" "${ngd_release_allow[@]}" && continue
  if game_data_ext_blocked "$lf" || game_data_refused "$lf"; then
    echo "BLOCKED (game/derived file type): $f"; bad=1
  fi
done
if [ $count = 0 ]; then echo "release refused: the file list is empty" >&2; exit 1; fi
if [ $bad = 0 ]; then echo "ok: no game data in the release file list ($count files)"; else echo "release refused"; exit 1; fi
