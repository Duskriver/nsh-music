package io.github.duskriver.nshmusic;

import android.app.Activity;
import android.app.Application;
import android.app.Notification;
import android.app.NotificationChannel;
import android.app.NotificationManager;
import android.app.PendingIntent;
import android.app.Service;
import android.content.BroadcastReceiver;
import android.content.Context;
import android.content.Intent;
import android.content.IntentFilter;
import android.graphics.Bitmap;
import android.graphics.BitmapFactory;
import android.graphics.drawable.Icon;
import android.media.AudioAttributes;
import android.media.AudioFocusRequest;
import android.media.AudioManager;
import android.media.MediaMetadata;
import android.media.session.MediaSession;
import android.media.session.PlaybackState;
import android.os.Build;
import android.os.Bundle;
import android.os.Handler;
import android.os.Looper;
import android.os.SystemClock;
import android.util.Log;
import android.view.Window;
import android.view.WindowManager;

import java.io.ByteArrayOutputStream;
import java.io.IOException;
import java.io.InputStream;
import java.net.URI;
import java.util.Arrays;
import java.util.WeakHashMap;
import java.util.concurrent.ArrayBlockingQueue;
import java.util.concurrent.CancellationException;
import java.util.concurrent.ExecutionException;
import java.util.concurrent.FutureTask;
import java.util.concurrent.ThreadPoolExecutor;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.TimeoutException;

import javax.net.ssl.HttpsURLConnection;

/** System controls for the Rust player. Mutable state belongs to the main looper. */
final class MediaBridge {
    private static final String TAG = "NshMusicMedia";
    private static final String CHANNEL = "playback";
    static final int NOTIFICATION_ID = 1;
    static final String START = "io.github.duskriver.nshmusic.START_PLAYBACK";
    private static final String COMMAND = "command";
    private static final int PLAY = 1, PAUSE = 2, NEXT = 3, PREVIOUS = 4, SEEK = 5, DISMISS = 6;
    private static final int FOCUS_GAINED = 7, FOCUS_LOST = 8;
    private static final AudioAttributes MUSIC = new AudioAttributes.Builder()
            .setUsage(AudioAttributes.USAGE_MEDIA)
            .setContentType(AudioAttributes.CONTENT_TYPE_MUSIC)
            .build();

    /** One request per visible lyrics view. The main looper owns the window counts. */
    static final class LyricsDisplay {
        private static final int KEEP = WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON;
        private static final WeakHashMap<Window, Integer> counts = new WeakHashMap<>();
        private final Activity activity;
        private final Window window;
        private boolean held;

        LyricsDisplay(Activity activity) {
            this.activity = activity;
            window = activity.getWindow();
        }

        void acquire() {
            Integer current = counts.get(window);
            int count = current == null ? 0 : current;
            if (count == 0) {
                if ((window.getAttributes().flags & KEEP) != 0) return;
                window.addFlags(KEEP);
            }
            counts.put(window, count + 1);
            held = true;
        }

        void release() {
            // The Rust guard can drop on the engine thread or after activity recreation.
            activity.runOnUiThread(() -> {
                if (!held) return;
                held = false;
                int count = counts.get(window);
                if (count == 1) {
                    counts.remove(window);
                    if (!activity.isDestroyed()) window.clearFlags(KEEP);
                } else {
                    counts.put(window, count - 1);
                }
            });
        }
    }

    // The process-wide Rust engine owns this bridge. The service runs in the same process.
    static MediaBridge current;

    private final Context context;
    private final long id;
    private final Handler main = new Handler(Looper.getMainLooper());
    private final AudioManager audio;
    private final NotificationManager notifications;
    private MediaSession session;
    private PendingIntent openApp;
    private PlaybackService service;
    private boolean startPending;
    private FutureTask<Boolean> focusAfterStart;
    private AudioFocusRequest focus;
    private int focusGeneration;
    private boolean focusInterrupted;
    private boolean resumeOnFocusGain;
    private boolean visible;
    private boolean roomEnabled, roomConnected;

