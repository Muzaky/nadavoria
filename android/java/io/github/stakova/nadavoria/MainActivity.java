package io.github.stakova.nadavoria;

import android.Manifest;
import android.app.Activity;
import android.app.NativeActivity;
import android.content.Intent;
import android.content.pm.PackageManager;
import android.graphics.Color;
import android.os.Build;
import android.os.Bundle;
import android.os.Process;
import android.view.View;
import android.view.Window;
import android.view.WindowManager;

/** The window of the app. The native side draws it; Slint's helper owns insets, keyboard and back. */
public final class MainActivity extends NativeActivity {
    static {
        System.loadLibrary("nadavoria");
    }

    private static boolean ran;

    @Override
    @SuppressWarnings("deprecation") // bar colours and UI flags, for Android before 11
    protected void onCreate(Bundle saved) {
        if (ran) {
            // android_main cannot run twice in a process: another process starts us in a new one.
            startActivity(new Intent(this, Restart.class).setData(getIntent().getData()).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK));
            Process.killProcess(Process.myPid());
            return;
        }
        ran = true;
        // Before super.onCreate: it starts android_main, which may call Bridge at once.
        Bridge.app = getApplicationContext();
        Bridge.activity = this;
        PlayService.clearStale(this);
        // From the list of recent apps an invite would come a second time.
        if (saved == null && (getIntent().getFlags() & Intent.FLAG_ACTIVITY_LAUNCHED_FROM_HISTORY) == 0) {
            invited(getIntent());
        }
        super.onCreate(saved);

        Window w = getWindow();
        w.setStatusBarColor(Color.TRANSPARENT);
        w.setNavigationBarColor(Color.TRANSPARENT);
        if (Build.VERSION.SDK_INT >= 28) {
            WindowManager.LayoutParams p = w.getAttributes();
            p.layoutInDisplayCutoutMode = WindowManager.LayoutParams.LAYOUT_IN_DISPLAY_CUTOUT_MODE_SHORT_EDGES;
            w.setAttributes(p);
        }
        if (Build.VERSION.SDK_INT >= 30) {
            w.setDecorFitsSystemWindows(false);
        } else {
            w.getDecorView().setSystemUiVisibility(View.SYSTEM_UI_FLAG_LAYOUT_STABLE
                    | View.SYSTEM_UI_FLAG_LAYOUT_FULLSCREEN | View.SYSTEM_UI_FLAG_LAYOUT_HIDE_NAVIGATION);
        }
        Bridge.watchNetwork();
    }

    @Override
    protected void onResume() {
        super.onResume();
        Bridge.front();
    }

    @Override
    protected void onNewIntent(Intent intent) {
        super.onNewIntent(intent);
        invited(intent);
    }

    private static void invited(Intent intent) {
        if (intent.getData() != null) {
            Bridge.invited(intent.getData().toString());
        }
    }

    void askToNotify() {
        if (Build.VERSION.SDK_INT >= 33
                && checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS) != PackageManager.PERMISSION_GRANTED) {
            requestPermissions(new String[] {Manifest.permission.POST_NOTIFICATIONS}, 1);
        }
    }

    @Override
    protected void onDestroy() {
        Bridge.activity = null;
        // Waits until android_main has returned, so the player is gone and has saved what it saves.
        super.onDestroy();
        Bridge.drop();
        if (isFinishing()) {
            Process.killProcess(Process.myPid());
        }
    }

    /** Runs in a process of its own, so that it outlives the one that asked for it. */
    public static final class Restart extends Activity {
        @Override
        protected void onCreate(Bundle saved) {
            super.onCreate(saved);
            startActivity(new Intent(this, MainActivity.class).setData(getIntent().getData())
                    .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK | Intent.FLAG_ACTIVITY_CLEAR_TASK));
            finish();
            Process.killProcess(Process.myPid());
        }
    }
}
