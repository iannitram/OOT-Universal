#!/usr/bin/env bash
# SPDX-License-Identifier: MIT
# iannitram/universal-libs templates/android/tools/java_tests.sh, written for iannitram/universal-libs.
#
# Checks templates/android/java and templates/android/jni on a computer with a JDK (no Android SDK needed):
#   1. no game or port names in them, outside the lines that credit where the code came from;
#   2. the plain-Java classes (HomeArrival, TreePath, CpuFeatures, InputClassifier) and their tests in java/tests,
#      compiled with the placeholders filled in with a stand-in package and run.
# TextInput, Picker and NativeLib need android.jar and are compiled by the port's own build (build_apk.sh --java).
# usage: java_tests.sh            (from anywhere; CI runs it)
set -euo pipefail

here=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
package=org.example.universal.test

# 1. Names. A line that credits the source (it names the commit, or is a copyright line) may name it.
names='acnhrecomp|acnh|island|amiibo|nx::|relay|dropbox'
if hits=$(grep -rniE "$names" "$here/java" "$here/jni" | grep -vE 'b7cc8f74|Copyright \(c\)'); then
    printf 'java_tests.sh: game or port names in the templates:\n%s\n' "$hits" >&2
    exit 1
fi
if grep -rn 'loadLibrary("[^@]' "$here/java" >/dev/null; then
    printf 'java_tests.sh: a library name is written out; use @LIB@\n' >&2
    exit 1
fi

# 2. The plain-Java tests.
command -v javac >/dev/null && command -v java >/dev/null || {
    printf 'java_tests.sh: needs a JDK (javac and java on PATH)\n' >&2
    exit 2
}
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
src="$work/src/${package//.//}"
mkdir -p "$src" "$work/classes"
for f in HomeArrival TreePath CpuFeatures InputClassifier tests/HomeArrivalTest tests/TreePathTest tests/CpuFeaturesTest tests/InputClassifierTest; do
    sed -e "s|@PACKAGE@|$package|g" -e 's|@LIB@|example|g' "$here/java/$f.java" > "$src/$(basename "$f").java"
done
javac -encoding UTF-8 -nowarn -d "$work/classes" "$src"/*.java
for t in HomeArrivalTest TreePathTest CpuFeaturesTest InputClassifierTest; do
    java -cp "$work/classes" "$package.$t"
done
printf 'java_tests.sh: all passed\n'
