package com.crafthost.android;

import android.app.NativeActivity;
import android.content.Context;
import android.content.Intent;
import android.net.Uri;
import android.os.Bundle;
import android.widget.Toast;

import java.io.File;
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
    protected void onResume() {
        super.onResume();
        UpdateInstaller.onHostResume(this);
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

    /** True only while the Crafthost window itself has input focus. */
    public static boolean hostHasWindowFocus() {
        MainActivity activity = currentActivity();
        return activity != null && activity.hasWindowFocus();
    }

    /** Height of the system status bar in density-independent points. */
    public static float safeTopPoints(Context context) {
        int id = context.getResources().getIdentifier("status_bar_height", "dimen", "android");
        int px = id > 0 ? context.getResources().getDimensionPixelSize(id) : 0;
        return px / context.getResources().getDisplayMetrics().density;
    }

    /** Private app data folder inside the Android app sandbox. */
    public static boolean prefersReducedMotion(Context context) {
        try {
            android.content.ContentResolver resolver = context.getContentResolver();
            float scale = android.provider.Settings.Global.getFloat(
                resolver, android.provider.Settings.Global.ANIMATOR_DURATION_SCALE, 1.0f);
            if (scale == 0.0f) return true;
            android.app.ActivityManager manager =
                (android.app.ActivityManager) context.getSystemService(Context.ACTIVITY_SERVICE);
            return manager != null && manager.isLowRamDevice();
        } catch (Throwable ignored) {
            return false;
        }
    }

    /** Folder with the native libraries that Android installed from the APK. */
    public static String nativeLibDir(Context context) {
        return context.getApplicationInfo().nativeLibraryDir;
    }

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

    /** Copy the verified APK into cache and install it with PackageInstaller. */
    public static void installApk(final Context context, final String path) {
        UpdateInstaller.installApk(context, path);
    }

    /** Current install state as "state\nprogress\nmessage", or null. */
    public static String installStatus() {
        return UpdateInstaller.installStatus();
    }
}
