// SPDX-License-Identifier: MIT
// iannitram/universal-libs templates/android/java/tests/TreePathTest.java, written for iannitram/universal-libs.
//
// TreePath.java on the cases crates/android/src/saf.rs tests, so the Java and Rust rules stay one rule. Needs a JDK,
// not android.jar: templates/android/tools/java_tests.sh runs it.
package io.github.iannitram.oot_universal;

public class TreePathTest {
    private static final String ROOT = "/storage/emulated/0", EXT = TreePath.EXTERNAL_STORAGE;
    private static int failed;

    private static void eq(String want, String got, String what) {
        if (want == null ? got == null : want.equals(got)) return;
        failed++;
        System.err.println("FAILED: " + what + ": got " + got + ", want " + want);
    }

    private static void path(String id, String want) {
        eq(want, TreePath.pathOf(EXT, id, ROOT), "pathOf " + id);
    }

    private static void id(String path, String want) {
        eq(want, TreePath.documentIdOf(path, ROOT), "documentIdOf " + path);
    }

    public static void main(String[] args) {
        path("primary:", ROOT);
        path("primary", ROOT);
        path("primary:Games/Example", ROOT + "/Games/Example");
        path("primary:A/B/C d", ROOT + "/A/B/C d");
        path("home:", ROOT + "/Documents");
        path("home:Example", ROOT + "/Documents/Example");
        path("7EFF-EC74:Games", "/storage/7EFF-EC74/Games");
        path("7EFF-EC74:Games/Example", "/storage/7EFF-EC74/Games/Example");
        path("7EFF-EC74:", "/storage/7EFF-EC74");
        path("7EFF-EC74", "/storage/7EFF-EC74");
        path("0123abcd-89ef-4567-0123-456789abcdef:X", "/storage/0123abcd-89ef-4567-0123-456789abcdef/X");
        // Trees from other providers, and paths that leave their root.
        for (String none : new String[] {"raw:/storage/emulated/0/Download/Example", "msf:123", "msd:45", "downloads", "",
                                         ":Games", "-:Games", "-7EFF:Games", "7EFF-:Games", "7EFF--EC74:Games", "a:Games",
                                         "primary:../x", "primary:a/../../x", "7EFF-EC74:./x",
                                         "primary:/x", "primary:a//b", "primary:a\\b", "primary:..\\x",
                                         "primary:D:/secret", "primary::Games", "primary:Games\0evil",
                                         "PRIMARY:Games", "HOME:Example"})
            path(none, null);
        // Another provider's authority, invalid roots, or null inputs.
        eq(null, TreePath.pathOf("com.android.providers.downloads.documents", "primary:Games", ROOT), "downloads authority");
        eq(null, TreePath.pathOf(null, "primary:Games", ROOT), "no authority");
        eq(null, TreePath.pathOf(EXT, null, ROOT), "no id");
        eq(null, TreePath.pathOf(EXT, "primary:Games", null), "null primary root");
        eq(null, TreePath.pathOf(EXT, "primary:Games", ""), "empty primary root");
        eq(null, TreePath.pathOf(EXT, "primary:Games", "/"), "slash primary root");

        id(ROOT, "primary:");
        eq("primary:", TreePath.documentIdOf(ROOT, ROOT + "/"), "root with a slash");
        id(ROOT + "/Games/X", "primary:Games/X");
        id("/storage/7EFF-EC74", "7EFF-EC74:");
        id("/storage/7EFF-EC74/Games/X", "7EFF-EC74:Games/X");
        id("/data/user/0/org.example.app/files", null);
        eq(null, TreePath.documentIdOf("/data/user/0/org.example.app/files", ""), "empty root must not match app-private path");
        eq(null, TreePath.documentIdOf("/data/user/0/org.example.app/files", "/"), "slash root must not match app-private path");
        eq(null, TreePath.documentIdOf(null, ROOT), "null path");
        id("/storage/emulated/10/X", null);
        id("/storage/self/primary", null);
        id("/storage/emulated/0x", null);
        id("/storage", null);
        for (String both : new String[] {"primary:", "primary:Games/X", "7EFF-EC74:", "7EFF-EC74:Games/X"})
            eq(both, TreePath.documentIdOf(TreePath.pathOf(EXT, both, ROOT), ROOT), "round trip " + both);

        if (failed > 0) {
            System.err.println(failed + " failed");
            System.exit(1);
        }
        System.out.println("TreePathTest: all passed");
    }
}
