//! NSH secure storage reads the existing Keychain items and v1 encrypted files.
//! Keep the service, account and alias stable across GUI, terminal and rollback.
use super::{SERVICE, io, unavailable};
use nsh_secure_storage::{SecureStorage, SecureStorageError, SecureStorageOptions};
use std::sync::{OnceLock, mpsc};
use zeroize::Zeroizing;

const WINDOWS_ACCOUNT: &str = "nsh_secure_storage";

fn options() -> SecureStorageOptions {
    let mut options = SecureStorageOptions::default();
    let p = &mut options.platform;
    p.macos.apple.account_name = SERVICE.into();
    p.macos.uses_data_protection_keychain = false;
    p.macos.login_keychain_fallback = false;
    p.ios.apple.account_name = SERVICE.into();
    p.ios.apple.accessibility = nsh_secure_storage::KeychainAccessibility::UnlockedThisDevice;
    p.android.storage_namespace = Some(SERVICE.into());
    p.android.reset_on_error = false;
    p.windows.app_id = Some(SERVICE.into());
    p.windows.account_name = WINDOWS_ACCOUNT.into();
    p.windows.reset_on_error = false;
    options
}

// The synchronous session and HTTP workers can already be inside Tokio.
// Own the thread-affine store on one lazy worker, never nest block_on.
type Job = Box<dyn FnOnce(SecureStorage, &tokio::runtime::Runtime) + Send>;

fn access<T: Send + 'static>(
    work: impl AsyncFnOnce(SecureStorage) -> Result<T, SecureStorageError> + Send + 'static,
) -> io::Result<T> {
    static JOBS: OnceLock<mpsc::Sender<Job>> = OnceLock::new();
    let queue = JOBS.get_or_init(|| {
        let (tx, rx) = mpsc::channel::<Job>();
        let _ = std::thread::Builder::new()
            .name("music-vault".into())
            .spawn(move || {
                let Ok(runtime) = tokio::runtime::Builder::new_current_thread().build() else {
                    return;
                };
                #[cfg(not(test))]
                let store = SecureStorage::new(options());
                #[cfg(test)]
                let store = SecureStorage::memory();
                for job in rx {
                    job(store, &runtime);
                }
            });
        tx
    });
    let (tx, rx) = mpsc::sync_channel(1);
    queue
        .send(Box::new(move |store, rt| {
            let _ = tx.send(rt.block_on(work(store)).map_err(|_| unavailable()));
        }))
        .map_err(|_| unavailable())?;
    rx.recv().map_err(|_| unavailable())?
}

