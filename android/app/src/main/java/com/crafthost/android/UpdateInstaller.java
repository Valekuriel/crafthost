package com.crafthost.android;

import android.app.PendingIntent;
import android.content.ClipData;
import android.content.Context;
import android.content.Intent;
import android.content.pm.PackageInstaller;
import android.content.pm.PackageManager;
import android.net.Uri;
import android.os.Build;
import android.os.Handler;
import android.os.Looper;
import android.provider.Settings;
import android.util.Log;

import java.io.File;
import java.io.FileInputStream;
import java.io.FileOutputStream;
import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;

/**
 * Installs a verified update APK through Android's PackageInstaller.
 *
 * The session asks for no user action (UPDATE_PACKAGES_WITHOUT_USER_ACTION).
 * Android grants that only when the APK being installed targets a recent SDK;
 * otherwise it returns STATUS_PENDING_USER_ACTION and the confirmation intent
 * is opened right away. If PackageInstaller cannot be used at all, the old
 * ACTION_VIEW installer intent is the fallback. Failures become one readable
 * sentence instead of a retry loop.
 */
public final class UpdateInstaller {
    private static final String TAG = "CrafthostUpdate";
    private static final String APK_NAME = "update.apk";

    private static final Object LOCK = new Object();
    private static String state = "idle";
    private static int progress;
    private static String message = "";
    private static int startedVersionCode = -1;
    private static boolean running;

    private UpdateInstaller() {}

    /** Start the asynchronous update install. A second tap while it runs is ignored. */
    public static void installApk(final Context context, final String path) {
        final Context app = context.getApplicationContext();
        synchronized (LOCK) {
            if (running) {
                return;
            }
            running = true;
            state = "preparing";
            progress = 2;
            message = "Preparing the Android update...";
            startedVersionCode = versionCode(app);
        }
        Log.i(TAG, "update install requested: " + path);
        new Thread(() -> prepareAndInstall(app, path), "crafthost-update").start();
    }

    /** Current state as "state\nprogress\nmessage", or null while idle. */
    public static String installStatus() {
        synchronized (LOCK) {
            if ("idle".equals(state)) {
                return null;
            }
            return state + "\n" + progress + "\n" + message;
        }
    }

    /**
     * Called from MainActivity.onResume. If the user closes the Android
     * confirmation dialog (Cancel or a tap outside it), the app gets focus
     * back without a status callback on some Android versions. After a short
     * wait, report that in clear words so the user can try again. While the
     * package installer or Play Protect is in front, our window has no focus
     * and the session callback decides the result.
     */
    public static void onHostResume(Context context) {
        final Context app = context.getApplicationContext();
        synchronized (LOCK) {
            if (!"confirming".equals(state)) {
                return;
            }
        }
        new Handler(Looper.getMainLooper()).postDelayed(() -> {
            synchronized (LOCK) {
                if (!"confirming".equals(state)) {
                    return;
                }
            }
            if (!MainActivity.hostHasWindowFocus()) {
                return;
            }
            int current = versionCode(app);
            if (current != -1 && current != startedVersionCode) {
                setState("success", 100, "The update is installed.");
            } else {
                Log.i(TAG, "update dialog was closed without installing the update");
                setState(
                        "failed",
                        90,
                        "The Android update dialog was closed without installing the update. Tap Install update to try again.");
            }
        }, 3500);
    }

