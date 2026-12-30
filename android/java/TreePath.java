// SPDX-License-Identifier: MIT
// iannitram/universal-libs templates/android/java/TreePath.java. From iannitram/ACNH-Universal android/java Picker.java and Home.java (pathOf, openFolder) at b7cc8f74405e32454a227ebd36d80239091b688a
// (MIT, Copyright (c) 2026 BelmanteGu; Copyright (c) 2026 ACNHRecomp contributors), made one shared copy and fixed
// for trees that name no folder on a disk.
//
// A folder from the system folder picker as a path, and a path back to the document id that shows it. The same rule
// as universal-android's saf_tree_path and saf_document_id (crates/android/src/saf.rs); both are tested on the same
// cases. Plain Java with no Android classes, so tests/TreePathTest.java checks it on a computer: the caller passes
// the URI's authority and DocumentsContract.getTreeDocumentId(uri), and Environment.getExternalStorageDirectory().
package io.github.iannitram.oot_universal;

final class TreePath {
    private TreePath() {}

    // Android's external-storage documents provider: the only one whose trees are folders on a disk.
    static final String EXTERNAL_STORAGE = "com.android.externalstorage.documents";
    private static final int MAX_PATH_LEN = 4096;
    private static final int MAX_SEGMENT_LEN = 255;
    private static final int MIN_VOLUME_ID_LEN = 4;
    private static final int MAX_VOLUME_ID_LEN = 64;

    // The folder a picked tree names, or null when it is none: a tree from another provider (Downloads, a cloud
    // drive: "raw:/...", "msf:123", "downloads"), or an id whose path leaves its root. "primary:Games/X" is
    // <primaryRoot>/Games/X, "home:X" is <primaryRoot>/Documents/X, "7EFF-EC74:X" a memory card's /storage/7EFF-EC74/X.
    static String pathOf(String authority, String treeId, String primaryRoot) {
        if (!EXTERNAL_STORAGE.equals(authority) || treeId == null || treeId.isEmpty() || treeId.length() > MAX_PATH_LEN)
            return null;
        String normRoot = normalizePrimaryRoot(primaryRoot);
        if (normRoot == null) return null;
        int colon = treeId.indexOf(':');
        String root = colon < 0 ? treeId : treeId.substring(0, colon), rest = colon < 0 ? "" : treeId.substring(colon + 1);
        if (!plainRelative(rest)) return null;
        String base;
        if (root.equals("primary")) base = normRoot;
        else if (root.equals("home")) base = normRoot + "/Documents";
        else if (volumeId(root)) base = "/storage/" + root;
        else return null;
        return rest.isEmpty() ? base : base + "/" + rest;
    }

    // The document id that shows `path` in the system's file manager, or null when the path is not on shared storage
    // (the app's own folder, which no other app may open).
    static String documentIdOf(String path, String primaryRoot) {
        if (path == null || path.isEmpty() || path.length() > MAX_PATH_LEN || hasForbiddenChars(path)) return null;
        String root = normalizePrimaryRoot(primaryRoot);
        if (root == null) return null;
        if (path.equals(root)) return "primary:";
        if (path.startsWith(root + "/")) {
            String rest = path.substring(root.length() + 1);
            return plainRelative(rest) ? "primary:" + rest : null;
        }
        if (!path.startsWith("/storage/")) return null;
        String under = path.substring("/storage/".length());
        int slash = under.indexOf('/');
        String volume = slash < 0 ? under : under.substring(0, slash), rest = slash < 0 ? "" : under.substring(slash + 1);
        return volumeId(volume) && plainRelative(rest) ? volume + ":" + rest : null;
    }

    // A volume's file-system id: 4..=64 hex digits and internal single dashes, at least 4 hex digits ("7EFF-EC74", UUID).
    static boolean volumeId(String id) {
        if (id == null || id.length() < MIN_VOLUME_ID_LEN || id.length() > MAX_VOLUME_ID_LEN) return false;
        if (id.startsWith("-") || id.endsWith("-") || id.contains("--")) return false;
        int digits = 0;
        for (int i = 0; i < id.length(); i++) {
            char c = id.charAt(i);
            boolean hex = (c >= '0' && c <= '9') || (c >= 'a' && c <= 'f') || (c >= 'A' && c <= 'F');
            if (!hex && c != '-') return false;
            if (hex) digits++;
        }
        return digits >= 4;
    }

    // A relative path that stays inside its root: bounded length, no NUL/CR/LF/backslash/colon, no "." or "..", no empty part.
    static boolean plainRelative(String rest) {
        if (rest == null || rest.length() > MAX_PATH_LEN || hasForbiddenChars(rest)) return false;
        if (rest.isEmpty()) return true;
        for (String part : rest.split("/", -1))
            if (part.isEmpty() || part.length() > MAX_SEGMENT_LEN || part.equals(".") || part.equals(".."))
                return false;
        return true;
    }

    private static boolean hasForbiddenChars(String s) {
        for (int i = 0; i < s.length(); i++) {
            char c = s.charAt(i);
            if (c == '\\' || c == ':' || c == '\0' || c == '\r' || c == '\n') return true;
        }
        return false;
    }

    private static String normalizePrimaryRoot(String raw) {
        if (raw == null || raw.isEmpty() || raw.length() > MAX_PATH_LEN || hasForbiddenChars(raw)) return null;
        String root = trimSlash(raw);
        if (root.length() <= 1 || !root.startsWith("/")) return null;
        for (String seg : root.substring(1).split("/", -1))
            if (seg.isEmpty() || seg.equals(".") || seg.equals("..")) return null;
        return root;
    }

    private static String trimSlash(String s) {
        while (s.endsWith("/")) s = s.substring(0, s.length() - 1);
        return s;
    }
}
