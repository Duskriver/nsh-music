package io.github.duskriver.nshmusic;

import android.app.Notification;
import android.app.Service;
import android.content.Intent;
import android.content.pm.ServiceInfo;
import android.os.Build;
import android.os.IBinder;
import android.os.PowerManager;

/** Keeps the native playback session running while the activity is away. */
public final class PlaybackService extends Service {
    private PowerManager.WakeLock playbackLock;

    @Override public int onStartCommand(Intent intent, int flags, int startId) {
        MediaBridge bridge = MediaBridge.current;
        if (bridge != null && intent != null) {
            bridge.serviceStarted(this, intent, startId);
        } else {
            if (intent != null && MediaBridge.START.equals(intent.getAction())) {
                // The engine can shut down while a foreground start is in flight.
                startForeground(MediaBridge.NOTIFICATION_ID, MediaBridge.notificationBuilder(this)
                        .setContentTitle("nsh-music").build());
                stopForeground(STOP_FOREGROUND_REMOVE);
            }
            PlaybackWidget.refresh(this);
            stopSelf(startId);
        }
        return START_NOT_STICKY;
    }

    void promote(Notification notification, boolean playback, boolean room, boolean connected) {
        if (Build.VERSION.SDK_INT >= 29) {
            int types = (playback ? ServiceInfo.FOREGROUND_SERVICE_TYPE_MEDIA_PLAYBACK : 0)
                    | (room ? ServiceInfo.FOREGROUND_SERVICE_TYPE_CONNECTED_DEVICE : 0);
            startForeground(MediaBridge.NOTIFICATION_ID, notification, types);
        } else {
            startForeground(MediaBridge.NOTIFICATION_ID, notification);
        }
        // Searching alone needs multicast, but shouldn't keep an idle CPU awake.
        if (!playback && !connected) {
            releaseLock();
        } else if (playbackLock == null) {
            playbackLock = getSystemService(PowerManager.class)
                    .newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "nsh-music:playback");
            playbackLock.acquire();
        }
    }

    void releaseLock() {
        if (playbackLock != null) {
            playbackLock.release();
            playbackLock = null;
        }
    }

    @Override public IBinder onBind(Intent intent) { return null; }

    @Override public void onDestroy() {
        releaseLock();
        MediaBridge bridge = MediaBridge.current;
        if (bridge != null) bridge.serviceDestroyed(this);
        super.onDestroy();
    }
}
