//! The profile directory contains only a random reference. Losing access to
//! the system store must never turn a new login into a plaintext file.
use std::{
    fs,
    io::{self, Write},
    path::Path,
    sync::{OnceLock, mpsc},
};

use nsh_secure_storage::SecureStorage;

const PREFIX: &str = "nsh-music-v1:";

#[cfg(not(test))]
fn store() -> SecureStorage {
    let mut options = nsh_secure_storage::SecureStorageOptions::default();
    let app = "io.github.duskriver.nsh-music";
    let p = &mut options.platform;
    p.macos.apple.account_name = app.into();
    // The desktop and terminal builds can be ad-hoc signed.
    p.macos.uses_data_protection_keychain = false;
    p.ios.apple.account_name = app.into();
    p.android.storage_namespace = Some(app.into());
    p.windows.app_id = Some(app.into());
    p.linux.account_name = app.into();
    SecureStorage::new(options)
}

#[cfg(test)]
fn store() -> SecureStorage {
    SecureStorage::memory()
}

// SecureStorage is thread-affine. Use one instance for the native session
// and all HTTP workers, even when called from inside another Tokio runtime.
type Job = Box<dyn FnOnce(SecureStorage, &tokio::runtime::Runtime) + Send>;
fn access<T: Send + 'static>(
    work: impl FnOnce(SecureStorage, &tokio::runtime::Runtime) -> io::Result<T> + Send + 'static,
) -> io::Result<T> {
    static JOBS: OnceLock<mpsc::Sender<Job>> = OnceLock::new();
    let queue = JOBS.get_or_init(|| {
        let (tx, rx) = mpsc::channel::<Job>();
        let _ = std::thread::Builder::new()
            .name("music-vault".into())
            .spawn(move || {
                let Ok(rt) = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                else {
                    return;
                };
                let vault = store();
                for job in rx {
                    job(vault, &rt);
                }
            });
        tx
    });
    let (tx, rx) = mpsc::channel();
    queue
        .send(Box::new(move |vault, rt| {
            let _ = tx.send(work(vault, rt));
        }))
        .map_err(|_| unavailable())?;
    rx.recv().map_err(|_| unavailable())?
}

fn unavailable() -> io::Error {
    io::Error::other("system credential store unavailable")
}

fn reference(text: &str) -> Option<String> {
    let id = text.strip_prefix(PREFIX)?;
    (id.len() == 32 && id.bytes().all(|c| c.is_ascii_hexdigit())).then(|| text.to_owned())
}

fn read(key: String) -> io::Result<String> {
    access(move |vault, rt| {
        rt.block_on(vault.read(&key, &Default::default()))
            .map_err(|_| unavailable())?
            .map(|value| value.to_string())
            .ok_or_else(unavailable)
    })
}

fn forget(key: String) -> io::Result<()> {
    access(move |vault, rt| {
        rt.block_on(vault.delete(&key, &Default::default()))
            .map_err(|_| unavailable())
    })
}

pub(super) fn load(path: &Path) -> io::Result<Option<super::client::StoredSession>> {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    if let Some(key) = reference(&text) {
        return Ok(Some(serde_json::from_str(&read(key)?)?));
    }
    // Read the former format once. Replace it only after a verified write.
    let legacy = serde_json::from_str(&text)?;
    if save(path, text).is_err() {
        log::warn!("could not migrate saved login to system storage; will retry on next launch");
    }
    Ok(Some(legacy))
}

pub(super) fn save(path: &Path, value: String) -> io::Result<()> {
    let dir = path.parent().ok_or_else(unavailable)?;
    fs::create_dir_all(dir)?;
    let old = match fs::read_to_string(path) {
        Ok(text) => reference(&text),
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => return Err(e),
    };
    let mut bytes = [0; 16];
    getrandom::fill(&mut bytes).map_err(|_| unavailable())?;
    let id = u128::from_le_bytes(bytes);
    let key = format!("{PREFIX}{id:032x}");
    let mut file = tempfile::NamedTempFile::new_in(dir)?;
    file.write_all(key.as_bytes())?;
    file.as_file().sync_all()?;
    let new_key = key.clone();
    let result = access(move |vault, rt| {
        rt.block_on(async {
            vault
                .write(&new_key, Some(&value), &Default::default())
                .await
                .map_err(|_| unavailable())?;
            let saved = vault
                .read(&new_key, &Default::default())
                .await
                .map_err(|_| unavailable())?;
            if saved.as_deref() != Some(&value) {
                return Err(unavailable());
            }
            Ok(())
        })
    });
    if let Err(e) = result.and_then(|()| file.persist(path).map_err(|e| e.error)) {
        let _ = forget(key);
        return Err(e);
    }
    if let Some(key) = old
        && forget(key).is_err()
    {
        log::warn!("could not remove previous login from system storage");
    }
    Ok(())
}

pub(super) fn clear(path: &Path) -> io::Result<()> {
    let key = fs::read_to_string(path)
        .ok()
        .and_then(|text| reference(&text));
    let removed = fs::remove_file(path);
    if let Some(key) = key {
        forget(key)?;
    }
    match removed {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn migration_and_rotation_leave_no_cookie_on_disk_and_logout_revokes_access() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("session");
        let legacy = r#"{"cookies":{"MUSIC_U":"fixture"},"device_id":"test","profile":null}"#;
        fs::write(&file, legacy).unwrap();
        assert!(load(&file).unwrap().is_some());
        let old = fs::read_to_string(&file).unwrap();
        assert!(reference(&old).is_some() && !old.contains("fixture"));
        assert_eq!(read(old.clone()).unwrap(), legacy);
        save(&file, legacy.into()).unwrap();
        assert!(read(old).is_err());
        let new = fs::read_to_string(&file).unwrap();
        clear(&file).unwrap();
        assert!(read(new).is_err());
        assert!(load(&file).unwrap().is_none());
    }

    #[test]
    fn unavailable_or_invalid_entries_are_not_replaced_on_read() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("session");
        for value in ["nsh-music-v1:00000000000000000000000000000000", "{"] {
            fs::write(&file, value).unwrap();
            assert!(load(&file).is_err());
            assert_eq!(fs::read_to_string(&file).unwrap(), value);
        }
    }
}
