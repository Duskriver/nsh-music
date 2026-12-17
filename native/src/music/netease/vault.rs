//! The profile directory contains only a random reference. Losing access to
//! the system store must never turn a new login into a plaintext file.
use std::{
    fs,
    io::{self, Write},
    path::Path,
};

use zeroize::Zeroizing;

const PREFIX: &str = "nsh-music-v1:";
#[cfg(not(test))]
const SERVICE: &str = "io.github.duskriver.nsh-music";

#[cfg(all(not(test), any(target_os = "android", windows)))]
#[path = "vault/encrypted.rs"]
mod store;

#[cfg(all(not(test), target_vendor = "apple"))]
mod store {
    use super::*;
    use security_framework::passwords;

    pub(super) fn put(key: &str, value: &[u8]) -> io::Result<()> {
        let options = passwords::PasswordOptions::new_generic_password(SERVICE, key);
        #[cfg(target_os = "ios")]
        let options = {
            use security_framework::access_control::{ProtectionMode, SecAccessControl};
            let mut options = options;
            options.set_access_control(
                SecAccessControl::create_with_protection(
                    Some(ProtectionMode::AccessibleWhenUnlockedThisDeviceOnly),
                    0,
                )
                .map_err(|_| unavailable())?,
            );
            options
        };
        passwords::set_generic_password_options(value, options).map_err(|_| unavailable())
    }

    pub(super) fn get(key: &str) -> io::Result<Vec<u8>> {
        passwords::get_generic_password(SERVICE, key).map_err(|_| unavailable())
    }

    pub(super) fn remove(key: &str) -> io::Result<()> {
        passwords::delete_generic_password(SERVICE, key).map_err(|_| unavailable())
    }
}

#[cfg(all(not(test), target_os = "linux"))]
mod store {
    use super::*;
    use keyring_core::{CredentialStore, Entry};
    use std::sync::Arc;

    fn item(key: &str) -> io::Result<Entry> {
        let store: Arc<CredentialStore> =
            zbus_secret_service_keyring_store::Store::new().map_err(|_| unavailable())?;
        store.build(SERVICE, key, None).map_err(|_| unavailable())
    }

    pub(super) fn put(key: &str, value: &[u8]) -> io::Result<()> {
        item(key)?.set_secret(value).map_err(|_| unavailable())
    }

    pub(super) fn get(key: &str) -> io::Result<Vec<u8>> {
        item(key)?.get_secret().map_err(|_| unavailable())
    }

    pub(super) fn remove(key: &str) -> io::Result<()> {
        item(key)?.delete_credential().map_err(|_| unavailable())
    }
}

#[cfg(test)]
mod store {
    use super::*;
    use std::{collections::BTreeMap, sync::Mutex};

    thread_local! {
        pub(super) static FAIL_NEXT_READ: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }

    static SECRETS: Mutex<BTreeMap<String, Vec<u8>>> = Mutex::new(BTreeMap::new());

    pub(super) fn get(key: &str) -> io::Result<Vec<u8>> {
        if FAIL_NEXT_READ.replace(false) {
            return Err(unavailable());
        }
        SECRETS
            .lock()
            .unwrap()
            .get(key)
            .cloned()
            .ok_or_else(unavailable)
    }

    pub(super) fn put(key: &str, value: &[u8]) -> io::Result<()> {
        SECRETS.lock().unwrap().insert(key.into(), value.into());
        Ok(())
    }

    pub(super) fn remove(key: &str) -> io::Result<()> {
        SECRETS.lock().unwrap().remove(key);
        Ok(())
    }
}

fn unavailable() -> io::Error {
    io::Error::other("system credential store unavailable")
}

fn reference(text: &str) -> Option<String> {
    let id = text.strip_prefix(PREFIX)?;
    (id.len() == 32 && id.bytes().all(|c| c.is_ascii_hexdigit())).then(|| text.to_owned())
}

pub(super) fn load(path: &Path) -> io::Result<Option<super::client::StoredSession>> {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    if let Some(key) = reference(&text) {
        let bytes = Zeroizing::new(store::get(&key)?);
        return Ok(Some(serde_json::from_slice(&bytes)?));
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
    let value = Zeroizing::new(value);
    store::put(&key, value.as_bytes())?;
    let result = store::get(&key).and_then(|bytes| {
        let saved = Zeroizing::new(bytes);
        if saved.as_slice() != value.as_bytes() {
            return Err(unavailable());
        }
        file.persist(path).map_err(|e| e.error)
    });
    if let Err(e) = result {
        if store::remove(&key).is_err() {
            log::warn!("could not discard uncommitted login");
        }
        return Err(e);
    }
    if let Some(key) = old
        && store::remove(&key).is_err()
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
        store::remove(&key)?;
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
        assert_eq!(store::get(&old).unwrap(), legacy.as_bytes());
        save(&file, legacy.into()).unwrap();
        assert!(store::get(&old).is_err());
        let new = fs::read_to_string(&file).unwrap();
        clear(&file).unwrap();
        assert!(store::get(&new).is_err());
        assert!(load(&file).unwrap().is_none());
    }

    #[test]
    fn a_failed_read_back_never_publishes_the_new_login() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("session");
        let login = r#"{"cookies":{"MUSIC_U":"fixture"},"device_id":"test","profile":null}"#;
        store::FAIL_NEXT_READ.set(true);
        assert!(save(&file, login.into()).is_err());
        assert!(!file.exists());

        fs::write(&file, login).unwrap();
        store::FAIL_NEXT_READ.set(true);
        assert!(load(&file).unwrap().is_some());
        assert_eq!(fs::read_to_string(&file).unwrap(), login);

        save(&file, login.into()).unwrap();
        let original = fs::read_to_string(&file).unwrap();
        store::FAIL_NEXT_READ.set(true);
        assert!(save(&file, "new login".into()).is_err());
        assert_eq!(fs::read_to_string(&file).unwrap(), original);
        assert_eq!(store::get(&original).unwrap(), login.as_bytes());
        clear(&file).unwrap();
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
