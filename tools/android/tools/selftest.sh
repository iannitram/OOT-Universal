#!/usr/bin/env bash
# SPDX-License-Identifier: MIT
# iannitram/universal-libs templates/android/tools/selftest.sh, written for iannitram/universal-libs.
# Renders the sample app, checks that it passes the lint, then breaks one rule at a time and checks the lint
# refuses each. CI runs this; so can anyone with bash and Python 3.
set -euo pipefail

here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
bash "$here/render.sh" "$tmp/app"

check() {
    bash "$here/check_android_app.sh" --manifest "$tmp/case/AndroidManifest.xml" --res "$tmp/case/res" \
        --package org.example.universal --launcher org.example.universal.Launcher "$@"
}
# case NAME pass|fail SED-SCRIPT-FOR-THE-MANIFEST [lint options]
case_() {
    local name=$1 want=$2 edit=$3 got=pass
    shift 3
    rm -rf "$tmp/case"
    cp -R "$tmp/app" "$tmp/case"
    [ -z "$edit" ] || sed -i -e "$edit" "$tmp/case/AndroidManifest.xml"
    check "$@" > "$tmp/out" 2>&1 || got=fail
    if [ "$got" != "$want" ]; then
        printf 'selftest: %s: lint said %s, expected %s\n' "$name" "$got" "$want" >&2
        cat "$tmp/out" >&2
        exit 1
    fi
    printf 'selftest: %s: %s, as expected\n' "$name" "$got"
}

case_ "the sample" pass ''
case_ "exported NativeActivity" fail 's|NativeActivity" android:exported="false"|NativeActivity" android:exported="true"|'
case_ "a download permission" fail 's|<uses-permission|<uses-permission android:name="android.permission.WAKE_LOCK"/>&|'
case_ "a download permission let in" pass 's|<uses-permission|<uses-permission android:name="android.permission.WAKE_LOCK"/>&|' \
    --allow-permission android.permission.WAKE_LOCK
case_ "all-files storage" fail 's|<uses-permission|<uses-permission android:name="android.permission.MANAGE_EXTERNAL_STORAGE"/>&|'
case_ "a BROWSABLE filter" fail 's|<category android:name="android.intent.category.LAUNCHER"/>|&<category android:name="android.intent.category.BROWSABLE"/>|'
case_ "a BROWSABLE filter let in" pass 's|<category android:name="android.intent.category.LAUNCHER"/>|&<category android:name="android.intent.category.BROWSABLE"/>|' \
    --allow-browsable org.example.universal.Launcher
case_ "a service" fail 's|</application>|<service android:name="org.example.Sync" android:exported="false"/>&|'
case_ "another game folder" fail '' --game-dir data
case_ "backup on" fail 's|android:allowBackup="false"|android:allowBackup="true"|'
case_ "another max_aspect" fail 's|android:value="3.0"|android:value="2.1"|'
case_ "short configChanges" fail 's#|uiMode|density|navigation"#"#'
case_ "an unrendered name" fail 's|package="org.example.universal"|package="@PACKAGE@"|'
case_ "a second launcher" fail 's|<meta-data android:name="android.app.lib_name"|<intent-filter><action android:name="android.intent.action.MAIN"/><category android:name="android.intent.category.LAUNCHER"/></intent-filter>&|'

repo_android=$(cd "$here/../../.." && pwd)/android
if [ -f "$repo_android/AndroidManifest.xml" ] && [ -d "$repo_android/res" ]; then
    bash "$here/check_android_app.sh" --manifest "$repo_android/AndroidManifest.xml" --res "$repo_android/res" \
        --package io.github.iannitram.oot_universal --launcher io.github.iannitram.oot_universal.Launcher \
        --game-dir oot-universal
fi
printf 'selftest: all cases OK\n'
