//! The Android music session's connection to the framework media service.

use std::{
    ffi::c_void,
    sync::{
        Mutex,
        atomic::{AtomicI64, Ordering},
    },
};

use nsh_android::jni::{
    JNIEnv, NativeMethod,
    errors::Result,
    objects::{GlobalRef, JClass, JValue},
};

use super::MediaCommand;
use crate::{android::with_context, music::model::Player};

pub(crate) enum Event {
    Command(MediaCommand, Option<f64>),
    Focus(bool),
}

type Listener = Box<dyn Fn(Event) + Send>;
static LISTENER: Mutex<Option<(i64, Listener)>> = Mutex::new(None);
static NEXT_ID: AtomicI64 = AtomicI64::new(1);

pub(crate) struct Backend {
    bridge: GlobalRef,
    id: i64,
    last: Player,
    room: (bool, bool),
}

impl Backend {
    pub(crate) fn new(
        listener: impl Fn(Event) + Send + 'static,
    ) -> Option<Self> {
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let bridge = with_context(|env, context| {
            // FindClass on the Rust session thread only sees the boot class path.
            let loader = env
                .call_method(context, "getClassLoader", "()Ljava/lang/ClassLoader;", &[])?
                .l()?;
            let name = env.new_string("io.github.duskriver.nshmusic.MediaBridge")?;
            let class = env
                .call_method(
                    &loader,
                    "loadClass",
                    "(Ljava/lang/String;)Ljava/lang/Class;",
                    &[JValue::Object(&name)],
                )?
                .l()?;
            let class = JClass::from(class);
            env.register_native_methods(
                &class,
                &[NativeMethod {
                    name: "nativeCommand".into(),
                    sig: "(JIJ)V".into(),
                    fn_ptr: native_command as *mut c_void,
                }],
            )?;
            let bridge = env.new_object(
                &class,
                "(Landroid/content/Context;J)V",
                &[JValue::Object(context), JValue::Long(id)],
            )?;
            env.new_global_ref(bridge)
        });
        match bridge {
            Ok(bridge) => {
                if let Ok(mut slot) = LISTENER.lock() {
                    *slot = Some((id, Box::new(listener)));
                }
                Some(Self {
                    bridge,
                    id,
                    last: Player::default(),
                    room: (false, false),
                })
            }
            Err(error) => {
                log::warn!("Android media controls: {error}");
                None
            }
        }
    }

    /// Mirrors the engine's current track and playback state, even with no activity.
    pub(crate) fn publish(&mut self, player: &Player) {
        let last = &self.last;
        let metadata_changed = player.track_uri != last.track_uri
            || player.title != last.title
            || player.artist != last.artist
            || player.album != last.album
            || player.artwork != last.artwork
            || player.duration_ms != last.duration_ms;
        let state = playback_state(player);
        if !metadata_changed
            && state == playback_state(last)
            && player.position_ms == last.position_ms
            && player.can_previous == last.can_previous
            && player.can_next == last.can_next
        {
            return;
        }
        let result = self.call(|env, bridge| {
            if metadata_changed {
                let track = env.new_string(&player.track_uri)?;
                let title = env.new_string(&player.title)?;
                let artist = env.new_string(&player.artist)?;
                let album = env.new_string(&player.album)?;
                let artwork = env.new_string(&player.artwork)?;
                env.call_method(bridge.as_obj(), "setMetadata",
                    "(Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;J)V",
                    &[
                        JValue::Object(&track), JValue::Object(&title), JValue::Object(&artist),
                        JValue::Object(&album), JValue::Object(&artwork),
                        JValue::Long(player.duration_ms as i64),
                    ],
                )?;
            }
            env.call_method(bridge.as_obj(), "setPlayback", "(IJZZ)V", &[
                JValue::Int(state), JValue::Long(player.position_ms as i64),
                JValue::Bool(player.can_previous.into()), JValue::Bool(player.can_next.into()),
            ])?;
            Ok(())
        });
        if result.is_ok() {
            self.last = player.clone();
        }
    }

    // Driven by the native room, even when the activity and TSX are suspended.
    pub(crate) fn set_room(&mut self, enabled: bool, connected: bool) {
        if self.room == (enabled, connected) {
            return;
        }
        if self.call(|env, bridge| {
            env.call_method(bridge.as_obj(), "setRoom", "(ZZ)V", &[
                JValue::Bool(enabled.into()), JValue::Bool(connected.into()),
            ])?;
            Ok(())
        }).is_ok() {
            self.room = (enabled, connected);
        }
    }

    pub(crate) fn request_focus(&self) -> bool {
        self.call(|env, bridge| {
            env.call_method(bridge.as_obj(), "requestFocus", "()Z", &[])?
                .z()
        })
        .unwrap_or(false)
    }

    fn call<T>(&self, call: impl FnOnce(&mut JNIEnv<'_>, &GlobalRef) -> Result<T>) -> Result<T> {
        with_context(|env, _| call(env, &self.bridge)).inspect_err(|error| {
            log::warn!("Android media controls: {error}");
        })
    }
}

impl Drop for Backend {
    fn drop(&mut self) {
        if let Ok(mut slot) = LISTENER.lock()
            && slot.as_ref().is_some_and(|(id, _)| *id == self.id)
        {
            *slot = None;
        }
        let _ = self.call(|env, bridge| {
            env.call_method(bridge.as_obj(), "close", "()V", &[])?;
            Ok(())
        });
    }
}

fn playback_state(player: &Player) -> i32 {
    // android.media.session.PlaybackState.STATE_*
    match (
        player.playing,
        player.buffering,
        player.track_uri.is_empty(),
    ) {
        (true, true, _) => 6,   // BUFFERING
        (true, false, _) => 3,  // PLAYING
        (false, _, false) => 2, // PAUSED
        (false, _, true) => 0,  // NONE
    }
}

extern "system" fn native_command(
    _env: JNIEnv<'_>,
    _class: JClass<'_>,
    id: i64,
    code: i32,
    position_ms: i64,
) {
    let event = match code {
        1 => Event::Command(MediaCommand::Play, None),
        2 => Event::Command(MediaCommand::Pause, None),
        3 => Event::Command(MediaCommand::Next, None),
        4 => Event::Command(MediaCommand::Previous, None),
        5 => Event::Command(MediaCommand::Seek, Some(position_ms as f64)),
        7 => Event::Focus(true),
        8 => Event::Focus(false),
        _ => return,
    };
    if let Ok(slot) = LISTENER.lock()
        && let Some((_, listener)) = slot.as_ref().filter(|(owner, _)| *owner == id)
    {
        listener(event);
    }
}
