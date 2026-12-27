# SPDX-License-Identifier: MIT
# From iannitram/ACNH-Universal tools/game_data_rules.sh and tools/check_no_game_data.sh at
# b7cc8f74405e32454a227ebd36d80239091b688a; the four font types from tools/game_data_rules.sh at d088071a.
# The Switch family of the no-game-data rules. Sourced by game_data_rules.sh, never run on its own. bash 3.2 safe.
# The path functions take a lowercased path with a leading "/" and return 0 when the path is refused.

# Game, dump, key, shader and pack file types, and font files: the game's own (.bfttf, .bfotf, .bffnt, .bcfnt) and any
# .ttf/.otf, which a repo's own licensed fonts pass only through an allow line.
rules_switch_ext() {
  case "$1" in
    *.nsp|*.xci|*.nsz|*.xcz|*.nca|*.nso|*.npdm|*.keys|*.tik|*.cert|*.spv|*.bin|*.bfsha|*.bntx|*.szs|*.zs|*.sarc|*.bfres|*.ttf|*.otf|*.bfttf|*.bfotf|*.bffnt|*.bcfnt|*.pack|*.pak|*.sav|*.byml|*.msbt|*.bars|*.bwav) return 0 ;;
  esac
  return 1
}

# Folders that hold game files, recompiled code or local-only material, at any depth.
rules_switch_dir() {
  case "$1" in
    */gen/*|*/exefs/*|*/romfs/*|*/aoc/*|*/private/*|*/refs/*) return 0 ;;
  esac
  return 1
}

# Takes a file to read; prints the reason and returns 0 when its content is refused.
rules_switch_content() {
  # Function bodies named after guest addresses, as the nx::CPU recompiler writes them.
  if grep -qE '^void (main|sdk|subsdk[0-9])_[0-9A-F]{8}\(nx::CPU' "$1"; then
    echo "recompiled game code"; return 0
  fi
  if grep -qiE '^(master_key|header_key|titlekek|key_area_key|aes_kek_generation)[_0-9a-z]* *= *[0-9a-f]{32}' "$1"; then
    echo "key material"; return 0
  fi
  return 1
}
