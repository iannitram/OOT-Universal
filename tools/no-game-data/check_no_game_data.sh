#!/usr/bin/env bash
# SPDX-License-Identifier: MIT
# From iannitram/ACNH-Universal tools/check_no_game_data.sh at b7cc8f74405e32454a227ebd36d80239091b688a, made
# game-neutral: the allowed files and the rule families come from the repo's no-game-data.conf.
# Refuses to let game data, keys or recompiled code into a commit. Install it as the pre-commit hook:
#   ln -s ../../tools/no-game-data/check_no_game_data.sh .git/hooks/pre-commit
# usage: check_no_game_data.sh            the staged files (the hook)
#        check_no_game_data.sh --tracked  every tracked file (CI)
# Refuses the families' folders and file types, archives and data blobs, the settings' refuse lines, any binary blob
# the settings don't allow, and the families' content rules (recompiled code, key material).
mode=staged
case "${1:-}" in
  '') ;;
  --tracked) mode=tracked ;;
  *) echo "usage: $0 [--tracked]" >&2; exit 2 ;;
esac
# Find the rules beside this script, through the hook symlink if there is one (before the cd below).
self=${BASH_SOURCE[0]}
while [ -L "$self" ]; do
  link=$(readlink "$self")
  case "$link" in /*) self=$link ;; *) self=$(dirname "$self")/$link ;; esac
done
rules=$(cd "$(dirname "$self")" && pwd -P)/game_data_rules.sh
cd "$(git rev-parse --show-toplevel)" || exit 1
# shellcheck source=templates/tools/no-game-data/game_data_rules.sh
. "$rules" || exit 2
paths() {
  if [ "$mode" = tracked ]; then
    git -c core.quotePath=false ls-files -z
  else
    git -c core.quotePath=false diff --cached --name-only -z --diff-filter=ACMR
  fi
}
bad=0
while IFS= read -r -d '' f; do
  lf=/$(printf '%s' "$f" | tr '[:upper:]' '[:lower:]')  # (macOS ships bash 3.2: no ${f,,}); the leading / anchors the rules
  if game_data_dir_blocked "$lf"; then
    echo "BLOCKED (game folder, recompiled code or local-only folder): $f"; bad=1; continue
  fi
  allowed=0
  ngd_allowed "$f" "${ngd_allow[@]}" && allowed=1
  if [ $allowed = 0 ]; then
    if game_data_ext_blocked "$lf" || game_data_refused "$lf"; then
      echo "BLOCKED (game/derived file type): $f"; bad=1; continue
    fi
    # Archives and data blobs never go into a commit (a release may carry its own, so the release check skips these).
    case "$lf" in
      *.dat|*.zip|*.7z) echo "BLOCKED (archive or data blob): $f"; bad=1; continue ;;
    esac
  fi
  # A path git lists that is not a file or a symlink cannot be scanned: refuse it, never skip it.
  if [ ! -f "$f" ]; then
    if [ -L "$f" ]; then continue; fi  # a symlink's own name passed the rules above; its target is not a listed file
    echo "BLOCKED (cannot read the path as a file): $f"; bad=1; continue
  fi
  if [ $allowed = 0 ] && [ "$(head -c 8000 "$f" | LC_ALL=C tr -d '\000' | wc -c)" -ne "$(head -c 8000 "$f" | wc -c)" ]; then
    echo "BLOCKED (binary content): $f"; bad=1; continue
  fi
  if why=$(game_data_content_blocked "$f"); then
    echo "BLOCKED ($why): $f"; bad=1; continue
  fi
done < <(paths)
if [ $bad = 0 ]; then echo "ok: no game data $mode"; else echo "commit refused"; exit 1; fi
