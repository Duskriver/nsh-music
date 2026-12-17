//! Credential Manager protects the AES key for all of this app's sessions.
use super::{PathBuf, SERVICE, URL_SAFE_NO_PAD, io, unavailable};
use aes_gcm::{
    Aes256Gcm, KeyInit,
    aead::{Aead, Payload},
};
use base64::Engine as _;
use keyring_core::{CredentialStore, Error};
use sha2::{Digest, Sha256};
use std::{collections::HashMap, sync::Arc};
use zeroize::Zeroizing;

const ACCOUNT: &str = "nsh_secure_storage";

pub(super) fn path() -> io::Result<PathBuf> {
    let hash = |s: &str| {
        Sha256::digest(s.as_bytes())
            .iter()
            .map(|x| format!("{x:02x}"))
            .collect::<String>()
    };
    Ok(
        PathBuf::from(std::env::var_os("LOCALAPPDATA").ok_or_else(unavailable)?)
            .join("nsh-secure-storage")
            .join(hash(SERVICE))
            .join(format!("{}.values", hash(ACCOUNT))),
    )
}

fn cipher(create: bool) -> io::Result<Aes256Gcm> {
    let config = HashMap::from([
        ("prefix", "nsh-secure-storage/"),
        ("divider", "/"),
        ("suffix", ""),
        ("service_no_divider", "true"),
    ]);
    let vault: Arc<CredentialStore> =
        windows_native_keyring_store::Store::new_with_configuration(&config)
            .map_err(|_| unavailable())?;
    let item = vault
        .build(
            &URL_SAFE_NO_PAD.encode(SERVICE),
            &URL_SAFE_NO_PAD.encode(ACCOUNT),
            Some(&HashMap::from([("persistence", "Local")])),
        )
        .map_err(|_| unavailable())?;
    let key = match item.get_secret() {
        Ok(bytes) => Zeroizing::new(bytes),
        Err(Error::NoEntry) if create => {
            let mut bytes = Zeroizing::new(vec![0u8; 32]);
            getrandom::fill(&mut bytes).map_err(|_| unavailable())?;
            item.set_secret(&bytes).map_err(|_| unavailable())?;
            bytes
        }
        _ => return Err(unavailable()),
    };
    Aes256Gcm::new_from_slice(&key).map_err(|_| unavailable())
}

fn binding(key: &str) -> Vec<u8> {
    let mut data = Vec::new();
    for field in [SERVICE, ACCOUNT, key] {
        data.extend_from_slice(&(field.len() as u64).to_le_bytes());
        data.extend_from_slice(field.as_bytes());
    }
    data
}

pub(super) fn seal(key: &str, msg: &[u8], create: bool) -> io::Result<([u8; 12], Vec<u8>)> {
    let mut nonce = [0u8; 12];
    getrandom::fill(&mut nonce).map_err(|_| unavailable())?;
    let bytes = cipher(create)?
        .encrypt(
            &nonce.into(),
            Payload {
                msg,
                aad: &binding(key),
            },
        )
        .map_err(|_| unavailable())?;
    Ok((nonce, bytes))
}

pub(super) fn open(key: &str, nonce: [u8; 12], msg: &[u8]) -> io::Result<Vec<u8>> {
    cipher(false)?
        .decrypt(
            &nonce.into(),
            Payload {
                msg,
                aad: &binding(key),
            },
        )
        .map_err(|_| unavailable())
}
