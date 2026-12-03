//! Argon2id KDF and AES-256-GCM AEAD primitives for the KEK + DEK vault hierarchy.

use aes_gcm::{
    Aes256Gcm, Nonce,
    aead::{Aead, Key, KeyInit, Payload},
};
use argon2::{Algorithm, Argon2, Params, Version};
use core_types::{SecretString, VaultError, VaultResult};
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zeroize::Zeroizing;

pub const KEY_LEN: usize = 32;
pub const SALT_LEN: usize = 16;
pub const NONCE_LEN: usize = 12;
pub const VAULT_FORMAT_VERSION: u32 = 1;
const DEK_WRAP_AAD: &[u8] = b"kazeterm-vault-dek-v1";

/// Configurable Argon2id key-derivation parameters.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct KdfParams {
    /// Memory cost in KiB (default: 65,536 KiB = 64 MiB).
    pub m_cost_kib: u32,
    /// Number of iterations / time cost (default: 3).
    pub t_cost: u32,
    /// Degree of parallelism (default: 4).
    pub p_cost: u32,
}

impl KdfParams {
    /// OWASP-aligned Argon2id production defaults (64 MiB, 3 iterations, 4 lanes).
    pub const fn production() -> Self {
        Self {
            m_cost_kib: 65_536,
            t_cost: 3,
            p_cost: 4,
        }
    }

    /// Lightweight Argon2id preset for fast unit and integration tests.
    pub const fn for_testing() -> Self {
        Self {
            m_cost_kib: 1_024,
            t_cost: 1,
            p_cost: 1,
        }
    }

    /// Convert to [`argon2::Params`], rejecting invalid parameters without leaking internals.
    pub fn to_argon2_params(self) -> VaultResult<Params> {
        Params::new(self.m_cost_kib, self.t_cost, self.p_cost, Some(KEY_LEN))
            .map_err(|_| VaultError::Crypto)
    }
}

impl Default for KdfParams {
    fn default() -> Self {
        Self::production()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct VaultHeader {
    pub version: u32,
    pub kdf: KdfParams,
    pub salt: [u8; SALT_LEN],
    pub dek_nonce: [u8; NONCE_LEN],
    pub wrapped_dek: Vec<u8>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct EncryptedEntry {
    pub nonce: [u8; NONCE_LEN],
    pub ciphertext: Vec<u8>,
}

pub(crate) fn random_bytes<const N: usize>() -> VaultResult<[u8; N]> {
    let mut buf = [0u8; N];
    getrandom::fill(&mut buf).map_err(|_| VaultError::Crypto)?;
    Ok(buf)
}

pub(crate) fn generate_dek() -> VaultResult<Zeroizing<[u8; KEY_LEN]>> {
    let mut dek = Zeroizing::new([0u8; KEY_LEN]);
    getrandom::fill(dek.as_mut()).map_err(|_| VaultError::Crypto)?;
    Ok(dek)
}

pub(crate) fn derive_kek(
    password: &SecretString,
    salt: &[u8; SALT_LEN],
    kdf: KdfParams,
) -> VaultResult<Zeroizing<[u8; KEY_LEN]>> {
    let params = kdf.to_argon2_params()?;
    let argon2 = Argon2::new(Algorithm::Argon2id, Version::V0x13, params);
    let mut kek = Zeroizing::new([0u8; KEY_LEN]);
    argon2
        .hash_password_into(password.expose_secret().as_bytes(), salt, kek.as_mut())
        .map_err(|_| VaultError::Crypto)?;
    Ok(kek)
}

pub(crate) fn wrap_dek(
    dek: &[u8; KEY_LEN],
    kek: &[u8; KEY_LEN],
) -> VaultResult<([u8; NONCE_LEN], Vec<u8>)> {
    let nonce_bytes = random_bytes::<NONCE_LEN>()?;
    let cipher = Aes256Gcm::new(&Key::<Aes256Gcm>::from(*kek));
    let nonce = Nonce::from(nonce_bytes);
    let wrapped = cipher
        .encrypt(
            &nonce,
            Payload {
                msg: dek.as_slice(),
                aad: DEK_WRAP_AAD,
            },
        )
        .map_err(|_| VaultError::Crypto)?;
    Ok((nonce_bytes, wrapped))
}

pub(crate) fn unwrap_dek(
    wrapped_dek: &[u8],
    nonce_bytes: &[u8; NONCE_LEN],
    kek: &[u8; KEY_LEN],
) -> VaultResult<Zeroizing<[u8; KEY_LEN]>> {
    let cipher = Aes256Gcm::new(&Key::<Aes256Gcm>::from(*kek));
    let nonce = Nonce::from(*nonce_bytes);
    let plaintext = Zeroizing::new(
        cipher
            .decrypt(
                &nonce,
                Payload {
                    msg: wrapped_dek,
                    aad: DEK_WRAP_AAD,
                },
            )
            .map_err(|_| VaultError::InvalidMasterPassword)?,
    );

    if plaintext.len() != KEY_LEN {
        return Err(VaultError::Corrupted(
            "wrapped DEK length mismatch".to_owned(),
        ));
    }

    let mut dek = Zeroizing::new([0u8; KEY_LEN]);
    dek.copy_from_slice(&plaintext);
    Ok(dek)
}

pub(crate) fn encrypt_secret(
    secret: &SecretString,
    dek: &[u8; KEY_LEN],
    id: Uuid,
) -> VaultResult<EncryptedEntry> {
    let nonce_bytes = random_bytes::<NONCE_LEN>()?;
    let cipher = Aes256Gcm::new(&Key::<Aes256Gcm>::from(*dek));
    let nonce = Nonce::from(nonce_bytes);
    let ciphertext = cipher
        .encrypt(
            &nonce,
            Payload {
                msg: secret.expose_secret().as_bytes(),
                aad: id.as_bytes(),
            },
        )
        .map_err(|_| VaultError::Crypto)?;

    Ok(EncryptedEntry {
        nonce: nonce_bytes,
        ciphertext,
    })
}

pub(crate) fn decrypt_secret(
    entry: &EncryptedEntry,
    dek: &[u8; KEY_LEN],
    id: Uuid,
) -> VaultResult<SecretString> {
    let cipher = Aes256Gcm::new(&Key::<Aes256Gcm>::from(*dek));
    let nonce = Nonce::from(entry.nonce);
    let plaintext = Zeroizing::new(
        cipher
            .decrypt(
                &nonce,
                Payload {
                    msg: entry.ciphertext.as_slice(),
                    aad: id.as_bytes(),
                },
            )
            .map_err(|_| VaultError::Crypto)?,
    );

    let utf8 = std::str::from_utf8(&plaintext)
        .map_err(|_| VaultError::Corrupted("decrypted secret is not valid UTF-8".to_owned()))?;
    Ok(SecretString::new(utf8))
}
