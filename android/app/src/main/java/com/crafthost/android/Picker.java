package com.crafthost.android;

import android.app.Activity;
import android.content.ContentResolver;
import android.content.Intent;
import android.database.Cursor;
import android.net.Uri;
import android.provider.DocumentsContract;
import android.widget.Toast;

import java.io.File;
import java.io.FileOutputStream;
import java.io.InputStream;
import java.io.OutputStream;
import java.util.ArrayList;
import java.util.List;

/**
 * Storage Access Framework pickers for the native UI.
 *
 * The native app thread must never block while Android shows the system
 * picker: blocking it freezes input dispatch for the Crafthost window and
 * Android kills the activity with an ANR. Requests are therefore asynchronous:
 * start one picker with an id, keep drawing the app, and poll the finished
 * result later. The picked document is copied into the app's private folder so
 * the rest of the Rust code can use normal file paths.
 */
final class Picker {
    private static final int REQUEST_FILE = 4101;
    private static final int REQUEST_FOLDER = 4102;
    private static final Object LOCK = new Object();

    private static int pendingId;
    private static boolean pendingFolder;
    private static boolean pendingDestination;

    private static boolean finished;
    private static int finishedId;
    private static String finishedPath;

    private Picker() {
    }

    static boolean pickFile(Activity activity, String extensions, int id) {
        if (!begin(id, false, false)) {
            return false;
        }
        activity.runOnUiThread(() -> {
            try {
                Intent intent = new Intent(Intent.ACTION_OPEN_DOCUMENT);
                intent.addCategory(Intent.CATEGORY_OPENABLE);
                intent.setType("*/*");
                String[] mimes = mimeTypes(extensions);
                if (mimes.length > 0) {
                    intent.putExtra(Intent.EXTRA_MIME_TYPES, mimes);
                }
                intent.addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION);
                activity.startActivityForResult(intent, REQUEST_FILE);
            } catch (Exception error) {
                fail(activity, id, "Could not open the Android file picker: " + error.getMessage());
            }
        });
        return true;
    }

    static boolean pickFolder(Activity activity, boolean forNewServer, int id) {
        if (!begin(id, true, forNewServer)) {
            return false;
        }
        activity.runOnUiThread(() -> {
            try {
                Intent intent = new Intent(Intent.ACTION_OPEN_DOCUMENT_TREE);
                intent.addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION
                        | Intent.FLAG_GRANT_PERSISTABLE_URI_PERMISSION);
                activity.startActivityForResult(intent, REQUEST_FOLDER);
            } catch (Exception error) {
                fail(activity, id, "Could not open the Android folder picker: " + error.getMessage());
            }
        });
        return true;
    }

    private static boolean begin(int id, boolean folder, boolean destination) {
        synchronized (LOCK) {
            if (pendingId != 0) {
                return false;
            }
            pendingId = id;
            pendingFolder = folder;
            pendingDestination = destination;
            return true;
        }
    }

    /** Called from MainActivity.onActivityResult on the Android UI thread. */
    static void handleResult(Activity activity, int requestCode, int resultCode, Intent data) {
        if (requestCode != REQUEST_FILE && requestCode != REQUEST_FOLDER) {
            return;
        }
        final int id;
        final boolean folder;
        final boolean destination;
        synchronized (LOCK) {
            if (pendingId == 0) {
                return;
            }
            id = pendingId;
            folder = pendingFolder;
            destination = pendingDestination;
            pendingId = 0;
        }
        if (resultCode != Activity.RESULT_OK || data == null || data.getData() == null) {
            complete(id, null);
            return;
        }
        final Uri uri = data.getData();
        new Thread(() -> {
            try {
                String path = folder
                        ? copyTree(activity, uri, destination)
                        : copyFile(activity, uri);
                complete(id, path);
            } catch (Exception error) {
                fail(activity, id, "Could not copy the selected item: " + error.getMessage());
            }
        }, "crafthost-picker").start();
    }

    private static void complete(int id, String path) {
        synchronized (LOCK) {
            finished = true;
            finishedId = id;
            finishedPath = path;
        }
    }

    private static void fail(Activity activity, int id, String message) {
        activity.runOnUiThread(
                () -> Toast.makeText(activity, message, Toast.LENGTH_LONG).show());
        complete(id, null);
    }

    /** Returns "id\npath" for the next finished pick, or null while none is ready. */
    static String takeResult() {
        synchronized (LOCK) {
            if (!finished) {
                return null;
            }
            String value = finishedId + "\n" + (finishedPath == null ? "" : finishedPath);
            finished = false;
            finishedId = 0;
            finishedPath = null;
            return value;
        }
    }

    /** Release a waiting native call when the activity goes away. */
    static void cancel() {
        synchronized (LOCK) {
            pendingId = 0;
        }
    }

    private static File baseDir(Activity activity, String child) {
        File dir = new File(activity.getFilesDir(), "crafthost/" + child);
        if (!dir.exists()) {
            dir.mkdirs();
        }
        return dir;
    }

    private static String copyFile(Activity activity, Uri uri) throws Exception {
        ContentResolver resolver = activity.getContentResolver();
        String name = displayName(resolver, uri);
        File target = new File(baseDir(activity, "picks"),
                System.currentTimeMillis() + "-" + sanitize(name));
        try (InputStream in = resolver.openInputStream(uri);
             OutputStream out = new FileOutputStream(target)) {
            if (in == null) {
                throw new IllegalStateException("the file cannot be opened");
            }
            copy(in, out);
        }
        return target.getAbsolutePath();
    }

    private static String copyTree(Activity activity, Uri treeUri, boolean destination) throws Exception {
        ContentResolver resolver = activity.getContentResolver();
        String rootId = DocumentsContract.getTreeDocumentId(treeUri);
        String name = documentDisplayName(resolver, treeUri, rootId);
        String safe = sanitize(name);
        File target;
        if (destination) {
            target = new File(baseDir(activity, "servers"), safe);
            if (!target.exists() && !target.mkdirs()) {
                throw new IllegalStateException("could not create the server folder");
            }
            return target.getAbsolutePath();
        }
        target = new File(baseDir(activity, "imports"),
                System.currentTimeMillis() + "-" + safe);
        if (!target.mkdirs() && !target.isDirectory()) {
            throw new IllegalStateException("could not create the import folder");
        }
        copyDocument(resolver, treeUri, rootId, target);
        return target.getAbsolutePath();
    }

    private static void copyDocument(ContentResolver resolver, Uri treeUri, String docId, File target)
            throws Exception {
        Uri docUri = DocumentsContract.buildDocumentUriUsingTree(treeUri, docId);
        String name = documentDisplayName(resolver, treeUri, docId);
        String mime = documentMime(resolver, treeUri, docId);
        if (DocumentsContract.Document.MIME_TYPE_DIR.equals(mime)) {
            if (!target.exists() && !target.mkdirs()) {
                throw new IllegalStateException("could not create folder " + name);
            }
            Uri children = DocumentsContract.buildChildDocumentsUriUsingTree(treeUri, docId);
            String[] columns = {
                    DocumentsContract.Document.COLUMN_DOCUMENT_ID,
                    DocumentsContract.Document.COLUMN_DISPLAY_NAME,
                    DocumentsContract.Document.COLUMN_MIME_TYPE,
            };
            try (Cursor cursor = resolver.query(children, columns, null, null, null)) {
                if (cursor == null) {
                    return;
                }
                while (cursor.moveToNext()) {
                    String childId = cursor.getString(0);
                    String childName = cursor.getString(1);
                    String childMime = cursor.getString(2);
                    File childTarget = new File(target, sanitize(
                            childName == null || childName.isEmpty() ? childId : childName));
                    if (DocumentsContract.Document.MIME_TYPE_DIR.equals(childMime)) {
                        copyDocument(resolver, treeUri, childId, childTarget);
                    } else {
                        Uri childUri = DocumentsContract.buildDocumentUriUsingTree(treeUri, childId);
                        try (InputStream in = resolver.openInputStream(childUri);
                             OutputStream out = new FileOutputStream(childTarget)) {
                            if (in == null) {
                                continue;
                            }
                            copy(in, out);
                        }
                    }
                }
            }
        } else {
            Uri fileUri = DocumentsContract.buildDocumentUriUsingTree(treeUri, docId);
            try (InputStream in = resolver.openInputStream(fileUri);
                 OutputStream out = new FileOutputStream(target)) {
                if (in == null) {
                    throw new IllegalStateException("the file cannot be opened");
                }
                copy(in, out);
            }
        }
    }

    private static String documentDisplayName(ContentResolver resolver, Uri treeUri, String docId) {
        Uri docUri = DocumentsContract.buildDocumentUriUsingTree(treeUri, docId);
        String[] columns = {DocumentsContract.Document.COLUMN_DISPLAY_NAME};
        try (Cursor cursor = resolver.query(docUri, columns, null, null, null)) {
            if (cursor != null && cursor.moveToFirst()) {
                String name = cursor.getString(0);
                if (name != null && !name.isEmpty()) {
                    return name;
                }
            }
        } catch (Exception ignored) {
        }
        return "selected-folder";
    }

    private static String documentMime(ContentResolver resolver, Uri treeUri, String docId) {
        Uri docUri = DocumentsContract.buildDocumentUriUsingTree(treeUri, docId);
        String[] columns = {DocumentsContract.Document.COLUMN_MIME_TYPE};
        try (Cursor cursor = resolver.query(docUri, columns, null, null, null)) {
            if (cursor != null && cursor.moveToFirst()) {
                return cursor.getString(0);
            }
        } catch (Exception ignored) {
        }
        return null;
    }

    private static String displayName(ContentResolver resolver, Uri uri) {
        String[] columns = {DocumentsContract.Document.COLUMN_DISPLAY_NAME};
        try (Cursor cursor = resolver.query(uri, columns, null, null, null)) {
            if (cursor != null && cursor.moveToFirst()) {
                String name = cursor.getString(0);
                if (name != null && !name.isEmpty()) {
                    return name;
                }
            }
        } catch (Exception ignored) {
        }
        String segment = uri.getLastPathSegment();
        return segment == null || segment.isEmpty() ? "file" : segment;
    }

    private static String[] mimeTypes(String extensions) {
        List<String> mimes = new ArrayList<>();
        if (extensions != null) {
            for (String raw : extensions.split(",")) {
                String ext = raw.trim().toLowerCase();
                switch (ext) {
                    case "png":
                        mimes.add("image/png");
                        break;
                    case "jpg":
                    case "jpeg":
                        mimes.add("image/jpeg");
                        break;
                    case "webp":
                        mimes.add("image/webp");
                        break;
                    case "zip":
                        mimes.add("application/zip");
                        mimes.add("application/x-zip-compressed");
                        break;
                    case "jar":
                        mimes.add("application/java-archive");
                        mimes.add("application/zip");
                        break;
                    case "mrpack":
                        // Providers report .mrpack files as ZIP, generic binary
                        // or octet-stream; all three must stay selectable.
                        mimes.add("application/zip");
                        mimes.add("application/x-zip-compressed");
                        mimes.add("application/octet-stream");
                        break;
                    default:
                        return new String[0];
                }
            }
        }
        return mimes.toArray(new String[0]);
    }

    private static String sanitize(String name) {
        if (name == null) {
            return "file";
        }
        StringBuilder out = new StringBuilder();
        for (int i = 0; i < name.length() && out.length() < 120; i++) {
            char c = name.charAt(i);
            if (c < 32 || "/\\:*?\"<>|".indexOf(c) >= 0) {
                out.append('_');
            } else {
                out.append(c);
            }
        }
        String value = out.toString().trim();
        if (value.isEmpty() || value.equals(".") || value.equals("..")) {
            return "file";
        }
        return value;
    }

    private static void copy(InputStream in, OutputStream out) throws Exception {
        byte[] buffer = new byte[16 * 1024];
        int count;
        while ((count = in.read(buffer)) > 0) {
            out.write(buffer, 0, count);
        }
    }
}