    // A background launch may have been refused while restoring preferences.
    private final Application.ActivityLifecycleCallbacks lifecycle = new Application.ActivityLifecycleCallbacks() {
        @Override public void onActivityResumed(Activity activity) {
            if (current == MediaBridge.this && roomEnabled && service == null) startForeground(0);
        }
        @Override public void onActivityCreated(Activity activity, Bundle saved) {}
        @Override public void onActivityStarted(Activity activity) {}
        @Override public void onActivityPaused(Activity activity) {}
        @Override public void onActivityStopped(Activity activity) {}
        @Override public void onActivitySaveInstanceState(Activity activity, Bundle state) {}
        @Override public void onActivityDestroyed(Activity activity) {}
    };

    private String track = "", title = "", artist = "";
    private MediaMetadata metadata;
    private boolean metadataChanged;
    private String artworkUrl = "";
    private Bitmap cover;
    private final ThreadPoolExecutor artworkWorker = new ThreadPoolExecutor(0, 1, 15, TimeUnit.SECONDS,
            new ArrayBlockingQueue<>(1), new ThreadPoolExecutor.DiscardOldestPolicy());
    private int state = PlaybackState.STATE_NONE;
    private boolean canPrevious, canNext;

    MediaBridge(Context context, long id) {
        this.context = context;
        this.id = id;
        audio = context.getSystemService(AudioManager.class);
        notifications = context.getSystemService(NotificationManager.class);
        main.post(() -> current = this);
    }

    void setMetadata(String track, String title, String artist, String album, String artwork, long duration) {
        main.post(() -> {
            this.track = track;
            this.title = title;
            this.artist = artist;
            if (!artwork.equals(artworkUrl)) {
                artworkUrl = artwork;
                cover = null;
                artworkWorker.getQueue().clear();
                if (artwork.startsWith("https://")) artworkWorker.execute(() -> loadArtwork(artwork));
            }
            MediaMetadata.Builder builder = new MediaMetadata.Builder()
                    .putString(MediaMetadata.METADATA_KEY_MEDIA_ID, track)
                    .putString(MediaMetadata.METADATA_KEY_TITLE, title)
                    .putString(MediaMetadata.METADATA_KEY_ARTIST, artist)
                    .putString(MediaMetadata.METADATA_KEY_ALBUM, album);
            if (!artwork.isEmpty()) builder.putString(MediaMetadata.METADATA_KEY_ART_URI, artwork);
            if (cover != null) builder.putBitmap(MediaMetadata.METADATA_KEY_ART, cover);
            if (duration > 0) builder.putLong(MediaMetadata.METADATA_KEY_DURATION, duration);
            metadata = builder.build();
            metadataChanged = true;
        });
    }

    void setRoom(boolean enabled, boolean connected) {
        main.post(() -> {
            if (current != this) return;
            if (enabled != roomEnabled) {
                Application app = (Application) context.getApplicationContext();
                if (enabled) app.registerActivityLifecycleCallbacks(lifecycle);
                else app.unregisterActivityLifecycleCallbacks(lifecycle);
            }
            roomEnabled = enabled;
            roomConnected = enabled && connected;
            if (roomEnabled || ongoing()) {
                if (service == null) startForeground(0);
                else refreshForeground();
            } else if (state == PlaybackState.STATE_NONE) {
                hideControls();
            } else {
                stopForeground();
                if (visible) showNotification();
            }
        });
    }