#[cfg(test)]
thread_local! {
    pub(super) static FAIL_NEXT_READ: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

pub(super) fn get(key: &str) -> io::Result<Vec<u8>> {
    #[cfg(test)]
    if FAIL_NEXT_READ.replace(false) {
        return Err(unavailable());
    }
    let key = key.to_owned();
    let mut value = access(async move |store| store.read(&key, &Default::default()).await)?
        .ok_or_else(unavailable)?;
    Ok(std::mem::take(&mut *value).into_bytes())
}

pub(super) fn put(key: &str, value: &[u8]) -> io::Result<()> {
    let key = key.to_owned();
    let value = Zeroizing::new(
        std::str::from_utf8(value)
            .map_err(|_| unavailable())?
            .to_owned(),
    );
    #[cfg(all(not(test), any(windows, target_os = "android")))]
    let _lock = file_lock()?;
    access(async move |store| store.write(&key, Some(&value), &Default::default()).await)
}

pub(super) fn remove(key: &str) -> io::Result<()> {
    let key = key.to_owned();
    #[cfg(all(not(test), any(windows, target_os = "android")))]
    let _lock = file_lock()?;
    access(async move |store| store.delete(&key, &Default::default()).await)
}

// The library serializes writers within a process. Also take the same lock
// as older app builds before updating a shared Android or Windows file.
#[cfg(all(not(test), any(windows, target_os = "android")))]
fn file_lock() -> io::Result<std::fs::File> {
    let path = lock_path()?;
    std::fs::create_dir_all(path.parent().ok_or_else(unavailable)?)?;
    let file = std::fs::File::options()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(path)?;
    file.lock()?;
    Ok(file)
}

#[cfg(all(not(test), windows))]
fn lock_path() -> io::Result<std::path::PathBuf> {
    let root = std::env::var_os("LOCALAPPDATA").ok_or_else(unavailable)?;
    Ok(windows_lock_path(std::path::Path::new(&root)))
}

#[cfg(any(windows, all(test, target_os = "macos")))]
fn windows_lock_path(root: &std::path::Path) -> std::path::PathBuf {
    use sha2::{Digest, Sha256};
    let hash = |value: &str| {
        Sha256::digest(value)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>()
    };
    root.join("nsh-secure-storage")
        .join(hash(SERVICE))
        .join(format!("{}.lock", hash(WINDOWS_ACCOUNT)))
}

#[cfg(all(not(test), target_os = "android"))]
fn lock_path() -> io::Result<std::path::PathBuf> {
    use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
    use nsh_android::jni::objects::JString;
    crate::android::with_context(|env, context| {
        let dir = env
            .call_method(context, "getNoBackupFilesDir", "()Ljava/io/File;", &[])?
            .l()?;
        let path = JString::from(
            env.call_method(dir, "getAbsolutePath", "()Ljava/lang/String;", &[])?
                .l()?,
        );
        let path: String = env.get_string(&path)?.into();
        Ok(std::path::PathBuf::from(path)
            .join("nsh-secure-storage")
            .join(format!("{}.lock", URL_SAFE_NO_PAD.encode(SERVICE))))
    })
    .map_err(|_| unavailable())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserves_platform_names_and_never_resets_on_error() {
        let p = options().platform;
        let app = "io.github.duskriver.nsh-music";
        assert_eq!(p.macos.apple.account_name, app);
        assert!(!p.macos.uses_data_protection_keychain && !p.macos.login_keychain_fallback);
        assert_eq!(p.ios.apple.account_name, app);
        assert_eq!(
            p.ios.apple.accessibility,
            nsh_secure_storage::KeychainAccessibility::UnlockedThisDevice
        );
        assert_eq!(p.android.storage_namespace.as_deref(), Some(app));
        assert_eq!(p.windows.app_id.as_deref(), Some(app));
        assert_eq!(p.windows.account_name, "nsh_secure_storage");
        assert!(!p.android.reset_on_error && !p.windows.reset_on_error);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn session_and_http_workers_share_one_store() {
        let key = "test-session-worker";
        put(key, b"fixture").unwrap();
        std::thread::spawn(move || {
            assert_eq!(get(key).unwrap(), b"fixture");
            remove(key).unwrap();
        })
        .join()
        .unwrap();
        assert!(get(key).is_err());
    }

    #[cfg(any(target_os = "macos", windows))]
    #[tokio::test(flavor = "current_thread")]
    async fn windows_reads_the_v1_file_next_to_the_existing_lock() {
        use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
        use nsh_secure_storage::WindowsBackend;
        use std::sync::Arc;

        // v0.1.10 wrote this file for "fixture1" with a mock key of 32 Z bytes.
        const FILE: &str = r#"{"version":1,"records":{"bnNoLW11c2ljLXYxOjExMTExMTExMTExMTExMTExMTExMTExMTExMTExMTEx":{"nonce":"R8zJM9rbNi+MqhfY","ciphertext":"4QInerpObSwfWa4Lz1NMy2h3Alol4Z9x"}}}"#;
        let key = "nsh-music-v1:11111111111111111111111111111111";
        let temp = tempfile::tempdir().unwrap();
        let file = windows_lock_path(temp.path()).with_extension("values");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, FILE).unwrap();
        let vault: Arc<keyring_core::CredentialStore> = keyring_core::mock::Store::new().unwrap();
        vault
            .build(
                &URL_SAFE_NO_PAD.encode(SERVICE),
                &URL_SAFE_NO_PAD.encode(WINDOWS_ACCOUNT),
                None,
            )
            .unwrap()
            .set_secret(&[b'Z'; 32])
            .unwrap();
        let backend = WindowsBackend::new(vault, temp.path().join("nsh-secure-storage"));
        let store = SecureStorage::with_backend(Arc::new(backend), options());
        let value = store.read(key, &Default::default()).await.unwrap().unwrap();
        assert_eq!(value.as_str(), "fixture1");
        store.delete(key, &Default::default()).await.unwrap();
        assert!(
            store
                .read(key, &Default::default())
                .await
                .unwrap()
                .is_none()
        );
        // NSH preserves the empty v1 container after deleting its last entry.
        if file.exists() {
            let empty: serde_json::Value =
                serde_json::from_slice(&std::fs::read(file).unwrap()).unwrap();
            assert_eq!(empty, serde_json::json!({"version": 1, "records": {}}));
        }
    }

    #[cfg(target_os = "macos")]
    #[tokio::test(flavor = "current_thread")]
    async fn temporary_keychain_is_readable_in_both_directions() {
        use security_framework::os::macos::keychain::CreateOptions;
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("fixture.keychain");
        let legacy = CreateOptions::new()
            .password("test-only")
            .prompt_user(false)
            .create(&path)
            .unwrap();
        struct Delete(std::path::PathBuf);
        impl Drop for Delete {
            fn drop(&mut self) {
                let _ = std::process::Command::new("/usr/bin/security")
                    .arg("delete-keychain")
                    .arg(&self.0)
                    .status();
            }
        }
        let _cleanup = Delete(path.clone());
        let mut config = options();
        config.platform.macos.keychain_path = Some(path);
        let store = SecureStorage::new(config);
        let key = "nsh-music-v1:0123456789abcdef0123456789abcdef";
        legacy
            .set_generic_password(SERVICE, key, b"old fixture")
            .unwrap();
        let value = store.read(key, &Default::default()).await.unwrap().unwrap();
        assert_eq!(value.as_str(), "old fixture");
        store.delete(key, &Default::default()).await.unwrap();
        assert!(legacy.find_generic_password(SERVICE, key).is_err());
        store
            .write(key, Some("new fixture"), &Default::default())
            .await
            .unwrap();
        let (value, item) = legacy.find_generic_password(SERVICE, key).unwrap();
        assert_eq!(value.as_ref(), b"new fixture");
        item.delete();
        assert!(
            store
                .read(key, &Default::default())
                .await
                .unwrap()
                .is_none()
        );
    }
}
