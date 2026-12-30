#!/usr/bin/env bash
# SPDX-License-Identifier: MIT
# iannitram/universal-libs templates/android/tools/check_android_app.sh, cut down from iannitram/ACNH-Universal
# tests/android_app_check.sh at b7cc8f74405e32454a227ebd36d80239091b688a (MIT) to the game-neutral checks.
# Lints a port's Android manifest and res/ against templates/android; README.md lists the checks.
# usage: check_android_app.sh --manifest FILE --res DIR --package NAME --launcher CLASS [--game-dir DIR]
#            [--allow-browsable CLASS]... [--allow-permission NAME]... [--allow-service CLASS]...
# Needs Python 3: python3 by default, or set PYTHON (PYTHON="py -3" on Windows without python3).
set -euo pipefail

# shellcheck disable=SC2086 # PYTHON may carry arguments ("py -3")
exec ${PYTHON:-python3} - "$@" <<'PY'
import argparse
import os
import re
import sys
import xml.etree.ElementTree as ET

A = "{http://schemas.android.com/apk/res/android}"
# Keep these equal to universal_android::CONFIG_CHANGES and MAX_ASPECT: crates/android's tests compare them.
CONFIG_CHANGES = "orientation|keyboardHidden|keyboard|screenSize|screenLayout|smallestScreenSize|uiMode|density|navigation"
MAX_ASPECT = "3.0"
# Save-relay's download and sync run as a background service with a notification. An app from this template asks
# for none of that; a port that takes save-relay's pieces lets each permission in by name.
DENIED = {"android.permission." + p for p in (
    "FOREGROUND_SERVICE", "FOREGROUND_SERVICE_DATA_SYNC", "POST_NOTIFICATIONS", "RECEIVE_BOOT_COMPLETED",
    "RUN_USER_INITIATED_JOBS", "WAKE_LOCK", "ACCESS_NETWORK_STATE")}
# Shared storage breaks the private-storage rule; no flag lets it in.
NEVER = {"android.permission.MANAGE_EXTERNAL_STORAGE"}
MAIN, LAUNCHER = "android.intent.action.MAIN", "android.intent.category.LAUNCHER"
BROWSABLE = "android.intent.category.BROWSABLE"

p = argparse.ArgumentParser(prog="check_android_app.sh")
p.add_argument("--manifest", required=True)
p.add_argument("--res", required=True)
p.add_argument("--package", required=True)
p.add_argument("--launcher", required=True, help="the launcher activity's full class name")
p.add_argument("--game-dir", default="game")
p.add_argument("--allow-browsable", action="append", default=[], metavar="CLASS")
p.add_argument("--allow-permission", action="append", default=[], metavar="NAME")
p.add_argument("--allow-service", action="append", default=[], metavar="CLASS")
a = p.parse_args()
errors = []


def xml_res(ref, what):
    m = re.fullmatch(r"@xml/(\w+)", ref or "")
    path = m and os.path.join(a.res, "xml", m.group(1) + ".xml")
    if not path or not os.path.isfile(path):
        errors.append(f"{what}: {ref!r} is not a file under {a.res}/xml")
        return None
    return ET.parse(path).getroot()


def meta(el, name):
    for m in el.findall("meta-data"):
        if m.get(A + "name") == name:
            return m
    return None


files = [a.manifest] + [os.path.join(d, f) for d, _, fs in os.walk(a.res) for f in fs if f.endswith(".xml")]
for path in files:
    with open(path, encoding="utf-8") as f:
        left = sorted(set(re.findall(r"@[A-Z][A-Z_]*@", f.read())))
    if left:
        errors.append(f"{path}: not rendered, still holds {', '.join(left)}")

root = ET.parse(a.manifest).getroot()
app = root.find("application")
if app is None:
    sys.exit("manifest: no <application>")
if root.get("package") != a.package:
    errors.append(f"manifest: package is {root.get('package')!r}, expected {a.package!r}")

# Private storage: no backup, no legacy or all-files storage, and the game folder excluded from both copies.
if app.get(A + "allowBackup") != "false":
    errors.append('manifest: android:allowBackup must be "false"')
if app.get(A + "requestLegacyExternalStorage") == "true":
    errors.append("manifest: requestLegacyExternalStorage breaks the private-storage rule")