    void setPlayback(int state, long position, boolean canPrevious, boolean canNext) {
        main.post(() -> {
            if (current != this) return;
            boolean wasPlaying = ongoing();
            boolean refresh = metadataChanged || state != this.state
                    || canPrevious != this.canPrevious || canNext != this.canNext;
            this.state = state;
            this.canPrevious = canPrevious;
            this.canNext = canNext;
            if (refresh) PlaybackWidget.refresh(context);

            if (!ongoing()) {
                focusInterrupted = false;
                if (!resumeOnFocusGain) releaseFocus();
            }
            if (state == PlaybackState.STATE_NONE) {
                resumeOnFocusGain = false;
                releaseFocus();
                if (!roomEnabled) hideControls();
                else if (service != null && refresh) {
                    if (session != null) {
                        session.release();
                        session = null;
                    }
                    refreshForeground();
                }
                return;
            }
            if (!ongoing() && !visible) return;
            if (session == null) makeSession();
            if (metadataChanged) {
                session.setMetadata(metadata);
                metadataChanged = false;
            }
            long actions = PlaybackState.ACTION_PLAY | PlaybackState.ACTION_PAUSE
                    | PlaybackState.ACTION_PLAY_PAUSE | PlaybackState.ACTION_STOP;
            if (!track.isEmpty()) actions |= PlaybackState.ACTION_SEEK_TO;
            if (canPrevious) actions |= PlaybackState.ACTION_SKIP_TO_PREVIOUS;
            if (canNext) actions |= PlaybackState.ACTION_SKIP_TO_NEXT;
            session.setPlaybackState(new PlaybackState.Builder().setActions(actions)
                    .setState(state, position, state == PlaybackState.STATE_PLAYING ? 1f : 0f,
                            SystemClock.elapsedRealtime()).build());
            session.setActive(true);

            if (ongoing() && service == null) {
                startForeground(0);
            } else if (refresh) {
                if (roomEnabled && service != null && wasPlaying != ongoing()) refreshForeground();
                else {
                    if (!ongoing() && !roomEnabled) stopForeground();
                    showNotification();
                }
            }
        });
    }

    /** Called by the Rust session thread before unpausing the audio sink. */
    boolean requestFocus() {
        FutureTask<Boolean> request = new FutureTask<>(this::acquireFocus);
        main.post(() -> {
            // A resume from the lock screen needs foreground priority before
            // Android lets it acquire audio focus.
            if (startPending && service == null) focusAfterStart = request;
            else request.run();
        });
        try {
            return request.get(2, TimeUnit.SECONDS);
        } catch (CancellationException cancelled) {
            return false;
        } catch (InterruptedException error) {
            Thread.currentThread().interrupt();
        } catch (ExecutionException | TimeoutException error) {
            Log.w(TAG, "Requesting audio focus", error);
        }
        request.cancel(false);
        return false;
    }

    private boolean acquireFocus() {
        if (current != this || (focusInterrupted && focus != null)) return false;
        if (focus != null) return true;
        int generation = ++focusGeneration;
        AudioFocusRequest pending = new AudioFocusRequest.Builder(AudioManager.AUDIOFOCUS_GAIN)
                .setAudioAttributes(MUSIC)
                .setOnAudioFocusChangeListener(change -> {
                    if (generation != focusGeneration) return;
                    if (change == AudioManager.AUDIOFOCUS_GAIN) {
                        if (resumeOnFocusGain) {
                            resumeOnFocusGain = false;
                            focusInterrupted = false;
                            send(FOCUS_GAINED, 0);
                        }
                    } else if (change == AudioManager.AUDIOFOCUS_LOSS_TRANSIENT) {
                        if (ongoing()) {
                            resumeOnFocusGain = true;
                            focusInterrupted = true;
                            send(FOCUS_LOST, 0);
                        }
                    } else if (change == AudioManager.AUDIOFOCUS_LOSS) {
                        resumeOnFocusGain = false;
                        pauseForInterruption();
                    }
                    // AUDIOFOCUS_LOSS_TRANSIENT_CAN_DUCK is ducked by Android automatically.
                }, main)
                .build();
        if (audio.requestAudioFocus(pending) != AudioManager.AUDIOFOCUS_REQUEST_GRANTED) {
            return false;
        }
        IntentFilter filter = new IntentFilter(AudioManager.ACTION_AUDIO_BECOMING_NOISY);
        if (Build.VERSION.SDK_INT >= 33) {
            context.registerReceiver(noisy, filter, Context.RECEIVER_NOT_EXPORTED);
        } else {
            context.registerReceiver(noisy, filter);
        }
        focus = pending;
        return true;
    }

