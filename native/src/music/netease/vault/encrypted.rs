//! Windows credentials have a size limit. Android Keystore holds keys, not
//! values. Keep the existing version-one file on both platforms so a saved
//! reference still works after an upgrade.
use super::{SERVICE, unavailable};
use base64::{
    Engine as _,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
};

#[cfg(windows)]
#[path = "windows.rs"]
mod platform;
#[cfg(target_os = "android")]
#[path = "android.rs"]
mod platform;

#[derive(Serialize, Deserialize)]
struct Record {
    #[cfg_attr(target_os = "android", serde(rename = "iv"))]
    nonce: String,
    #[cfg_attr(target_os = "android", serde(rename = "data"))]
    ciphertext: String,
}

#[derive(Serialize, Deserialize)]
struct Vault {
    version: u32,
    #[cfg_attr(target_os = "android", serde(rename = "entries"))]
    records: BTreeMap<String, Record>,
}

impl Vault {
    fn load(path: &Path) -> io::Result<Self> {
        let bytes = match fs::read(path) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                return Ok(Self {
                    version: 1,
                    records: BTreeMap::new(),
                });
            }
            Err(e) => return Err(e),
        };
        let vault: Self = serde_json::from_slice(&bytes)?;
        if vault.version != 1 {
            return Err(unavailable());
        }
        Ok(vault)
    }

    fn save(&self, path: &Path) -> io::Result<()> {
        if self.records.is_empty() {
            return fs::remove_file(path);
        }
        let mut file = tempfile::NamedTempFile::new_in(path.parent().ok_or_else(unavailable)?)?;
        file.write_all(&serde_json::to_vec(self)?)?;
        file.as_file().sync_all()?;
        file.persist(path).map_err(|e| e.error)?;
        Ok(())
    }
}

// Multiple profiles can share the same system key. Serialize key creation
// and read-modify-write across app processes, including the terminal host.
fn edit(key: &str, change: impl FnOnce(&mut Vault, String) -> io::Result<()>) -> io::Result<()> {
    let path = platform::path()?;
    fs::create_dir_all(path.parent().ok_or_else(unavailable)?)?;
    let lock = fs::File::options()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(path.with_extension("lock"))?;
    lock.lock()?;
    let mut vault = Vault::load(&path)?;
    change(&mut vault, URL_SAFE_NO_PAD.encode(key))?;
    vault.save(&path)
}

pub(super) fn put(key: &str, bytes: &[u8]) -> io::Result<()> {
    edit(key, |vault, name| {
        let (nonce, ciphertext) = platform::seal(key, bytes, vault.records.is_empty())?;
        vault.records.insert(
            name,
            Record {
                nonce: STANDARD.encode(nonce),
                ciphertext: STANDARD.encode(ciphertext),
            },
        );
        Ok(())
    })
}

pub(super) fn get(key: &str) -> io::Result<Vec<u8>> {
    let vault = Vault::load(&platform::path()?)?;
    let record = vault
        .records
        .get(&URL_SAFE_NO_PAD.encode(key))
        .ok_or_else(unavailable)?;
    let nonce: [u8; 12] = STANDARD
        .decode(&record.nonce)
        .map_err(|_| unavailable())?
        .try_into()
        .map_err(|_| unavailable())?;
    let ciphertext = STANDARD
        .decode(&record.ciphertext)
        .map_err(|_| unavailable())?;
    platform::open(key, nonce, &ciphertext)
}

pub(super) fn remove(key: &str) -> io::Result<()> {
    edit(key, |vault, name| {
        vault.records.remove(&name).ok_or_else(unavailable)?;
        Ok(())
    })
}
