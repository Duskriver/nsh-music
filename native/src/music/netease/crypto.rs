//! NetEase Cloud Music protocol cryptography: AES-128-ECB PKCS7 and MD5.

use std::sync::LazyLock;

use aes::Aes128;
use aes::cipher::{Array, BlockCipherEncrypt, KeyInit};
use md5::{Digest, Md5};

/// Protocol key for NetEase PC EAPI encryption.
pub const EAPI_KEY: &[u8; 16] = b"e82ckenh8dichen8";

static EAPI_CIPHER: LazyLock<Aes128> = LazyLock::new(|| Aes128::new(EAPI_KEY.into()));

const HEX_LOWER: &[u8; 16] = b"0123456789abcdef";
const HEX_UPPER: &[u8; 16] = b"0123456789ABCDEF";

fn aes_128_ecb_encrypt_with(cipher: &Aes128, data: &[u8]) -> Vec<u8> {
    let pad_len = 16 - (data.len() % 16);
    let mut buf = Vec::with_capacity(data.len() + pad_len);
    buf.extend_from_slice(data);
    buf.resize(data.len() + pad_len, pad_len as u8);

    for chunk in buf.chunks_exact_mut(16) {
        let block: &mut Array<u8, _> = chunk.try_into().expect("16-byte AES block");
        cipher.encrypt_block(block);
    }
    buf
}

/// Encrypts `data` using AES-128-ECB with PKCS7 padding.
pub fn aes_128_ecb_encrypt(key: &[u8; 16], data: &[u8]) -> Vec<u8> {
    let cipher = Aes128::new(key.into());
    aes_128_ecb_encrypt_with(&cipher, data)
}

fn encode_hex(bytes: &[u8], table: &[u8; 16]) -> String {
    let mut out = Vec::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(table[(b >> 4) as usize]);
        out.push(table[(b & 0x0f) as usize]);
    }
    // SAFETY: every byte pushed comes from an ASCII hex lookup table.
    unsafe { String::from_utf8_unchecked(out) }
}

/// Computes the lowercase hex MD5 digest of `data`.
pub fn md5_hex(data: &[u8]) -> String {
    let digest = Md5::digest(data);
    encode_hex(&digest, HEX_LOWER)
}

/// Encodes `bytes` as uppercase hexadecimal string.
pub fn hex_upper(bytes: &[u8]) -> String {
    encode_hex(bytes, HEX_UPPER)
}

/// Encrypts an EAPI request payload for `path` and JSON `text`.
pub fn eapi_encrypt(path: &str, text: &str) -> String {
    let mut hasher = Md5::new();
    hasher.update(b"nobody");
    hasher.update(path.as_bytes());
    hasher.update(b"use");
    hasher.update(text.as_bytes());
    hasher.update(b"md5forencrypt");
    let digest = encode_hex(&hasher.finalize(), HEX_LOWER);

    let sep = "-36cd479b6b5-";
    let mut plaintext = String::with_capacity(path.len() + text.len() + digest.len() + sep.len() * 2);
    plaintext.push_str(path);
    plaintext.push_str(sep);
    plaintext.push_str(text);
    plaintext.push_str(sep);
    plaintext.push_str(&digest);

    let encrypted = aes_128_ecb_encrypt_with(&EAPI_CIPHER, plaintext.as_bytes());
    hex_upper(&encrypted)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_md5_hex() {
        assert_eq!(md5_hex(b"hello world"), "5eb63bbbe01eeed093cb22bb8f5acdc3");
    }

    #[test]
    fn test_aes_128_ecb_encrypt() {
        let key = b"1234567890123456";
        let data = b"test plaintext";
        let enc = aes_128_ecb_encrypt(key, data);
        assert_eq!(enc.len() % 16, 0);
        assert!(!enc.is_empty());
    }

    #[test]
    fn test_eapi_encrypt() {
        let path = "/api/login/qrcode/unikey";
        let text = r#"{"type":3}"#;
        let result = eapi_encrypt(path, text);
        assert!(!result.is_empty());
        assert_eq!(result.len() % 32, 0);
    }
}
