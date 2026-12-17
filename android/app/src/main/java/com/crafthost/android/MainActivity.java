package com.crafthost.android;

import android.app.NativeActivity;
import android.content.ClipData;
import android.content.Context;
import android.content.Intent;
import android.net.Uri;
import android.os.Build;
import android.os.Bundle;
import android.provider.Settings;
import android.widget.Toast;

import java.io.File;
import java.io.FileInputStream;
import java.io.FileOutputStream;
import java.io.InputStream;
import java.io.OutputStream;
import java.lang.ref.WeakReference;

/**
 * Entry activity for the native egui app. Android loads libcrafthost_native.so
 * and calls its android_main() function.
 */
public class MainActivity extends NativeActivity {
    private static WeakReference<MainActivity> instance;

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        instance = new WeakReference<>(this);
    }

    @Override
    protected void onDestroy() {
        Picker.cancel();
        WeakReference<MainActivity> ref = instance;
        if (ref != null && ref.get() == this) {
            instance = null;
        }
        super.onDestroy();
    }

    @Override
    protected void onActivityResult(int requestCode, int resultCode, Intent data) {
        super.onActivityResult(requestCode, resultCode, data);
        Picker.handleResult(this, requestCode, resultCode, data);
    }

    private static MainActivity currentActivity() {
        WeakReference<MainActivity> ref = instance;
        return ref == null ? null : ref.get();
    }

    /** Height of the system status bar in density-independent points. */
    public static float safeTopPoints(Context context) {
        int id = context.getResources().getIdentifier("status_bar_height", "dimen", "android");
        int px = id > 0 ? context.getResources().getDimensionPixelSize(id) : 0;
        return px / context.getResources().getDisplayMetrics().density;
    }

    /** Private app data folder inside the Android app sandbox. */
    public static String dataDir(Context context) {
        File dir = new File(context.getFilesDir(), "crafthost");
        if (!dir.exists()) {
            dir.mkdirs();
        }
        return dir.getAbsolutePath();
    }

    /**
     * Start the Android document picker for one file. The result is polled
     * later through takePickerResult; this call never blocks the native UI.
     */
    public static boolean requestPickFile(Context context, String extensions, int id) {
        MainActivity activity = currentActivity();
        return activity != null && Picker.pickFile(activity, extensions, id);
    }

    /**
     * Start the Android folder picker. A destination folder is created inside
     * the app sandbox; an import folder is copied into the app sandbox.
     */
    public static boolean requestPickFolder(Context context, boolean forNewServer, int id) {
        MainActivity activity = currentActivity();
        return activity != null && Picker.pickFolder(activity, forNewServer, id);
    }

    /** Finished pick as "id\npath" (empty path means cancelled), or null. */
    public static String takePickerResult() {
        return Picker.takeResult();
    }

    public static void openUrl(Context context, final String url) {
        try {
            Intent intent = new Intent(Intent.ACTION_VIEW, Uri.parse(url));
            intent.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK);
            context.startActivity(intent);
        } catch (Exception error) {
            Toast.makeText(context, "Could not open the link: " + error.getMessage(), Toast.LENGTH_LONG).show();
        }
    }

    /** Copy the verified APK into cache and open the Android package installer. */
    public static void installApk(final Context context, final String path) {
        new Thread(() -> {
            try {
                File source = new File(path);
                File folder = new File(context.getCacheDir(), "updates");
                if (!folder.exists() && !folder.mkdirs()) {
                    throw new IllegalStateException("could not create the update cache folder");
                }
                File target = new File(folder, "update.apk");
                try (InputStream in = new FileInputStream(source);
                     OutputStream out = new FileOutputStream(target)) {
                    byte[] buffer = new byte[8192];
                    int count;
                    while ((count = in.read(buffer)) > 0) {
                        out.write(buffer, 0, count);
                    }
                }
                android.os.Handler handler = new android.os.Handler(context.getMainLooper());
                handler.post(() -> {
                    try {
                        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O
                                && !context.getPackageManager().canRequestPackageInstalls()) {
                            Intent allow = new Intent(
                                    Settings.ACTION_MANAGE_UNKNOWN_APP_SOURCES,
                                    Uri.parse("package:" + context.getPackageName()));
                            allow.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK);
                            context.startActivity(allow);
                            Toast.makeText(
                                    context,
                                    "Allow installs from Crafthost, then tap Open installer again.",
                                    Toast.LENGTH_LONG).show();
                            return;
                        }
                        Uri uri = Uri.parse("content://com.crafthost.android.updates/update.apk");
                        Intent intent = new Intent(Intent.ACTION_VIEW);
                        intent.setDataAndType(uri, "application/vnd.android.package-archive");
                        intent.setClipData(ClipData.newRawUri("update", uri));
                        intent.addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION | Intent.FLAG_ACTIVITY_NEW_TASK);
                        context.startActivity(intent);
                    } catch (Exception error) {
                        Toast.makeText(context, "Could not open the Android installer: " + error.getMessage(), Toast.LENGTH_LONG).show();
                    }
                });
            } catch (Exception error) {
                android.os.Handler handler = new android.os.Handler(context.getMainLooper());
                handler.post(() -> Toast.makeText(
                        context,
                        "Could not prepare the Android installer: " + error.getMessage(),
                        Toast.LENGTH_LONG).show());
            }
        }).start();
    }
}