    /** Result callback from the explicit PendingIntent of PackageInstaller. */
    public static void handleStatus(Context context, Intent intent) {
        final Context app = context.getApplicationContext();
        int status = intent.getIntExtra(PackageInstaller.EXTRA_STATUS, PackageInstaller.STATUS_FAILURE);
        String detail = intent.getStringExtra(PackageInstaller.EXTRA_STATUS_MESSAGE);
        Log.i(TAG, "package installer status=" + status + " detail=" + detail);
        if (status == PackageInstaller.STATUS_SUCCESS) {
            setState("success", 100, "The update is installed.");
            return;
        }
        if (status == PackageInstaller.STATUS_PENDING_USER_ACTION) {
            final Intent confirm = confirmationIntent(intent);
            if (confirm == null) {
                fail("Android asked for the update confirmation but did not provide the dialog. Tap Install update to try again.");
                return;
            }
            setState("confirming", 90, "Confirm the update once in the Android dialog.");
            new Handler(Looper.getMainLooper()).post(() -> {
                try {
                    confirm.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK);
                    app.startActivity(confirm);
                } catch (Exception error) {
                    Log.w(TAG, "confirmation dialog failed", error);
                    fail("Android could not open the update confirmation. Open Crafthost again and tap Install update.");
                }
            });
            return;
        }
        fail(describeFailure(status, detail));
    }

    private static void prepareAndInstall(Context app, String path) {
        File target = new File(new File(app.getCacheDir(), "updates"), APK_NAME);
        try {
            File folder = target.getParentFile();
            if (folder == null || (!folder.exists() && !folder.mkdirs())) {
                throw new IOException("could not create the update cache folder");
            }
            setState("preparing", 5, "Copying the verified update package...");
            copyWithProgress(new File(path), target, 5, 20, "Copying the verified update package...");

            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O
                    && !app.getPackageManager().canRequestPackageInstalls()) {
                requestInstallPermission(app);
                return;
            }

            PackageInstaller installer = app.getPackageManager().getPackageInstaller();
            PackageInstaller.SessionParams params =
                    new PackageInstaller.SessionParams(PackageInstaller.SessionParams.MODE_FULL_INSTALL);
            params.setSize(target.length());
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
                // Needs the normal UPDATE_PACKAGES_WITHOUT_USER_ACTION permission.
                // Android still shows one confirmation when the APK target SDK is too old.
                params.setRequireUserAction(PackageInstaller.SessionParams.USER_ACTION_NOT_REQUIRED);
            }
            int sessionId = -1;
            try {
                sessionId = installer.createSession(params);
                try (PackageInstaller.Session session = installer.openSession(sessionId)) {
                    setState("preparing", 20, "Writing the update to the Android installer...");
                    try (InputStream in = new FileInputStream(target);
                         OutputStream out = session.openWrite("base.apk", 0, target.length())) {
                        byte[] buffer = new byte[16 * 1024];
                        long total = 0;
                        long length = Math.max(1, target.length());
                        int count;
                        int last = 20;
                        while ((count = in.read(buffer)) > 0) {
                            out.write(buffer, 0, count);
                            total += count;
                            int percent = 20 + (int) (total * 65 / length);
                            if (percent >= last + 5) {
                                last = percent;
                                setState("preparing", percent, "Writing the update to the Android installer...");
                            }
                        }
                        session.fsync(out);
                    }
                    setState("installing", 90, "Installing the update with Android...");
                    int flags = PendingIntent.FLAG_UPDATE_CURRENT;
                    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
                        // The package installer fills the status extras into this intent.
                        flags |= PendingIntent.FLAG_MUTABLE;
                    }
                    PendingIntent callback = PendingIntent.getBroadcast(
                            app, 0, new Intent(app, UpdateStatusReceiver.class), flags);
                    session.commit(callback.getIntentSender());
                    sessionId = -1;
                }
            } catch (Exception error) {
                abandon(installer, sessionId);
                Log.w(TAG, "PackageInstaller failed, trying the installer intent", error);
                fallbackToInstallerIntent(app, target, error);
            }
        } catch (Exception error) {
            Log.w(TAG, "update preparation failed", error);
            fail("Crafthost could not prepare the Android update: " + readableError(error));
        }
    }

    private static void requestInstallPermission(Context app) {
        Log.i(TAG, "REQUEST_INSTALL_PACKAGES permission is missing");
        String text =
                "Android has not allowed installs from Crafthost yet. Allow \"Install unknown apps\" for Crafthost in Android settings, then tap Install update again.";
        fail(text);
        new Handler(Looper.getMainLooper()).post(() -> {
            try {
                Intent allow = new Intent(
                        Settings.ACTION_MANAGE_UNKNOWN_APP_SOURCES,
                        Uri.parse("package:" + app.getPackageName()));
                allow.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK);
                app.startActivity(allow);
            } catch (Exception error) {
                Log.w(TAG, "could not open unknown sources settings", error);
            }
        });
    }

    private static void fallbackToInstallerIntent(Context app, File target, Exception cause) {
        try {
            Uri uri = Uri.parse("content://com.crafthost.android.updates/" + APK_NAME);
            Intent intent = new Intent(Intent.ACTION_VIEW);
            intent.setDataAndType(uri, "application/vnd.android.package-archive");
            intent.setClipData(ClipData.newRawUri("update", uri));
            intent.addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION | Intent.FLAG_ACTIVITY_NEW_TASK);
            app.startActivity(intent);
            setState("confirming", 90, "Confirm the update once in the Android dialog.");
        } catch (Exception error) {
            Log.w(TAG, "installer intent also failed", error);
            fail("Crafthost could not start the Android installer ("
                    + readableError(cause) + "). Install Crafthost "
                    + target.getName() + " again from the Crafthost download page.");
        }
    }

    private static Intent confirmationIntent(Intent callback) {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            return callback.getParcelableExtra(Intent.EXTRA_INTENT, Intent.class);
        }
        //noinspection deprecation
        return callback.getParcelableExtra(Intent.EXTRA_INTENT);
    }

    private static void abandon(PackageInstaller installer, int sessionId) {
        if (sessionId < 0) {
            return;
        }
        try {
            installer.abandonSession(sessionId);
        } catch (Exception ignored) {
            // The session may already be gone; the visible error still explains it.
        }
    }

    private static void copyWithProgress(
            File source, File target, int from, int to, String text) throws IOException {
        long length = Math.max(1, source.length());
        long total = 0;
        int last = from;
        try (InputStream in = new FileInputStream(source);
             OutputStream out = new FileOutputStream(target)) {
            byte[] buffer = new byte[16 * 1024];
            int count;
            while ((count = in.read(buffer)) > 0) {
                out.write(buffer, 0, count);
                total += count;
                int percent = from + (int) (total * (to - from) / length);
                if (percent >= last + 5) {
                    last = percent;
                    setState("preparing", percent, text);
                }
            }
        }
        setState("preparing", to, text);
    }

    private static String describeFailure(int status, String detail) {
        switch (status) {
            case PackageInstaller.STATUS_FAILURE_CONFLICT:
                return "Android could not update Crafthost because this APK is signed with a different key than the installed app. Install the update from the same source or uninstall the old Crafthost first.";
            case PackageInstaller.STATUS_FAILURE_INVALID:
                return "Android rejected the update package. The APK is damaged or not a valid Crafthost update.";
            case PackageInstaller.STATUS_FAILURE_INCOMPATIBLE:
                return "This update is not compatible with the installed Crafthost version or this Android version.";
            case PackageInstaller.STATUS_FAILURE_STORAGE:
                return "There is not enough free storage for the Android update. Free some space and tap Install update again.";
            case PackageInstaller.STATUS_FAILURE_BLOCKED:
                return "Android blocked the update. Check that installs from Crafthost are allowed and that Play Protect is not blocking it, then tap Install update again.";
            case PackageInstaller.STATUS_FAILURE_ABORTED:
                return "The Android update was cancelled. Tap Install update to try again.";
            case PackageInstaller.STATUS_FAILURE_TIMEOUT:
                return "The Android installer timed out. Tap Install update to try again.";
            default:
                if (detail != null && !detail.trim().isEmpty()) {
                    return "Android could not install the update: " + detail.trim();
                }
                return "Android could not install the update (status " + status + "). Tap Install update to try again.";
        }
    }

    private static String readableError(Exception error) {
        String text = error.getMessage();
        return text == null || text.trim().isEmpty() ? error.getClass().getSimpleName() : text.trim();
    }

    @SuppressWarnings("deprecation")
    private static int versionCode(Context context) {
        try {
            return context.getPackageManager().getPackageInfo(context.getPackageName(), 0).versionCode;
        } catch (Exception error) {
            return -1;
        }
    }

    private static void fail(String text) {
        Log.w(TAG, text);
        setState("failed", progress, text);
    }

    private static void setState(String nextState, int nextProgress, String nextMessage) {
        synchronized (LOCK) {
            state = nextState;
            progress = Math.max(0, Math.min(100, nextProgress));
            message = nextMessage == null ? "" : nextMessage;
            if ("failed".equals(nextState) || "success".equals(nextState)) {
                running = false;
            }
        }
    }
}
