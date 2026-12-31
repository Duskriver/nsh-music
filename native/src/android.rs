//! JNI access to NSH's process-wide Android application context.

use nsh_android::jni::{
    JNIEnv,
    errors::Result,
    objects::{GlobalRef, JClass, JObject, JValue},
};

pub(crate) fn with_context<T>(
    call: impl FnOnce(&mut JNIEnv<'_>, &JObject<'_>) -> Result<T>,
) -> Result<T> {
    nsh_android::with_env(|env| {
        // Application context lives for the process and is available on the session thread.
        let android = ndk_context::android_context();
        let context = unsafe { JObject::from_raw(android.context().cast()) };
        call(env, &context)
    })
}

/// Keeps Android Wi-Fi multicast reception enabled for the owning mDNS daemon.
pub(crate) struct MulticastLock(GlobalRef);

impl MulticastLock {
    pub(crate) fn acquire() -> Result<Self> {
        with_context(|env, context| {
            let loader = env
                .call_method(context, "getClassLoader", "()Ljava/lang/ClassLoader;", &[])?
                .l()?;
            let name = env.new_string("io.github.duskriver.nshmusic.RoomDiscovery")?;
            let class = env
                .call_method(
                    loader,
                    "loadClass",
                    "(Ljava/lang/String;)Ljava/lang/Class;",
                    &[JValue::Object(&name)],
                )?
                .l()?;
            let lock = env
                .call_static_method(
                    JClass::from(class),
                    "acquire",
                    "(Landroid/content/Context;)Landroid/net/wifi/WifiManager$MulticastLock;",
                    &[JValue::Object(context)],
                )?
                .l()?;
            Ok(Self(env.new_global_ref(lock)?))
        })
    }
}

impl Drop for MulticastLock {
    fn drop(&mut self) {
        if let Err(error) = with_context(|env, _| {
            env.call_method(self.0.as_obj(), "release", "()V", &[])?;
            Ok(())
        }) {
            log::warn!("release music room multicast lock: {error}");
        }
    }
}
