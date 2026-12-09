use aes_gcm::{
    aead::{Aead, KeyInit},
    Aes256Gcm, Nonce,
};
use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use rand::RngCore;
use sha2::{Digest, Sha256};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum CryptoError {
    #[error("Encryption failed")]
    Encrypt,
    #[error("Decryption failed")]
    Decrypt,
    #[error("Invalid ciphertext encoding")]
    Encoding,
}

fn derive_key(seed: &str) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(b"cheetah-rust-v1:");
    hasher.update(seed.as_bytes());
    hasher.finalize().into()
}

pub fn encrypt_secret(key_seed: &str, plaintext: &str) -> Result<String, CryptoError> {
    if plaintext.is_empty() {
        return Ok(String::new());
    }
    let key = derive_key(key_seed);
    let cipher = Aes256Gcm::new_from_slice(&key).map_err(|_| CryptoError::Encrypt)?;
    let mut nonce_bytes = [0u8; 12];
    rand::thread_rng().fill_bytes(&mut nonce_bytes);
    let nonce = Nonce::from_slice(&nonce_bytes);
    let ct = cipher
        .encrypt(nonce, plaintext.as_bytes())
        .map_err(|_| CryptoError::Encrypt)?;
    let mut combined = Vec::with_capacity(12 + ct.len());
    combined.extend_from_slice(&nonce_bytes);
    combined.extend_from_slice(&ct);
    Ok(format!("enc:v1:{}", B64.encode(combined)))
}

pub fn decrypt_secret(key_seed: &str, stored: &str) -> Result<String, CryptoError> {
    if stored.is_empty() {
        return Ok(String::new());
    }
    let payload = stored
        .strip_prefix("enc:v1:")
        .ok_or(CryptoError::Encoding)?;
    let bytes = B64.decode(payload).map_err(|_| CryptoError::Encoding)?;
    if bytes.len() < 13 {
        return Err(CryptoError::Encoding);
    }
    let (nonce_bytes, ct) = bytes.split_at(12);
    let key = derive_key(key_seed);
    let cipher = Aes256Gcm::new_from_slice(&key).map_err(|_| CryptoError::Decrypt)?;
    let pt = cipher
        .decrypt(Nonce::from_slice(nonce_bytes), ct)
        .map_err(|_| CryptoError::Decrypt)?;
    String::from_utf8(pt).map_err(|_| CryptoError::Encoding)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_aes_gcm_roundtrip() {
        let seed = "local-machine-seed";
        let secret = "SuperSecret#1405";
        let enc = encrypt_secret(seed, secret).unwrap();
        assert!(enc.starts_with("enc:v1:"));
        assert_ne!(enc, secret);
        let dec = decrypt_secret(seed, &enc).unwrap();
        assert_eq!(dec, secret);
    }
}