    private void finishWaitingForForeground(boolean promoted) {
        if (focusAfterStart == null) return;
        FutureTask<Boolean> waiting = focusAfterStart;
        focusAfterStart = null;
        if (promoted) waiting.run();
        else waiting.cancel(false);
    }

    private static boolean allowedArtworkHost(URI uri) {
        if (!"https".equalsIgnoreCase(uri.getScheme())) return false;
        String host = uri.getHost();
        if (host == null) return false;
        String lower = host.toLowerCase(java.util.Locale.ROOT);
        return lower.equals("music.126.net") || lower.endsWith(".music.126.net");
    }

    private void loadArtwork(String url) {
        Bitmap image = null;
        try {
            URI currentUri = URI.create(url);
            for (int hop = 0; hop <= 3; hop++) {
                if (!allowedArtworkHost(currentUri)) return;
                HttpsURLConnection connection = (HttpsURLConnection) currentUri.toURL().openConnection();
                connection.setConnectTimeout(4000);
                connection.setReadTimeout(4000);
                connection.setInstanceFollowRedirects(false);
                try {
                    int code = connection.getResponseCode();
                    if (code == 301 || code == 302 || code == 303 || code == 307 || code == 308) {
                        String location = connection.getHeaderField("Location");
                        if (location == null || location.isEmpty() || hop == 3) return;
                        currentUri = currentUri.resolve(location);
                        continue;
                    }
                    if (code != 200) return;
                    try (InputStream input = connection.getInputStream()) {
                        ByteArrayOutputStream output = new ByteArrayOutputStream();
                        byte[] chunk = new byte[8192];
                        for (int read; (read = input.read(chunk)) != -1;) {
                            if (output.size() + read > 2 * 1024 * 1024) return;
                            output.write(chunk, 0, read);
                        }
                        byte[] bytes = output.toByteArray();
                        BitmapFactory.Options options = new BitmapFactory.Options();
                        options.inJustDecodeBounds = true;
                        BitmapFactory.decodeByteArray(bytes, 0, bytes.length, options);
                        options.inSampleSize = 1;
                        int edge = Math.max(options.outWidth, options.outHeight);
                        while (edge / options.inSampleSize > 512) options.inSampleSize *= 2;
                        options.inJustDecodeBounds = false;
                        image = BitmapFactory.decodeByteArray(bytes, 0, bytes.length, options);
                    }
                    break;
                } finally {
                    connection.disconnect();
                }
            }
        } catch (IOException | IllegalArgumentException error) {
            return;
        }
        if (image == null) return;
        final Bitmap decoded = image;
        main.post(() -> {
            if (current != this || !url.equals(artworkUrl)) return;
            cover = decoded;
            PlaybackWidget.refresh(context);
            metadata = new MediaMetadata.Builder(metadata)
                    .putBitmap(MediaMetadata.METADATA_KEY_ART, cover).build();
            if (session != null) session.setMetadata(metadata);
            if (visible) showNotification();
        });
    }

    private final BroadcastReceiver noisy = new BroadcastReceiver() {
        @Override public void onReceive(Context receiverContext, Intent intent) {
            if (AudioManager.ACTION_AUDIO_BECOMING_NOISY.equals(intent.getAction())) pauseForInterruption();
        }
    };

    private void pauseForInterruption() {
        focusInterrupted = true;
        releaseFocus();
        send(FOCUS_LOST, 0);
    }

    private void releaseFocus() {
        if (focus == null) return;
        ++focusGeneration;
        audio.abandonAudioFocusRequest(focus);
        try {
            context.unregisterReceiver(noisy);
        } catch (IllegalArgumentException ignored) {
        }
        focus = null;
    }

