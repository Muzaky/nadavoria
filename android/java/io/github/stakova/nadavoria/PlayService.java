package io.github.stakova.nadavoria;

import android.app.Notification;
import android.app.NotificationChannel;
import android.app.NotificationManager;
import android.app.PendingIntent;
import android.app.Service;
import android.content.BroadcastReceiver;
import android.content.Context;
import android.content.Intent;
import android.content.IntentFilter;
import android.content.pm.ServiceInfo;
import android.graphics.drawable.Icon;
import android.media.AudioAttributes;
import android.media.AudioFocusRequest;
import android.media.AudioManager;
import android.media.MediaMetadata;
import android.media.session.MediaSession;
import android.media.session.PlaybackState;
import android.net.wifi.WifiManager;
import android.os.Build;
import android.os.IBinder;
import android.os.PowerManager;
import android.os.Process;
import android.util.Log;

/**
 * Keeps the process in front while music plays, and holds what goes with that: media session,
 * notification, audio focus, locks. Everything here runs on the main thread. The session outlives the
 * service, so that the buttons of a paused notification still work after Android ended the service.
 */
public final class PlayService extends Service {
    private static final int ID = 1;
    private static final String CHANNEL = "playback";
    private static final String WHAT = "what";
    private static final String SWIPED = "swiped";
    private static final long PAUSED_MS = 5 * 60 * 1000;
    // The numbers of Bridge.action.
    private static final int PLAY = 0, PAUSE = 1, NEXT = 3, PREVIOUS = 4, SEEK = 5, DUCK = 6, UNDUCK = 7;

    private static PlayService running;
    private static boolean foreground, leaving;
    private static MediaSession session;
    private static boolean wasActive, ducked;
    /** Paused by a call or the like: play again when it is over. */
    private static boolean resume;
    private static PowerManager.WakeLock wake;
    private static WifiManager.WifiLock wifi;
    private static AudioFocusRequest focus;
    private static BroadcastReceiver noisy;

    private int startId;

    private static boolean active() {
        return Bridge.has && (Bridge.playing || Bridge.buffering);
    }

    /** Brings all of it in line with what is in the player. */
    static void apply(Context c) {
        if (!Bridge.has) {
            return;
        }
        boolean active = active();
        if (running == null) {
            // Focus and locks follow when the service is up: Android 15 gives no focus before that.
            if (active) {
                start(c);
            } else if (session != null) {
                wasActive = false;
                refresh(c);
                hold(c);
            }
            return;
        }
        if (active && !foreground && !running.front()) {
            return;
        }
        if (active && !wasActive) {
            resume = false;
            if (!focus(c)) {
                Bridge.action(PAUSE, 0);
            }
        }
        wasActive = active;
        hold(c);
        refresh(c);
        if (active || resume) {
            Bridge.MAIN.removeCallbacks(LEAVE);
            leaving = false;
        } else if (foreground && !leaving) {
            leaving = true;
            Bridge.MAIN.postDelayed(LEAVE, PAUSED_MS);
        }
    }

    private static final Runnable LEAVE = () -> {
        leaving = false;
        if (running != null && foreground) {
            running.stopForeground(STOP_FOREGROUND_DETACH);
            foreground = false;
            refresh(running);
        }
    };

    private static void start(Context c) {
        try {
            c.startForegroundService(new Intent(c, PlayService.class));
        } catch (IllegalStateException e) {
            Log.w(Bridge.TAG, "Android did not let playback come to the front", e);
        }
    }

    /** Nothing is in the player any more. */
    static void end(Context c) {
        if (c == null) {
            return;
        }
        Bridge.MAIN.removeCallbacks(LEAVE);
        leaving = false;
        wasActive = false;
        resume = false;
        if (focus != null) {
            c.getSystemService(AudioManager.class).abandonAudioFocusRequest(focus);
            focus = null;
        }
        unduck();
        if (session != null) {
            session.release();
            session = null;
        }
        if (running != null) {
            running.stopForeground(STOP_FOREGROUND_REMOVE);
            // With the id, so that a start that is on its way is not lost.
            running.stopSelf(running.startId);
            running = null;
        }
        foreground = false;
        hold(c);
        clearStale(c);
    }

    /** A notification that a process before this one left. */
    static void clearStale(Context c) {
        c.getSystemService(NotificationManager.class).cancel(ID);
    }

