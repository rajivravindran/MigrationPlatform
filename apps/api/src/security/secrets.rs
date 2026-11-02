//! AES-256-GCM secret encryption helper.
//!
//! The `MASTER_KEY` environment variable is base64 of a 32-byte key, or (dev)
//! a raw string of at least 32 characters, which is SHA-256 hashed into one.
//! Ciphertext is stored alongside the 12-byte nonce (the `secrets` table, the
//! wrapped data keys in `crypto_keys` / `crypto_key_versions`).
//!
//! Rolling rotation: while `MASTER_KEY_PREV` holds the key being retired,
//! reads try the current key first and then the previous one; writes always
//! use the current key. `migration-admin rotate-secrets` re-wraps every
//! stored value under the current key (see [`crate::security::key_rotation`]),
//! after which `MASTER_KEY_PREV` can be removed.

use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes256Gcm, Key, Nonce};
use anyhow::{anyhow, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
use rand::RngCore;

use crate::config::Config;

const NONCE_LEN: usize = 12;

/// The platform master key and, during a rotation, the previous one.
#[derive(Clone)]
pub struct MasterKey {
    current: Key<Aes256Gcm>,
    previous: Option<Key<Aes256Gcm>>,
}

/// Which master key opened a ciphertext.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyUsed {
    Current,
    Previous,
}

impl MasterKey {
    /// A key with no previous key (`MASTER_KEY` alone).
    pub fn from_env_value(value: &str) -> Result<Self> {
        let bytes = decode_master_key(value, "MASTER_KEY")?;
        Ok(Self {
            current: *Key::<Aes256Gcm>::from_slice(&bytes),
            previous: None,
        })
    }

    /// `MASTER_KEY` plus `MASTER_KEY_PREV` when the deployment sets it.
    pub fn from_config(cfg: &Config) -> Result<Self> {
        let key = Self::from_env_value(&cfg.master_key)?;
        match cfg.master_key_prev.as_deref() {
            Some(prev) => key.with_previous(prev),
            None => Ok(key),
        }
    }

    /// Adds the key being retired: reads fall back to it, writes never use it.
    pub fn with_previous(mut self, value: &str) -> Result<Self> {
        let bytes = decode_master_key(value, "MASTER_KEY_PREV")?;
        self.previous = Some(*Key::<Aes256Gcm>::from_slice(&bytes));
        Ok(self)
    }

    /// True when a previous key is configured.
    pub fn has_previous(&self) -> bool {
        self.previous.is_some()
    }

    /// Encrypts with the current key. Returns `(ciphertext, nonce)`.
    pub fn encrypt(&self, plaintext: &[u8]) -> Result<(Vec<u8>, Vec<u8>)> {
        let cipher = Aes256Gcm::new(&self.current);
        let mut nonce_bytes = [0u8; NONCE_LEN];
        rand::thread_rng().fill_bytes(&mut nonce_bytes);
        let nonce = Nonce::from_slice(&nonce_bytes);
        let ciphertext = cipher
            .encrypt(nonce, plaintext)
            .map_err(|e| anyhow!("aes-gcm encrypt: {e}"))?;
        Ok((ciphertext, nonce_bytes.to_vec()))
    }

    /// Decrypts with the current key, else the previous one.
    pub fn decrypt(&self, ciphertext: &[u8], nonce: &[u8]) -> Result<Vec<u8>> {
        self.open(ciphertext, nonce).map(|(plain, _)| plain)
    }

    /// Decrypts and says which key it took: the current key first, then the
    /// previous one.
    pub fn open(&self, ciphertext: &[u8], nonce: &[u8]) -> Result<(Vec<u8>, KeyUsed)> {
        if nonce.len() != NONCE_LEN {
            return Err(anyhow!(
                "aes-gcm decrypt: nonce is {} bytes, expected {NONCE_LEN}",
                nonce.len()
            ));
        }
        let nonce = Nonce::from_slice(nonce);
        if let Ok(plain) = Aes256Gcm::new(&self.current).decrypt(nonce, ciphertext) {
            return Ok((plain, KeyUsed::Current));
        }
        if let Some(prev) = &self.previous {
            if let Ok(plain) = Aes256Gcm::new(prev).decrypt(nonce, ciphertext) {
                return Ok((plain, KeyUsed::Previous));
            }
        }
        Err(anyhow!(
            "aes-gcm decrypt: the value does not open with the current master key{}",
            if self.previous.is_some() {
                " or MASTER_KEY_PREV"
            } else {
                ""
            }
        ))
    }
}

fn decode_master_key(value: &str, var: &str) -> Result<[u8; 32]> {
    if let Ok(bytes) = STANDARD.decode(value) {
        if bytes.len() == 32 {
            let mut out = [0u8; 32];
            out.copy_from_slice(&bytes);
            return Ok(out);
        }
    }
    // Fallback: allow raw 32+ character string in dev (we hash it for dev ergonomics).
    if value.len() < 32 {
        return Err(anyhow!(
            "{var} must be base64 of 32 bytes or a raw string >= 32 chars"
        ));
    }
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(value.as_bytes());
    let digest = hasher.finalize();
    let mut out = [0u8; 32];
    out.copy_from_slice(&digest);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const OLD: &str = "dev-master-key-change-me-000000000000000000000000";
    const NEW: &str = "another-master-key-another-master-key-0000";

    #[test]
    fn encrypt_decrypt_roundtrip() {
        let key = MasterKey::from_env_value(OLD).unwrap();
        let (ct, nonce) = key.encrypt(b"hello world").unwrap();
        assert_ne!(ct, b"hello world");
        let plain = key.decrypt(&ct, &nonce).unwrap();
        assert_eq!(plain, b"hello world");
    }

    #[test]
    fn rejects_short_master_key() {
        assert!(MasterKey::from_env_value("short").is_err());
        let err = MasterKey::from_env_value(NEW)
            .unwrap()
            .with_previous("short")
            .err()
            .unwrap();
        assert!(err.to_string().contains("MASTER_KEY_PREV"), "{err}");
    }

    #[test]
    fn reads_fall_back_to_the_previous_key_and_writes_use_the_current_one() {
        let old = MasterKey::from_env_value(OLD).unwrap();
        let (old_ct, old_nonce) = old.encrypt(b"under the old key").unwrap();

        let rotating = MasterKey::from_env_value(NEW)
            .unwrap()
            .with_previous(OLD)
            .unwrap();
        assert!(rotating.has_previous());
        assert_eq!(
            rotating.open(&old_ct, &old_nonce).unwrap(),
            (b"under the old key".to_vec(), KeyUsed::Previous)
        );
        let (new_ct, new_nonce) = rotating.encrypt(b"fresh").unwrap();
        assert_eq!(
            rotating.open(&new_ct, &new_nonce).unwrap().1,
            KeyUsed::Current
        );
        // The old key alone cannot read what the rotating key wrote.
        assert!(old.decrypt(&new_ct, &new_nonce).is_err());

        // Without the previous key the old value is unreadable.
        let new_only = MasterKey::from_env_value(NEW).unwrap();
        assert!(!new_only.has_previous());
        assert!(new_only.decrypt(&old_ct, &old_nonce).is_err());
    }

    #[test]
    fn a_bad_nonce_is_an_error_not_a_panic() {
        let key = MasterKey::from_env_value(OLD).unwrap();
        let (ct, _) = key.encrypt(b"x").unwrap();
        assert!(key.decrypt(&ct, &[0u8; 5]).is_err());
    }
}