    private void makeSession() {
        session = new MediaSession(context, "nsh-music");
        Intent launch = context.getPackageManager().getLaunchIntentForPackage(context.getPackageName());
        if (launch != null) {
            openApp = PendingIntent.getActivity(context, 0, launch, PendingIntent.FLAG_IMMUTABLE);
            session.setSessionActivity(openApp);
        }
        session.setPlaybackToLocal(MUSIC);
        session.setCallback(new MediaSession.Callback() {
            @Override public void onPlay() { transport(PLAY); }
            @Override public void onPause() { transport(PAUSE); }
            @Override public void onStop() { transport(PAUSE); }
            @Override public void onSkipToNext() { transport(NEXT); }
            @Override public void onSkipToPrevious() { transport(PREVIOUS); }
            @Override public void onSeekTo(long position) { send(SEEK, position); }
        }, main);
        if (metadata != null) session.setMetadata(metadata);
    }

    void fillWidget(PlaybackWidget.Controls widget) {
        if (state == PlaybackState.STATE_NONE || track.isEmpty()) return;
        widget.bind(title, artist, cover, ongoing(),
                canPrevious ? actionIntent(PREVIOUS) : null,
                actionIntent(ongoing() ? PAUSE : PLAY),
                canNext ? actionIntent(NEXT) : null);
    }

    private boolean ongoing() {
        return state == PlaybackState.STATE_PLAYING || state == PlaybackState.STATE_BUFFERING;
    }

    private void transport(int command) {
        if (command == DISMISS) {
            resumeOnFocusGain = false;
            releaseFocus();
            if (!ongoing() && !roomEnabled) hideControls();
        } else if (command == PAUSE) {
            resumeOnFocusGain = false;
            send(PAUSE, 0);
        } else if (!track.isEmpty() && (command != NEXT || canNext)
                && (command != PREVIOUS || canPrevious)) {
            resumeOnFocusGain = false;
            if (service == null) startForeground(command);
            else send(command, 0);
        }
    }

    private Intent serviceIntent() {
        return new Intent(context, PlaybackService.class);
    }

    private void startForeground(int command) {
        if (startPending && command == 0) return;
        try {
            context.startForegroundService(serviceIntent().setAction(START).putExtra(COMMAND, command));
            startPending = true;
        } catch (IllegalStateException | SecurityException error) {
            Log.w(TAG, "Starting media playback service", error);
            if (ongoing() && !roomEnabled) send(PAUSE, 0);
        }
    }

    void serviceStarted(PlaybackService started, Intent intent, int startId) {
        int command = intent.getIntExtra(COMMAND, 0);
        if (!START.equals(intent.getAction())) {
            transport(command);
            if (service != started && !startPending) started.stopSelf(startId);
            return;
        }
        startPending = false;
        if (session == null) makeSession();
        try {
            // A queued start can arrive after the switch was turned off.
            started.promote(notification(), ongoing() || command != 0 || !roomEnabled,
                    roomEnabled, roomConnected);
        } catch (IllegalStateException | SecurityException error) {
            Log.w(TAG, "Promoting media playback service", error);
            finishWaitingForForeground(false);
            started.stopSelf(startId);
            if (ongoing() && !roomEnabled) send(PAUSE, 0);
            return;
        }
        service = started;
        visible = true;
        finishWaitingForForeground(true);
        if (command != 0) transport(command);
        if (!ongoing() && !roomEnabled) {
            // A resume command first goes through the Rust player. A no-op or
            // failed command must not hold foreground priority indefinitely.
            main.postDelayed(() -> {
                if (service == started && !ongoing() && !roomEnabled) {
                    stopForeground();
                    if (state == PlaybackState.STATE_NONE) hideControls();
                    else showNotification();
                }
            }, command == 0 ? 0 : 3000);
        }
    }