    /** Locks while it plays; the headphone watch also while a call holds it. */
    @SuppressWarnings("deprecation") // the other Wi-Fi mode only holds while the screen is on
    private static void hold(Context c) {
        // Called with the service and with the app: a receiver must be taken back by the one that gave it.
        c = c.getApplicationContext();
        boolean active = active() && running != null;
        if (wake == null) {
            wake = c.getSystemService(PowerManager.class)
                    .newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "nadavoria:playback");
            wake.setReferenceCounted(false);
            wifi = c.getSystemService(WifiManager.class)
                    .createWifiLock(WifiManager.WIFI_MODE_FULL_HIGH_PERF, "nadavoria:playback");
            wifi.setReferenceCounted(false);
        }
        if (active) {
            wake.acquire();
            wifi.acquire();
        } else {
            if (wake.isHeld()) {
                wake.release();
            }
            if (wifi.isHeld()) {
                wifi.release();
            }
        }
        if ((active || resume) && noisy == null) {
            noisy = new BroadcastReceiver() {
                @Override
                public void onReceive(Context context, Intent intent) {
                    command(context, PAUSE, 0);
                    apply(context);
                }
            };
            c.registerReceiver(noisy, new IntentFilter(AudioManager.ACTION_AUDIO_BECOMING_NOISY));
        } else if (!active && !resume && noisy != null) {
            c.unregisterReceiver(noisy);
            noisy = null;
        }
    }

    private static boolean focus(Context from) {
        // The listener and the session's callback outlive the service: they must not hold on to it.
        Context c = from.getApplicationContext();
        if (focus == null) {
            focus = new AudioFocusRequest.Builder(AudioManager.AUDIOFOCUS_GAIN)
                    .setAudioAttributes(new AudioAttributes.Builder()
                            .setUsage(AudioAttributes.USAGE_MEDIA)
                            .setContentType(AudioAttributes.CONTENT_TYPE_MUSIC)
                            .build())
                    .setWillPauseWhenDucked(false)
                    .setOnAudioFocusChangeListener(change -> focusChanged(c, change), Bridge.MAIN)
                    .build();
        }
        return c.getSystemService(AudioManager.class).requestAudioFocus(focus)
                != AudioManager.AUDIOFOCUS_REQUEST_FAILED;
    }

    private static void focusChanged(Context c, int change) {
        if (!Bridge.has) {
            return;
        }
        switch (change) {
            case AudioManager.AUDIOFOCUS_GAIN:
                unduck();
                if (resume) {
                    resume = false;
                    command(c, PLAY, 0);
                }
                break;
            case AudioManager.AUDIOFOCUS_LOSS_TRANSIENT_CAN_DUCK:
                ducked = true;
                Bridge.action(DUCK, 0);
                break;
            case AudioManager.AUDIOFOCUS_LOSS_TRANSIENT:
                unduck();
                // Not when it was paused by hand: that must stay paused after the call.
                if (active()) {
                    resume = true;
                    Bridge.action(PAUSE, 0);
                }
                break;
            case AudioManager.AUDIOFOCUS_LOSS:
                unduck();
                command(c, PAUSE, 0);
                apply(c);
                break;
            default:
        }
    }

    private static void unduck() {
        if (ducked) {
            ducked = false;
            Bridge.action(UNDUCK, 0);
        }
    }

    /** What a button, a headset or the system asks for. */
    private static void command(Context c, int what, long ms) {
        if (!Bridge.has) {
            return;
        }
        if (what == PAUSE) {
            resume = false;
        }
        // Android lets us come to the front only while it handles the button, not once Rust answers.
        if (what == PLAY && (running == null || !foreground)) {
            start(c);
        }
        Bridge.action(what, ms);
    }

    private static MediaSession session(Context from) {
        Context c = from.getApplicationContext();
        if (session == null) {
            session = new MediaSession(c, Bridge.TAG);
            session.setCallback(new MediaSession.Callback() {
                @Override
                public void onPlay() {
                    command(c, PLAY, 0);
                }

                @Override
                public void onPause() {
                    command(c, PAUSE, 0);
                    apply(c);
                }

                @Override
                public void onStop() {
                    onPause();
                }

                @Override
                public void onSkipToNext() {
                    command(c, NEXT, 0);
                }

                @Override
                public void onSkipToPrevious() {
                    command(c, PREVIOUS, 0);
                }

                @Override
                public void onSeekTo(long ms) {
                    command(c, SEEK, ms);
                }
            }, Bridge.MAIN);
            session.setSessionActivity(openApp(c));
            session.setActive(true);
        }
        return session;
    }

    private static PendingIntent openApp(Context c) {
        // As the launcher does it, so that the task comes forward as it is, a sign-in on top and all.
        Intent i = new Intent(Intent.ACTION_MAIN).addCategory(Intent.CATEGORY_LAUNCHER)
                .setClass(c, MainActivity.class)
                .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK | Intent.FLAG_ACTIVITY_RESET_TASK_IF_NEEDED);
        return PendingIntent.getActivity(c, 0, i, PendingIntent.FLAG_IMMUTABLE);
    }

    /** Session and, when there is a service or an old notification, the notification. */
    private static void refresh(Context c) {
        MediaSession s = session(c);
        MediaMetadata.Builder m = new MediaMetadata.Builder()
                .putString(MediaMetadata.METADATA_KEY_TITLE, Bridge.title)
                .putString(MediaMetadata.METADATA_KEY_ARTIST, Bridge.artist)
                .putString(MediaMetadata.METADATA_KEY_ALBUM, Bridge.album)
                .putLong(MediaMetadata.METADATA_KEY_DURATION,
                        Bridge.live || Bridge.durationMs <= 0 ? -1 : Bridge.durationMs);
        if (Bridge.art != null) {
            m.putBitmap(MediaMetadata.METADATA_KEY_ALBUM_ART, Bridge.art);
        }
        s.setMetadata(m.build());

        long can = PlaybackState.ACTION_PLAY | PlaybackState.ACTION_PAUSE | PlaybackState.ACTION_PLAY_PAUSE
                | PlaybackState.ACTION_SKIP_TO_NEXT | PlaybackState.ACTION_SKIP_TO_PREVIOUS
                | PlaybackState.ACTION_STOP;
        if (!Bridge.live) {
            can |= PlaybackState.ACTION_SEEK_TO;
        }
        int state = Bridge.buffering ? PlaybackState.STATE_BUFFERING
                : Bridge.playing ? PlaybackState.STATE_PLAYING : PlaybackState.STATE_PAUSED;
        s.setPlaybackState(new PlaybackState.Builder()
                .setActions(can)
                .setState(state, Bridge.live ? PlaybackState.PLAYBACK_POSITION_UNKNOWN : Bridge.positionMs,
                        state == PlaybackState.STATE_PLAYING ? 1 : 0, Bridge.at)
                .build());

        c.getSystemService(NotificationManager.class).notify(ID, notification(c));
    }

    @SuppressWarnings("deprecation") // Notification.Builder's large icon and actions are the platform's own
    private static Notification notification(Context c) {
        c.getSystemService(NotificationManager.class).createNotificationChannel(
                new NotificationChannel(CHANNEL, "Playback", NotificationManager.IMPORTANCE_LOW));
        Notification.Builder n = new Notification.Builder(c, CHANNEL)
                .setSmallIcon(R.drawable.ic_stat)
                .setShowWhen(false)
                .setOnlyAlertOnce(true)
                .setVisibility(Notification.VISIBILITY_PUBLIC)
                .setContentIntent(openApp(c));
        if (!Bridge.has) {
            return n.setContentTitle("Nadavoria").build();
        }
        boolean active = active();
        n.setContentTitle(Bridge.title)
                .setContentText(Bridge.artist)
                .setLargeIcon(Bridge.art)
                .setOngoing(active)
                .setDeleteIntent(PendingIntent.getService(c, 100,
                        new Intent(c, PlayService.class).putExtra(SWIPED, true), PendingIntent.FLAG_IMMUTABLE))
                .addAction(button(c, android.R.drawable.ic_media_previous, "Previous", PREVIOUS))
                .addAction(active
                        ? button(c, android.R.drawable.ic_media_pause, "Pause", PAUSE)
                        : button(c, android.R.drawable.ic_media_play, "Play", PLAY))
                .addAction(button(c, android.R.drawable.ic_media_next, "Next", NEXT))
                .setStyle(new Notification.MediaStyle()
                        .setMediaSession(session(c).getSessionToken())
                        .setShowActionsInCompactView(0, 1, 2));
        return n.build();
    }

    private static Notification.Action button(Context c, int icon, String name, int what) {
        PendingIntent p = PendingIntent.getForegroundService(c, what,
                new Intent(c, PlayService.class).putExtra(WHAT, what), PendingIntent.FLAG_IMMUTABLE);
        return new Notification.Action.Builder(Icon.createWithResource(c, icon), name, p).build();
    }

    private boolean front() {
        try {
            Notification n = notification(this);
            if (Build.VERSION.SDK_INT >= 29) {
                startForeground(ID, n, ServiceInfo.FOREGROUND_SERVICE_TYPE_MEDIA_PLAYBACK);
            } else {
                startForeground(ID, n);
            }
            foreground = true;
            return true;
        } catch (IllegalStateException e) {
            Log.w(Bridge.TAG, "Android did not let playback come to the front", e);
            return false;
        }
    }

    @Override
    public int onStartCommand(Intent intent, int flags, int id) {
        running = this;
        startId = id;
        if (intent != null && intent.hasExtra(SWIPED)) {
            // Android 14 lets even a playing one be swiped: then it comes back.
            if (active()) {
                apply(this);
            } else {
                end(this);
            }
            return START_NOT_STICKY;
        }
        // Every other start owes a startForeground within seconds, also when all was hidden meanwhile.
        front();
        if (!Bridge.has) {
            // Hidden meanwhile, or a button of a notification that outlived its process.
            end(this);
            return START_NOT_STICKY;
        }
        if (intent != null && intent.hasExtra(WHAT)) {
            command(this, intent.getIntExtra(WHAT, PAUSE), 0);
        }
        apply(this);
        return START_NOT_STICKY;
    }

    @Override
    public void onTaskRemoved(Intent root) {
        command(this, PAUSE, 0);
        end(this);
        // A moment for the player to take the pause and save.
        Bridge.MAIN.postDelayed(() -> Process.killProcess(Process.myPid()), 300);
    }

    @Override
    public void onDestroy() {
        if (running == this) {
            running = null;
            foreground = false;
            hold(this);
        }
    }

    @Override
    public IBinder onBind(Intent intent) {
        return null;
    }
}
