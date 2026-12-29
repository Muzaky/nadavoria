package io.github.stakova.nadavoria;

import android.app.PendingIntent;
import android.content.BroadcastReceiver;
import android.content.Context;
import android.content.Intent;
import android.content.pm.PackageInstaller;
import android.os.Build;
import android.util.Log;
import android.widget.Toast;
import java.io.FileInputStream;
import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;

/** Hands a downloaded update to Android, which asks the user itself. */
public final class Install extends BroadcastReceiver {
    /** Blocks while the file is copied: not for the main thread. */
    static void run(Context c, String apk) {
        PackageInstaller installer = c.getPackageManager().getPackageInstaller();
        PackageInstaller.SessionParams params =
                new PackageInstaller.SessionParams(PackageInstaller.SessionParams.MODE_FULL_INSTALL);
        params.setAppPackageName(c.getPackageName());
        int id = -1;
        try {
            id = installer.createSession(params);
            try (PackageInstaller.Session session = installer.openSession(id)) {
                try (InputStream in = new FileInputStream(apk);
                        OutputStream out = session.openWrite("base.apk", 0, -1)) {
                    byte[] buffer = new byte[64 * 1024];
                    for (int n = in.read(buffer); n > 0; n = in.read(buffer)) {
                        out.write(buffer, 0, n);
                    }
                    session.fsync(out);
                }
                // Mutable, because Android writes the outcome into it; it names our own receiver.
                int flags = PendingIntent.FLAG_UPDATE_CURRENT
                        | (Build.VERSION.SDK_INT >= 31 ? PendingIntent.FLAG_MUTABLE : 0);
                session.commit(PendingIntent.getBroadcast(c, id, new Intent(c, Install.class), flags)
                        .getIntentSender());
            }
        } catch (IOException | RuntimeException e) {
            Log.w(Bridge.TAG, "the update could not be handed over", e);
            try {
                // Or the half-copied file stays with Android.
                installer.abandonSession(id);
            } catch (RuntimeException gone) {
                // There was no session, or it is gone already.
            }
            Bridge.MAIN.post(() -> failed(c));
        }
    }

    @Override
    @SuppressWarnings("deprecation") // the typed getParcelableExtra is Android 13 only
    public void onReceive(Context c, Intent intent) {
        int status = intent.getIntExtra(PackageInstaller.EXTRA_STATUS, PackageInstaller.STATUS_FAILURE);
        if (status == PackageInstaller.STATUS_PENDING_USER_ACTION) {
            Intent ask = intent.getParcelableExtra(Intent.EXTRA_INTENT);
            if (ask != null) {
                c.startActivity(ask.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK));
            }
        } else if (status != PackageInstaller.STATUS_SUCCESS && status != PackageInstaller.STATUS_FAILURE_ABORTED) {
            Log.w(Bridge.TAG, "install: " + intent.getStringExtra(PackageInstaller.EXTRA_STATUS_MESSAGE));
            failed(c);
        }
    }

    private static void failed(Context c) {
        Toast.makeText(c, "The update was not installed", Toast.LENGTH_LONG).show();
    }
}
