//! A window flag belongs to the foreground activity. PlaybackService's
//! separate audio wake lock must outlive that activity.

use jni::objects::{GlobalRef, JClass, JValue};

pub(super) struct Guard(GlobalRef);

pub(super) fn acquire() -> Result<Guard, String> {
    crate::android::with_context(|env, context| {
        let Some(activity) = nsh_android::presenting_activity(env)? else {
            return Ok(None);
        };
        let loader = env
            .call_method(context, "getClassLoader", "()Ljava/lang/ClassLoader;", &[])?
            .l()?;
        let name = env.new_string("io.github.duskriver.nshmusic.MediaBridge$LyricsDisplay")?;
        let class = env
            .call_method(
                loader,
                "loadClass",
                "(Ljava/lang/String;)Ljava/lang/Class;",
                &[JValue::Object(&name)],
            )?
            .l()?;
        let request = env.new_object(
            JClass::from(class),
            "(Landroid/app/Activity;)V",
            &[JValue::Object(activity.as_obj())],
        )?;
        // Keep the release handle before changing anything on the window.
        let request = env.new_global_ref(request)?;
        env.call_method(request.as_obj(), "acquire", "()V", &[])?;
        Ok(Some(Guard(request)))
    })
    .map_err(|error| error.to_string())?
    .ok_or_else(|| "Lyrics display requires an activity".into())
}

impl Drop for Guard {
    fn drop(&mut self) {
        if let Err(error) = crate::android::with_context(|env, _| {
            env.call_method(self.0.as_obj(), "release", "()V", &[])?;
            Ok(())
        }) {
            log::warn!("Release Android lyrics display request: {error}");
        }
    }
}
