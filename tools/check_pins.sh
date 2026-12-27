#!/usr/bin/env bash
# SPDX-License-Identifier: MIT
# From iannitram/ACNH-Universal tools/check_pins.sh at b7cc8f74405e32454a227ebd36d80239091b688a,
# made game-neutral for iannitram/universal-libs templates/tools/.
#
# Checks that what a port's build depends on is pinned, and pinned the same everywhere:
#   1. rust-toolchain.toml names an exact version, and every `toolchain:` in the workflows is that version;
#   2. every GitHub Action is pinned to a full commit SHA;
#   3. every cargo build, test, clippy, check and tree in the workflows and in tools/*.sh passes --locked;
#   4. tools/downloads.sha256 (if the port has one) is well formed, with one entry per URL;
#   5. tools/versions.env (if the port has one) is plain KEY=value lines, names each key once, and no
#      version in it is spelled out again in a workflow, a tools/*.sh script or a file in PIN_EXTRA_FILES.
# The script lives at <port>/tools/check_pins.sh and reads everything from the port's root.
# Run from anywhere: bash tools/check_pins.sh. Exit status 1 and one line per problem when something drifted.
#
# Knobs (set them in the environment, or change the defaults on the two lines below in the port's copy):
#   PIN_REQUIRED_KEYS  space-separated keys tools/versions.env must name, e.g. "EXAMPLE_TOOL EXAMPLE_LIBRARY".
#   PIN_EXTRA_FILES    space-separated files (from the port's root) also scanned for spelled-out versions,
#                      e.g. the Rust code that downloads the tools.
required_keys=${PIN_REQUIRED_KEYS:-}
extra_files=${PIN_EXTRA_FILES:-}
set -uo pipefail
shopt -s nullglob
cd "$(dirname "${BASH_SOURCE[0]}")/.."

fail=0
bad() { echo "check_pins: $*" >&2; fail=1; }

workflows=(.github/workflows/*.yml .github/workflows/*.yaml)
scripts=(tools/*.sh)

# 1. Rust toolchain
if [ ! -f rust-toolchain.toml ]; then
    bad "rust-toolchain.toml is missing at the repo root"
    channel=
else
    channel=$(sed -n 's/^channel *= *"\(.*\)"/\1/p' rust-toolchain.toml | tr -d '\r')
    if ! printf '%s' "$channel" | grep -Eq '^[0-9]+\.[0-9]+\.[0-9]+$'; then
        bad "rust-toolchain.toml channel must be an exact major.minor.patch version (got '${channel:-none}')"
    fi
fi
for f in "${workflows[@]}"; do
    while IFS= read -r v; do
        [ "$v" = "$channel" ] || bad "$f: toolchain $v differs from rust-toolchain.toml ($channel)"
    done < <(sed -n 's/^ *toolchain: *"\{0,1\}\([^"]*\)"\{0,1\} *$/\1/p' "$f" | tr -d '\r')
    # This assumes the toolchain comes from dtolnay/rust-toolchain: each of its steps must carry a
    # toolchain: input. A port that installs Rust another way changes this check.
    n_uses=$(grep -c 'dtolnay/rust-toolchain@' "$f")
    n_tc=$(grep -c '^ *toolchain: ' "$f")
    [ "$n_uses" -eq "$n_tc" ] || bad "$f: $n_uses dtolnay/rust-toolchain steps but $n_tc toolchain: inputs"
done

# 2. Actions by commit SHA
if [ ${#workflows[@]} -gt 0 ]; then
    unpinned=$(grep -Hn 'uses: ' "${workflows[@]}" | tr -d '\r' | grep -v 'uses: \./' \
        | grep -v 'uses: [^ @]*@[0-9a-f]\{40\}\( \|$\)')
    if [ -n "$unpinned" ]; then
        echo "$unpinned" >&2
        bad "an Action is not pinned to a full commit SHA"
    fi
fi

# 3. --locked
if [ $((${#workflows[@]} + ${#scripts[@]})) -gt 0 ]; then
    unlocked=$(grep -HEn '\bcargo (build|test|clippy|check|tree)\b' "${workflows[@]}" "${scripts[@]}" \
        | grep -v -e '--locked' -e '^[^:]*:[0-9]*: *#')
    if [ -n "$unlocked" ]; then
        echo "$unlocked" >&2
        bad "a cargo command lacks --locked"
    fi
fi

# 4. download checksums: '<sha256>  <https url>' per line; blank lines and lines starting with # are skipped
table=tools/downloads.sha256
if [ -f "$table" ]; then
    if ! tr -d '\r' < "$table" | awk '/^#/ { next } NF { if (NF != 2 || $1 !~ /^[0-9a-f]+$/ || length($1) != 64 || $2 !~ /^https:\/\//) exit 1 }'; then
        bad "$table has a line that is not '<sha256>  <https url>'"
    fi
    dups=$(tr -d '\r' < "$table" | awk '/^#/ { next } NF { print $2 }' | sort | uniq -d)
    [ -z "$dups" ] || bad "$table lists a URL twice: $dups"
fi

# 5. tool versions live in tools/versions.env only
vf=tools/versions.env
if [ -f "$vf" ]; then
    entries=$(tr -d '\r' < "$vf" | grep -v -e '^#' -e '^$')
    if ! printf '%s\n' "$entries" | awk 'NF { if ($0 !~ /^[A-Z0-9_]+=[A-Za-z0-9._-]+$/) exit 1 }'; then
        bad "$vf has a line that is not KEY=value"
    fi
    dupk=$(printf '%s\n' "$entries" | grep . | cut -d= -f1 | sort | uniq -d)
    [ -z "$dupk" ] || bad "$vf names a key twice: $dupk"
    for k in $required_keys; do
        printf '%s\n' "$entries" | grep -q "^$k=" || bad "$vf lacks $k"
    done
    # A version spelled out elsewhere would drift from the file: none may appear in CI, the scripts or the
    # extra files. Comment lines are skipped. Values under 3 characters are too generic to search for.
    scan=("${workflows[@]}" "${scripts[@]}")
    for f in $extra_files; do
        [ -f "$f" ] && scan+=("$f") || bad "PIN_EXTRA_FILES names $f, which does not exist"
    done
    while IFS== read -r k v; do
        [ -n "$k" ] && [ ${#v} -ge 3 ] || continue
        re="(^|[^0-9.])${v//./\.}([^0-9]|\.[^0-9]|$)"
        for f in "${scan[@]}"; do
            hits=$(grep -nE "$re" "$f" | grep -v -e '^[0-9]*: *#' -e '^[0-9]*: *//')
            if [ -n "$hits" ]; then
                echo "$hits" >&2
                bad "$f spells out $k=$v; read it from $vf"
            fi
        done
    done <<< "$entries"
fi

[ "$fail" -eq 0 ] && echo "check_pins: ok"
exit "$fail"
