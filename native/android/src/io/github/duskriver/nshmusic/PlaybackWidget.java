package io.github.duskriver.nshmusic;

import android.app.PendingIntent;
import android.appwidget.AppWidgetManager;
import android.appwidget.AppWidgetProvider;
import android.content.ComponentName;
import android.content.Context;
import android.content.Intent;
import android.graphics.Bitmap;
import android.util.Log;
import android.widget.RemoteViews;

/** A passive view of the media session. No polling, second player or persisted artwork. */
public final class PlaybackWidget extends AppWidgetProvider {
    @Override public void onUpdate(Context context, AppWidgetManager manager, int[] ids) {
        refresh(context);
    }

    static void refresh(Context context) {
        try {
            AppWidgetManager manager = AppWidgetManager.getInstance(context);
            int[] ids = manager.getAppWidgetIds(new ComponentName(context, PlaybackWidget.class));
            if (ids.length == 0) return;
            Controls controls = new Controls(context);
            if (MediaBridge.current != null) MediaBridge.current.fillWidget(controls);
            manager.updateAppWidget(ids, controls.views);
        } catch (RuntimeException error) {
            // A launcher or Binder failure must not interrupt music or audio focus.
            Log.w("NshMusicMedia", "Updating playback widget", error);
        }
    }

    static final class Controls {
        private final Context context;
        private final RemoteViews views;

        Controls(Context context) {
            this.context = context;
            String pkg = context.getPackageName();
            views = new RemoteViews(pkg, resource("layout", "music_widget"));
            Intent launch = context.getPackageManager().getLaunchIntentForPackage(pkg);
            PendingIntent open = launch == null ? null
                    : PendingIntent.getActivity(context, 0, launch, PendingIntent.FLAG_IMMUTABLE);
            views.setOnClickPendingIntent(id("root"), open);
            // Launchers can reapply updates to the previous view. Explicitly
            // clear the previous track, artwork and command intents.
            views.setTextViewText(id("title"), "nsh-music");
            String prompt = context.getString(resource("string", "music_open"));
            views.setTextViewText(id("artist"), prompt);
            int icon = context.getApplicationInfo().icon;
            views.setImageViewResource(id("cover"), icon == 0 ? android.R.drawable.ic_menu_gallery : icon);
            views.setImageViewResource(id("toggle"), android.R.drawable.ic_media_play);
            views.setContentDescription(id("toggle"), prompt);
            button("previous", null);
            button("toggle", open);
            button("next", null);
        }

        // The framework links library resources after javac, without a generated R class.
        private int resource(String type, String name) {
            return context.getResources().getIdentifier(name, type, context.getPackageName());
        }

        private int id(String name) { return resource("id", "music_" + name); }

        void bind(String title, String artist, Bitmap cover, boolean playing,
                  PendingIntent previous, PendingIntent toggle, PendingIntent next) {
            views.setTextViewText(id("title"), title);
            views.setTextViewText(id("artist"), artist);
            if (cover != null) views.setImageViewBitmap(id("cover"), cover);
            views.setImageViewResource(id("toggle"), playing
                    ? android.R.drawable.ic_media_pause : android.R.drawable.ic_media_play);
            views.setContentDescription(id("toggle"),
                    context.getString(resource("string", playing ? "music_pause" : "music_play")));
            button("previous", previous);
            button("toggle", toggle);
            button("next", next);
        }

        private void button(String name, PendingIntent action) {
            views.setBoolean(id(name), "setEnabled", action != null);
            views.setFloat(id(name), "setAlpha", action == null ? 0.35f : 1f);
            views.setOnClickPendingIntent(id(name), action);
        }
    }
}