rules = xml_res(app.get(A + "dataExtractionRules"), "android:dataExtractionRules")
for section in ("cloud-backup", "device-transfer") if rules is not None else ():
    el = rules.find(section)
    if el is None or not any(e.get("domain") == "file" and (e.get("path") or "").rstrip("/") == a.game_dir
                             for e in el.findall("exclude")):
        errors.append(f"data extraction rules: <{section}> must exclude domain=\"file\" path=\"{a.game_dir}\"")

perms = {u.get(A + "name") for u in root.findall("uses-permission")}
for perm in sorted(perms & NEVER):
    errors.append(f"manifest: {perm} breaks the private-storage rule")
for perm in sorted((perms & DENIED) - set(a.allow_permission)):
    errors.append(f"manifest: {perm} is save-relay's; pass --allow-permission {perm} if the port takes it")
for svc in app.findall("service"):
    if svc.get(A + "name") not in a.allow_service:
        errors.append(f"manifest: service {svc.get(A + 'name')} is not in the template; pass --allow-service to keep it")

acts = {act.get(A + "name"): act for act in app.findall("activity")}
launchers, shortcut_owners = [], []
for name, act in acts.items():
    for f in act.findall("intent-filter"):
        actions = {x.get(A + "name") for x in f.findall("action")}
        cats = {x.get(A + "name") for x in f.findall("category")}
        if MAIN in actions and LAUNCHER in cats:
            launchers.append(name)
        if BROWSABLE in cats and name not in a.allow_browsable:
            errors.append(f"manifest: {name} holds a BROWSABLE filter; pass --allow-browsable {name} if it must")
    if meta(act, "android.app.shortcuts") is not None:
        shortcut_owners.append(name)
if launchers != [a.launcher]:
    errors.append(f"manifest: the one MAIN/LAUNCHER activity must be {a.launcher}, got {launchers!r}")
if shortcut_owners not in ([], [a.launcher]):
    errors.append(f"manifest: android.app.shortcuts belongs on {a.launcher} only, got {shortcut_owners!r}")
if shortcut_owners:
    shortcuts = xml_res(meta(acts[shortcut_owners[0]], "android.app.shortcuts").get(A + "resource"), "shortcuts")
    for i in shortcuts.iter("intent") if shortcuts is not None else ():
        if (i.get(A + "targetPackage"), i.get(A + "targetClass")) != (a.package, a.launcher):
            errors.append(f"shortcuts: every shortcut must target {a.package}/{a.launcher}")

native = acts.get("android.app.NativeActivity")
if native is None:
    errors.append("manifest: no android.app.NativeActivity")
else:
    if native.get(A + "exported") != "false":
        errors.append('manifest: NativeActivity must be android:exported="false"')
    if native.get(A + "resizeableActivity") != "true":
        errors.append('manifest: NativeActivity must be android:resizeableActivity="true"')
    aspect = meta(native, "android.max_aspect")
    if aspect is None or aspect.get(A + "value") != MAX_ASPECT:
        errors.append(f"manifest: NativeActivity needs android.max_aspect {MAX_ASPECT}")
    lib = meta(native, "android.app.lib_name")
    if lib is None or not lib.get(A + "value"):
        errors.append("manifest: NativeActivity needs android.app.lib_name")
for name in (a.launcher, "android.app.NativeActivity"):
    if name in acts and acts[name].get(A + "configChanges") != CONFIG_CHANGES:
        errors.append(f"manifest: {name} configChanges must be {CONFIG_CHANGES}")

gm = meta(app, "android.game_mode_config")
gm = xml_res(gm.get(A + "resource") if gm is not None else None, "android.game_mode_config")
if gm is not None:
    for attr in ("allowGameDownscaling", "allowGameFpsOverride", "allowGameAngleDriver"):
        if gm.get(A + attr) != "false":
            errors.append(f"game_mode_config: android:{attr} must be \"false\": the runtime keeps its own targets")

if errors:
    sys.exit("check_android_app: " + "\ncheck_android_app: ".join(errors))
print(f"check_android_app: {a.package} OK (private storage, one launcher, shortcuts, NativeActivity, "
      "Game Mode, no save-relay permissions or services, no BROWSABLE filter)")
PY
