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

    // The folder a picked tree names, or null when it is none: a tree from another provider (Downloads, a cloud
    // drive: "raw:/...", "msf:123", "downloads"), or an id whose path leaves its root. "primary:Games/X" is
    // <primaryRoot>/Games/X, "home:X" is <primaryRoot>/Documents/X, "7EFF-EC74:X" a memory card's /storage/7EFF-EC74/X.
    static String pathOf(String authority, String treeId, String primaryRoot) {
        if (!EXTERNAL_STORAGE.equals(authority) || treeId == null) return null;
        int colon = treeId.indexOf(':');
        String root = colon < 0 ? treeId : treeId.substring(0, colon), rest = colon < 0 ? "" : treeId.substring(colon + 1);
        if (!plainRelative(rest)) return null;
        String base;
        if (root.equals("primary")) base = trimSlash(primaryRoot);
        else if (root.equals("home")) base = trimSlash(primaryRoot) + "/Documents";
        else if (volumeId(root)) base = "/storage/" + root;
        else return null;
        return rest.isEmpty() ? base : base + "/" + rest;
    }

    // The document id that shows `path` in the system's file manager, or null when the path is not on shared storage
    // (the app's own folder, which no other app may open).
    static String documentIdOf(String path, String primaryRoot) {
        String root = trimSlash(primaryRoot);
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

    // A volume's file-system id: hex digits and dashes, at least one digit ("7EFF-EC74", or a longer UUID).
    static boolean volumeId(String id) {
        boolean digit = false;
        for (int i = 0; i < id.length(); i++) {
            char c = id.charAt(i);
            boolean hex = (c >= '0' && c <= '9') || (c >= 'a' && c <= 'f') || (c >= 'A' && c <= 'F');
            if (!hex && c != '-') return false;
            digit |= hex;
        }
        return digit;
    }

    // A relative path that stays inside its root: no "." or ".." part, no empty part, not absolute.
    static boolean plainRelative(String rest) {
        if (rest.isEmpty()) return true;
        for (String part : rest.split("/", -1))
            if (part.isEmpty() || part.equals(".") || part.equals("..")) return false;
        return true;
    }

    private static String trimSlash(String s) {
        while (s.endsWith("/")) s = s.substring(0, s.length() - 1);
        return s;
    }
}
