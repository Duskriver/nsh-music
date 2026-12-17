//! Only the IV and ciphertext leave Android Keystore on writes. Use the
//! app's class loader because the session thread is attached from Rust.
use super::{PathBuf, SERVICE, URL_SAFE_NO_PAD, io, unavailable};
use crate::android::with_context;
use base64::Engine as _;
use jni::objects::{JByteArray, JClass, JString, JValue};

pub(super) fn path() -> io::Result<PathBuf> {
    with_context(|env, context| {
        let dir = env
            .call_method(context, "getNoBackupFilesDir", "()Ljava/io/File;", &[])?
            .l()?;
        let path = JString::from(
            env.call_method(dir, "getAbsolutePath", "()Ljava/lang/String;", &[])?
                .l()?,
        );
        let path: String = env.get_string(&path)?.into();
        Ok(PathBuf::from(path)
            .join("nsh-secure-storage")
            .join(format!("{}.json", URL_SAFE_NO_PAD.encode(SERVICE))))
    })
    .map_err(|_| unavailable())
}

fn transform(key: &str, bytes: &[u8], nonce: &[u8], create: bool) -> io::Result<Vec<u8>> {
    with_context(|env, context| {
        let loader = env
            .call_method(context, "getClassLoader", "()Ljava/lang/ClassLoader;", &[])?
            .l()?;
        let class = env.new_string("io.github.duskriver.nshmusic.SessionKey")?;
        let class = JClass::from(
            env.call_method(
                loader,
                "loadClass",
                "(Ljava/lang/String;)Ljava/lang/Class;",
                &[JValue::Object(&class)],
            )?
            .l()?,
        );
        let service = env.new_string(SERVICE)?;
        let key = env.new_string(key)?;
        let bytes = env.byte_array_from_slice(bytes)?;
        let nonce = env.byte_array_from_slice(nonce)?;
        let result = env
            .call_static_method(
                class,
                "transform",
                "(Ljava/lang/String;Ljava/lang/String;[B[BZ)[B",
                &[
                    JValue::Object(&service),
                    JValue::Object(&key),
                    JValue::Object(&bytes),
                    JValue::Object(&nonce),
                    JValue::Bool(create.into()),
                ],
            )?
            .l()?;
        env.convert_byte_array(JByteArray::from(result))
    })
    .map_err(|_| unavailable())
}

pub(super) fn seal(key: &str, bytes: &[u8], create: bool) -> io::Result<([u8; 12], Vec<u8>)> {
    let result = transform(key, bytes, &[], create)?;
    let (iv, encrypted) = result.split_first_chunk::<12>().ok_or_else(unavailable)?;
    Ok((*iv, encrypted.to_vec()))
}

pub(super) fn open(key: &str, nonce: [u8; 12], bytes: &[u8]) -> io::Result<Vec<u8>> {
    transform(key, bytes, &nonce, false)
}
