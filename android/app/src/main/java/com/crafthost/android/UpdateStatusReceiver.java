package com.crafthost.android;

import android.content.BroadcastReceiver;
import android.content.Context;
import android.content.Intent;

/** Receives the PackageInstaller commit result from the explicit PendingIntent. */
public class UpdateStatusReceiver extends BroadcastReceiver {
    @Override
    public void onReceive(Context context, Intent intent) {
        UpdateInstaller.handleStatus(context, intent);
    }
}
