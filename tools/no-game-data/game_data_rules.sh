# SPDX-License-Identifier: MIT
# From iannitram/ACNH-Universal tools/game_data_rules.sh at b7cc8f74405e32454a227ebd36d80239091b688a, split into rule
# families (rules-<family>.sh) with a per-repo settings file. Sourced by check_no_game_data.sh and
# check_release_files.sh, never run on its own. bash 3.2 safe.
#
# Settings: the file $NO_GAME_DATA_CONF names, else no-game-data.conf at the repo root (no-game-data.conf.example
# has every key). With no file, every family loads and nothing is allowed. $NO_GAME_DATA_FAMILIES (space-separated)
# overrides the file's families line.

ngd_dir=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)
ngd_root=$(git rev-parse --show-toplevel 2>/dev/null || pwd)
ngd_families="switch ps4"
ngd_allow=()
ngd_release_allow=()
ngd_refuse=()
ngd_conf=${NO_GAME_DATA_CONF:-$ngd_root/no-game-data.conf}
if [ -n "${NO_GAME_DATA_CONF:-}" ] && [ ! -f "$NO_GAME_DATA_CONF" ]; then
  echo "no settings file at $NO_GAME_DATA_CONF" >&2; return 2
fi
if [ -f "$ngd_conf" ]; then
  while IFS= read -r ngd_line || [ -n "$ngd_line" ]; do
    ngd_line=${ngd_line%$'\r'}
    case "$ngd_line" in ''|'#'*) continue ;; esac
    ngd_key=${ngd_line%%:*}
    ngd_val=${ngd_line#*:}
    ngd_val=${ngd_val#"${ngd_val%%[![:space:]]*}"}
    ngd_val=${ngd_val%"${ngd_val##*[![:space:]]}"}
    if [ "$ngd_key" = "$ngd_line" ] || [ -z "$ngd_val" ]; then
      echo "$ngd_conf: not a 'key: value' line: $ngd_line" >&2; return 2
    fi
    case "$ngd_key" in
      families) ngd_families=$ngd_val ;;
      allow) ngd_allow+=("$ngd_val") ;;
      release-allow) ngd_release_allow+=("$ngd_val") ;;
      refuse) ngd_refuse+=("$ngd_val") ;;
      *) echo "$ngd_conf: unknown key: $ngd_key" >&2; return 2 ;;
    esac
  done < "$ngd_conf"
fi
ngd_families=${NO_GAME_DATA_FAMILIES:-$ngd_families}
for ngd_f in $ngd_families; do
  case "$ngd_f" in *[!a-z0-9]*) echo "bad rule family name: $ngd_f" >&2; return 2 ;; esac
  [ -f "$ngd_dir/rules-$ngd_f.sh" ] || { echo "no rules for the family: $ngd_f" >&2; return 2; }
  # shellcheck source=/dev/null
  . "$ngd_dir/rules-$ngd_f.sh" || return 2
done

# The path rules over every loaded family: a lowercased path with a leading "/", 0 when refused.
game_data_ext_blocked() {
  local fam
  for fam in $ngd_families; do "rules_${fam}_ext" "$1" && return 0; done
  return 1
}
game_data_dir_blocked() {
  local fam
  for fam in $ngd_families; do "rules_${fam}_dir" "$1" && return 0; done
  return 1
}
# A file to read: prints the reason and returns 0 when a family refuses its content.
game_data_content_blocked() {
  local fam
  for fam in $ngd_families; do "rules_${fam}_content" "$1" && return 0; done
  return 1
}
# The settings' refuse lines, matched against the lowercased path with a leading "/".
game_data_refused() {
  local p
  for p in "${ngd_refuse[@]}"; do
    case "$1" in $p) return 0 ;; esac
  done
  return 1
}
# `ngd_allowed <path> <pattern>...`: 0 when an allow pattern matches the path as named (case counts). A * stays in one
# folder: the path must have as many "/" as the pattern, so fonts/*.ttf never passes fonts/sub/a.ttf.
ngd_allowed() {
  local path=$1 p ps pp
  shift
  pp=${path//[!\/]/}
  for p in "$@"; do
    ps=${p//[!\/]/}
    [ "${#ps}" = "${#pp}" ] || continue
    case "$path" in $p) return 0 ;; esac
  done
  return 1
}
