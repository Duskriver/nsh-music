//! JNI access to NSH's process-wide Android application context.

use jni::{JNIEnv, JavaVM, errors::Result, objects::JObject};

pub(crate) fn with_context<T>(
    call: impl FnOnce(&mut JNIEnv<'_>, &JObject<'_>) -> Result<T>,
) -> Result<T> {
    let android = ndk_context::android_context();
    // NSH initializes ndk-context before app code and keeps both references alive
    // for the life of the process.
    let vm = unsafe { JavaVM::from_raw(android.vm().cast()) }?;
    let mut env = vm.attach_current_thread()?;
    env.with_local_frame(24, |env| {
        let context = unsafe { JObject::from_raw(android.context().cast()) };
        let result = call(env, &context);
        if let Err(jni::errors::Error::JavaException) = &result {
            env.exception_describe()?;
            env.exception_clear()?;
        }
        result
    })
}
