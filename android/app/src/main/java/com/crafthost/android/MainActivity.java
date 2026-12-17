package com.crafthost.android;

import android.app.NativeActivity;
import android.content.Context;
import android.content.Intent;
import android.net.Uri;
import android.os.Bundle;
import android.widget.Toast;

import java.io.File;
import java.io.FileInputStream;
import java.io.FileOutputStream;
import java.io.InputStream;
import java.io.OutputStream;

/**
 * Entry activity for the native egui app. Android loads libcrafthost_native.so
 * and calls its android_main() function.
 */
public class MainActivity extends NativeActivity {
    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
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
                        Uri uri = Uri.parse("content://com.crafthost.android.updates/update.apk");
                        Intent intent = new Intent(Intent.ACTION_VIEW);
                        intent.setDataAndType(uri, "application/vnd.android.package-archive");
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
