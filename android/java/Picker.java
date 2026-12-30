// SPDX-License-Identifier: MIT
// iannitram/universal-libs templates/android/java/Picker.java. From iannitram/ACNH-Universal android/java Picker.java at b7cc8f74405e32454a227ebd36d80239091b688a
// (MIT, Copyright (c) 2026 BelmanteGu; Copyright (c) 2026 ACNHRecomp contributors), cut down to the folder pick and
// "open folder": its file and driver copy-in modes are not here.
//
// The port's folder picker and "open folder" while the game runs (a settings screen's save folder, say). NativeActivity
// gets no activity results, so the JNI side (templates/android/jni/picker.cpp) starts this activity:
//   "out" = <file>.txt   ask for a folder with the system picker and write its path to that file, "" when cancelled
//                        or when the folder is none on a disk (a cloud drive's, Downloads'); the native side polls it.
//   "open" = <path>      show that folder in the system's file manager.
// Register it in the manifest (not exported, android:theme="@android:style/Theme.Translucent.NoTitleBar").
package io.github.iannitram.oot_universal;

import android.app.Activity;
import android.content.Intent;
import android.net.Uri;
import android.os.Bundle;
import android.os.Environment;
import android.provider.DocumentsContract;
import android.widget.Toast;

import java.io.File;
import java.io.FileOutputStream;
import java.nio.charset.StandardCharsets;

public class Picker extends Activity {
    private static final int PICK = 1;

    private String out;
    private boolean answered;

    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        String open = getIntent().getStringExtra("open");
        if (open != null) {
            openFolder(open);
            finish();
            return;
        }
        out = getIntent().getStringExtra("out");
        // Re-created (a language or font size change): the picker is up, and its result still comes here. Starting it
        // again would show a second one.
        if (state != null) return;
        try {
            startActivityForResult(new Intent(Intent.ACTION_OPEN_DOCUMENT_TREE), PICK);
        } catch (Exception e) {  // no picker on this device
            answer("");
        }
    }

    // Closed for good without an answer, e.g. by the app's icon opened again while the picker was up: cancelled, so the
    // native side does not wait for ever.
    @Override
    protected void onDestroy() {
        super.onDestroy();
        if (!isFinishing() || out == null || answered) return;
        write(out, "");
    }

    @Override
    protected void onActivityResult(int request, int result, Intent data) {
        super.onActivityResult(request, result, data);
        String path = "";
        if (request == PICK && result == RESULT_OK && data != null && data.getData() != null) {
            try {
                String p = pathOf(data.getData());
                path = p != null ? p : "";
            } catch (Exception e) {
                path = "";
            }
        }
        answer(path);
    }

    private void answer(String text) {
        if (out != null) write(out, text);
        answered = true;
        finish();
    }

    // The native side waits for this answer. When it cannot be written (the storage is full), an empty <request>.fail
    // says so, which needs no space for data; when that cannot be made either, both are tried again for ten minutes.
    private static void write(String out, String path) {
        if (tryWrite(out, path)) return;
        Thread retry = new Thread(() -> {
            for (int i = 0; i < 600; i++) {
                try {
                    Thread.sleep(1000);
                } catch (InterruptedException e) {
                    return;
                }
                if (tryWrite(out, path)) return;
            }
        });
        retry.setDaemon(true);
        retry.start();
    }

    private static boolean tryWrite(String out, String path) {
        File tmp = new File(out + ".tmp");
        try {
            try (FileOutputStream o = new FileOutputStream(tmp)) {
                o.write((path + "\n").getBytes(StandardCharsets.UTF_8));
            }
            if (tmp.renameTo(new File(out))) return true;  // whole, or not at all: the native side polls for it
        } catch (Exception e) {
            // below
        }
        tmp.delete();
        try {
            String base = out.endsWith(".txt") ? out.substring(0, out.length() - ".txt".length()) : out;
            File fail = new File(base + ".fail");
            return fail.createNewFile() || fail.exists();
        } catch (Exception e) {
            return false;
        }
    }

    // A tree from the system picker as a path, or null when it names no folder on a disk (TreePath).
    static String pathOf(Uri tree) {
        return TreePath.pathOf(tree.getAuthority(), DocumentsContract.getTreeDocumentId(tree),
                               Environment.getExternalStorageDirectory().getAbsolutePath());
    }

    // The folder in the system's file manager (DocumentsUI), when the path is on shared storage; else (the app's own
    // folder, which no other app may open) its path in a toast.
    private void openFolder(String path) {
        String id = TreePath.documentIdOf(path, Environment.getExternalStorageDirectory().getAbsolutePath());
        if (id != null) {
            Uri uri = DocumentsContract.buildDocumentUri(TreePath.EXTERNAL_STORAGE, id);
            for (String type : new String[] {DocumentsContract.Document.MIME_TYPE_DIR, null}) {
                try {
                    Intent i = new Intent(Intent.ACTION_VIEW);
                    if (type != null) i.setDataAndType(uri, type);
                    else i.setData(uri);
                    i.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK | Intent.FLAG_GRANT_READ_URI_PERMISSION);
                    startActivity(i);
                    return;
                } catch (Exception e) {
                    // next
                }
            }
        }
        Toast.makeText(getApplicationContext(), path, Toast.LENGTH_LONG).show();
    }
}