    private void refreshForeground() {
        try {
            service.promote(notification(), ongoing(), roomEnabled, roomConnected);
        } catch (IllegalStateException | SecurityException error) {
            Log.w(TAG, "Updating playback service", error);
        }
    }

    void serviceDestroyed(PlaybackService stopped) {
        if (service == stopped) {
            service = null;
            if (ongoing()) pauseForInterruption();
        }
    }

    private void stopForeground() {
        if (service == null) return;
        PlaybackService stopped = service;
        service = null;
        stopped.releaseLock();
        stopped.stopForeground(Service.STOP_FOREGROUND_DETACH);
        stopped.stopSelf();
    }

    private void hideControls() {
        stopForeground();
        notifications.cancel(NOTIFICATION_ID);
        visible = false;
        if (session != null) {
            session.release();
            session = null;
        }
    }

    private void showNotification() {
        notifications.notify(NOTIFICATION_ID, notification());
    }

    static Notification.Builder notificationBuilder(Context context) {
        context.getSystemService(NotificationManager.class).createNotificationChannel(
                new NotificationChannel(CHANNEL, "Music playback", NotificationManager.IMPORTANCE_LOW));
        return new Notification.Builder(context, CHANNEL)
                .setSmallIcon(android.R.drawable.ic_media_play)
                .setVisibility(Notification.VISIBILITY_PUBLIC)
                .setOnlyAlertOnce(true);
    }

    private Notification notification() {
        Notification.Builder builder = notificationBuilder(context)
                .setContentTitle(title.isEmpty() ? "nsh-music" : title)
                .setContentText(artist)
                .setContentIntent(openApp)
                .setLargeIcon(cover)
                .setOngoing(ongoing() || roomEnabled)
                .setDeleteIntent(actionIntent(DISMISS));
        if (roomEnabled && state == PlaybackState.STATE_NONE) {
            boolean zh = "zh".equals(context.getResources().getConfiguration().getLocales().get(0).getLanguage());
            return builder.setContentTitle("nsh-music").setLargeIcon((Bitmap) null)
                    .setContentText(roomConnected
                            ? (zh ? "局域网同步已连接" : "LAN sync connected")
                            : (zh ? "正在查找局域网设备" : "Looking for LAN devices"))
                    .build();
        }
        int[] indices = new int[3];
        int count = 0;
        if (canPrevious) {
            indices[count] = count++;
            builder.addAction(action(PREVIOUS, android.R.drawable.ic_media_previous, "Previous"));
        }
        indices[count] = count++;
        builder.addAction(ongoing() ? action(PAUSE, android.R.drawable.ic_media_pause, "Pause")
                : action(PLAY, android.R.drawable.ic_media_play, "Play"));
        if (canNext) {
            indices[count] = count++;
            builder.addAction(action(NEXT, android.R.drawable.ic_media_next, "Next"));
        }
        return builder.setStyle(new Notification.MediaStyle().setMediaSession(session.getSessionToken())
                .setShowActionsInCompactView(Arrays.copyOf(indices, count))).build();
    }

    private Notification.Action action(int command, int icon, String label) {
        return new Notification.Action.Builder(Icon.createWithResource(context, icon), label,
                actionIntent(command)).build();
    }

    private PendingIntent actionIntent(int command) {
        return PendingIntent.getService(context, command, serviceIntent().putExtra(COMMAND, command),
                PendingIntent.FLAG_IMMUTABLE);
    }

    void close() {
        main.post(() -> {
            if (roomEnabled) {
                ((Application) context.getApplicationContext()).unregisterActivityLifecycleCallbacks(lifecycle);
                roomEnabled = roomConnected = false;
            }
            artworkWorker.shutdownNow();
            finishWaitingForForeground(false);
            releaseFocus();
            hideControls();
            if (current == this) {
                current = null;
                PlaybackWidget.refresh(context);
            }
        });
    }

    private void send(int command, long position) {
        if (current == this) nativeCommand(id, command, position);
    }

    private static native void nativeCommand(long id, int command, long position);
}
