#!/usr/bin/env python3
# SPDX-License-Identifier: MIT
# From iannitram/potn-dev templates/universal/tools/stage_relay_pull.py (MIT here).
"""Stages what the app pulls at first start (docs/relay-pull.md) into save-relay's Dropbox app folder.

usage: python3 -I tools/stage_relay_pull.py <source folder> <app folder> <slug> <platform> [--skip GLOB ...]
  <source folder>  what Prepare made from my own game folder for this platform (links are followed)
  <app folder>     the local copy of save-relay's Dropbox app folder (Dropbox/Apps/<save-relay app>), which the
                   Dropbox client uploads; the app signs in to that same Dropbox app and can read only that folder
  <slug>           the repo name in lower case, e.g. acnh-universal
  <platform>       android, ios, mac, windows or linux
  --skip GLOB      leave out files the app already carries (e.g. mods/*)

Writes <app folder>/<slug>-game/<platform>/ with every file and manifest.json (each file's path, size, SHA-256),
the manifest last and the folder swapped in whole, so a half-copied folder is never taken for a finished one.
Only for my own Dropbox: never a shared or public link, never the repo, a release or CI.
"""
import fnmatch
import hashlib
import json
import os
import shutil
import sys

PLATFORMS = ("android", "ios", "mac", "windows", "linux")
JUNK = (".DS_Store", "Thumbs.db", "desktop.ini")
KEEP = ("user/", "config.ini", "logs/")  # the player's own files: the app never takes them from the relay


def sha256(path):
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for chunk in iter(lambda: f.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


def players(rel):
    """The player's own files, matched case-blind as the app does (tools/relay_pull.py)."""
    low = rel.lower()
    return any(low == k.rstrip("/") or low.startswith(k.rstrip("/") + "/") for k in KEEP)


def stage(src, app_folder, slug, platform, skip=()):
    if platform not in PLATFORMS:
        raise SystemExit(f"platform must be one of {', '.join(PLATFORMS)}")
    if not slug or slug != slug.lower() or "/" in slug:
        raise SystemExit("slug is the repo name in lower case, e.g. acnh-universal")
    if not os.path.isdir(src):
        raise SystemExit(f"missing source folder {src}")
    dest = os.path.join(app_folder, f"{slug}-game", platform)
    new, old = dest + ".new", dest + ".old"
    shutil.rmtree(new, ignore_errors=True)  # leftovers of an interrupted run would land in the manifest
    os.makedirs(new)
    files = []
    for root, dirs, names in os.walk(src, followlinks=True):
        dirs.sort()
        for name in sorted(names):
            full = os.path.join(root, name)
            rel = os.path.relpath(full, src).replace(os.sep, "/")
            if name in JUNK or rel.lower() == "manifest.json" or players(rel):
                continue
            if any(fnmatch.fnmatch(rel, g) for g in skip):
                continue
            out = os.path.join(new, *rel.split("/"))
            os.makedirs(os.path.dirname(out), exist_ok=True)
            shutil.copyfile(full, out)  # copyfile follows links: the relay holds real files
            files.append({"path": rel, "size": os.path.getsize(out), "sha256": sha256(out)})
    if not files:
        raise SystemExit(f"nothing to stage in {src}")
    files.sort(key=lambda f: f["path"])
    lower = [f["path"].lower() for f in files]
    clash = sorted({p for p in lower if lower.count(p) > 1})
    if clash:  # one file on the Mac, Windows and some Android storage: the app refuses such a list
        raise SystemExit(f"paths that differ only in case: {', '.join(clash)}")
    tmp = os.path.join(new, "manifest.json.tmp")
    with open(tmp, "w", encoding="utf-8") as f:
        json.dump({"version": 1, "files": files}, f, indent=0)
    os.replace(tmp, os.path.join(new, "manifest.json"))
    shutil.rmtree(old, ignore_errors=True)
    if os.path.isdir(dest):
        os.replace(dest, old)
    os.replace(new, dest)
    shutil.rmtree(old, ignore_errors=True)
    return dest, files


def main(argv):
    args, skip = [], []
    it = iter(argv[1:])
    for a in it:
        if a == "--skip":
            skip.append(next(it, ""))
        else:
            args.append(a)
    if len(args) != 4:
        print(__doc__.strip(), file=sys.stderr)
        return 2
    dest, files = stage(*args, skip=skip)
    print(f"{len(files)} files, {sum(f['size'] for f in files) / 1e9:.2f} GB in {dest}")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
