//! Persistent ACID secret store backed by `redb` with strict lock/unlock & zeroize semantics.

use std::{fmt, path::Path};

use core_types::{SecretString, VaultError, VaultResult};
use parking_lot::RwLock;
use redb::{Database, ReadableDatabase, ReadableTable, TableDefinition};
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::crypto::{
    EncryptedEntry, KEY_LEN, KdfParams, SALT_LEN, VAULT_FORMAT_VERSION, VaultHeader,
    decrypt_secret, derive_kek, encrypt_secret, generate_dek, random_bytes, unwrap_dek, wrap_dek,
};

const VAULT_META_TABLE: TableDefinition<&str, &[u8]> = TableDefinition::new("vault_meta");
const VAULT_SECRETS_TABLE: TableDefinition<&[u8; 16], &[u8]> =
    TableDefinition::new("vault_secrets");
pub(crate) const VAULT_SESSIONS_TABLE: TableDefinition<&[u8; 16], &[u8]> =
    TableDefinition::new("vault_sessions");
pub(crate) const VAULT_FOLDERS_TABLE: TableDefinition<&str, &[u8]> =
    TableDefinition::new("vault_folders");
const HEADER_KEY: &str = "header_v1";

/// Current lifecycle state of a [`VaultStore`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VaultStatus {
    /// No master password / wrapped DEK has been initialized yet.
    Uninitialized,
    /// Vault is initialized on disk, and no DEK is held in memory.
    Locked,
    /// Master password verified and DEK is active in zeroizing memory.
    Unlocked,
}

/// Thread-safe encrypted credential vault backed by `redb`.
pub struct VaultStore {
    db: Database,
    dek: RwLock<Option<Zeroizing<[u8; KEY_LEN]>>>,
    default_kdf: KdfParams,
}

impl fmt::Debug for VaultStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let unlocked = self.dek.read().is_some();
        f.debug_struct("VaultStore")
            .field("unlocked", &unlocked)
            .field("default_kdf", &self.default_kdf)
            .finish_non_exhaustive()
    }
}

impl VaultStore {
    /// Open or create a vault database at `path` using production Argon2id parameters.
    pub fn open(path: impl AsRef<Path>) -> VaultResult<Self> {
        Self::open_with_kdf(path, KdfParams::production())
    }

    /// Open or create a vault database at `path` with custom Argon2id parameters.
    pub fn open_with_kdf(path: impl AsRef<Path>, default_kdf: KdfParams) -> VaultResult<Self> {
        let path = path.as_ref();
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent).map_err(|err| VaultError::Storage(err.to_string()))?;
        }

        restrict_new_file_permissions(path)?;

        let db = Database::create(path).map_err(|err| VaultError::Storage(err.to_string()))?;
        {
            let write_txn = db
                .begin_write()
                .map_err(|err| VaultError::Storage(err.to_string()))?;
            {
                let _ = write_txn
                    .open_table(VAULT_META_TABLE)
                    .map_err(|err| VaultError::Storage(err.to_string()))?;
                let _ = write_txn
                    .open_table(VAULT_SECRETS_TABLE)
                    .map_err(|err| VaultError::Storage(err.to_string()))?;
                let _ = write_txn
                    .open_table(VAULT_SESSIONS_TABLE)
                    .map_err(|err| VaultError::Storage(err.to_string()))?;
                let _ = write_txn
                    .open_table(VAULT_FOLDERS_TABLE)
                    .map_err(|err| VaultError::Storage(err.to_string()))?;
            }
            write_txn
                .commit()
                .map_err(|err| VaultError::Storage(err.to_string()))?;
        }

        Ok(Self {
            db,
            dek: RwLock::new(None),
            default_kdf,
        })
    }

    /// Inspect whether the vault is uninitialized, locked, or unlocked.
    pub fn status(&self) -> VaultResult<VaultStatus> {
        if self.dek.read().is_some() {
            return Ok(VaultStatus::Unlocked);
        }
        if self.read_header()?.is_some() {
            Ok(VaultStatus::Locked)
        } else {
            Ok(VaultStatus::Uninitialized)
        }
    }

    /// Initialize a fresh vault with `master_password` and leave it unlocked.
    pub fn initialize(&self, master_password: &SecretString) -> VaultResult<()> {
        if master_password.is_empty() {
            return Err(VaultError::InvalidMasterPassword);
        }

        let mut dek_guard = self.dek.write();
        if dek_guard.is_some() || self.read_header()?.is_some() {
            return Err(VaultError::AlreadyInitialized);
        }

        let dek = generate_dek()?;
        let salt = random_bytes::<SALT_LEN>()?;
        let kek = derive_kek(master_password, &salt, self.default_kdf)?;
        let (dek_nonce, wrapped_dek) = wrap_dek(&dek, &kek)?;

        let header = VaultHeader {
            version: VAULT_FORMAT_VERSION,
            kdf: self.default_kdf,
            salt,
            dek_nonce,
            wrapped_dek,
        };
        let header_bytes =
            serde_json::to_vec(&header).map_err(|err| VaultError::Storage(err.to_string()))?;

        let write_txn = self
            .db
            .begin_write()
            .map_err(|err| VaultError::Storage(err.to_string()))?;
        {
            let mut meta = write_txn
                .open_table(VAULT_META_TABLE)
                .map_err(|err| VaultError::Storage(err.to_string()))?;
            if meta
                .get(HEADER_KEY)
                .map_err(|err| VaultError::Storage(err.to_string()))?
                .is_some()
            {
                return Err(VaultError::AlreadyInitialized);
            }
            meta.insert(HEADER_KEY, header_bytes.as_slice())
                .map_err(|err| VaultError::Storage(err.to_string()))?;
        }
        write_txn
            .commit()
            .map_err(|err| VaultError::Storage(err.to_string()))?;

        *dek_guard = Some(dek);
        Ok(())
    }

    /// Derive the KEK from `master_password`, unwrap the DEK, and unlock the vault.
    pub fn unlock(&self, master_password: &SecretString) -> VaultResult<()> {
        if master_password.is_empty() {
            return Err(VaultError::InvalidMasterPassword);
        }

        let header = self.read_header()?.ok_or(VaultError::NotInitialized)?;
        if header.version != VAULT_FORMAT_VERSION {
            return Err(VaultError::Corrupted(format!(
                "unsupported vault header version {}",
                header.version
            )));
        }

        let kek = derive_kek(master_password, &header.salt, header.kdf)?;
        let dek = unwrap_dek(&header.wrapped_dek, &header.dek_nonce, &kek)?;
        *self.dek.write() = Some(dek);
        Ok(())
    }

    /// Zeroize and drop the active in-memory DEK, transitioning the vault to [`VaultStatus::Locked`].
    pub fn lock(&self) {
        drop(self.dek.write().take());
    }

    /// Verify `current_password` and atomically re-wrap the existing DEK with `new_password`.
    pub fn change_master_password(
        &self,
        current_password: &SecretString,
        new_password: &SecretString,
    ) -> VaultResult<()> {
        if current_password.is_empty() || new_password.is_empty() {
            return Err(VaultError::InvalidMasterPassword);
        }

        let header = self.read_header()?.ok_or(VaultError::NotInitialized)?;
        if header.version != VAULT_FORMAT_VERSION {
            return Err(VaultError::Corrupted(format!(
                "unsupported vault header version {}",
                header.version
            )));
        }

        let old_kek = derive_kek(current_password, &header.salt, header.kdf)?;
        let dek = unwrap_dek(&header.wrapped_dek, &header.dek_nonce, &old_kek)?;

        let new_salt = random_bytes::<SALT_LEN>()?;
        let new_kek = derive_kek(new_password, &new_salt, self.default_kdf)?;
        let (new_nonce, new_wrapped_dek) = wrap_dek(&dek, &new_kek)?;

        let new_header = VaultHeader {
            version: VAULT_FORMAT_VERSION,
            kdf: self.default_kdf,
            salt: new_salt,
            dek_nonce: new_nonce,
            wrapped_dek: new_wrapped_dek,
        };
        let header_bytes =
            serde_json::to_vec(&new_header).map_err(|err| VaultError::Storage(err.to_string()))?;

        let write_txn = self
            .db
            .begin_write()
            .map_err(|err| VaultError::Storage(err.to_string()))?;
        {
            let mut meta = write_txn
                .open_table(VAULT_META_TABLE)
                .map_err(|err| VaultError::Storage(err.to_string()))?;
            meta.insert(HEADER_KEY, header_bytes.as_slice())
                .map_err(|err| VaultError::Storage(err.to_string()))?;
        }
        write_txn
            .commit()
            .map_err(|err| VaultError::Storage(err.to_string()))?;

        Ok(())
    }

    /// Encrypt and persist `secret` under `id` (requires the vault to be unlocked).
    pub fn put_secret(&self, id: Uuid, secret: &SecretString) -> VaultResult<()> {
        let dek_guard = self.dek.read();
        let dek = dek_guard.as_ref().ok_or(VaultError::Locked)?;

        let entry = encrypt_secret(secret, dek, id)?;
        let entry_bytes =
            serde_json::to_vec(&entry).map_err(|err| VaultError::Storage(err.to_string()))?;

        let write_txn = self
            .db
            .begin_write()
            .map_err(|err| VaultError::Storage(err.to_string()))?;
        {
            let mut secrets = write_txn
                .open_table(VAULT_SECRETS_TABLE)
                .map_err(|err| VaultError::Storage(err.to_string()))?;
            secrets
                .insert(id.as_bytes(), entry_bytes.as_slice())
                .map_err(|err| VaultError::Storage(err.to_string()))?;
        }
        write_txn
            .commit()
            .map_err(|err| VaultError::Storage(err.to_string()))?;

        Ok(())
    }

    /// Fetch and decrypt the secret stored under `id` (requires the vault to be unlocked).
    pub fn get_secret(&self, id: Uuid) -> VaultResult<Option<SecretString>> {
        let dek_guard = self.dek.read();
        let dek = dek_guard.as_ref().ok_or(VaultError::Locked)?;

        let read_txn = self
            .db
            .begin_read()
            .map_err(|err| VaultError::Storage(err.to_string()))?;
        let secrets = read_txn
            .open_table(VAULT_SECRETS_TABLE)
            .map_err(|err| VaultError::Storage(err.to_string()))?;
        let Some(guard) = secrets
            .get(id.as_bytes())
            .map_err(|err| VaultError::Storage(err.to_string()))?
        else {
            return Ok(None);
        };

        let entry: EncryptedEntry = serde_json::from_slice(guard.value())
            .map_err(|err| VaultError::Corrupted(err.to_string()))?;
        let secret = decrypt_secret(&entry, dek, id)?;
        Ok(Some(secret))
    }

    /// Remove the secret under `id`, returning `true` if an entry existed.
    pub fn delete_secret(&self, id: Uuid) -> VaultResult<bool> {
        if self.dek.read().is_none() {
            return Err(VaultError::Locked);
        }

        let write_txn = self
            .db
            .begin_write()
            .map_err(|err| VaultError::Storage(err.to_string()))?;
        let removed = {
            let mut secrets = write_txn
                .open_table(VAULT_SECRETS_TABLE)
                .map_err(|err| VaultError::Storage(err.to_string()))?;
            secrets
                .remove(id.as_bytes())
                .map_err(|err| VaultError::Storage(err.to_string()))?
                .is_some()
        };
        write_txn
            .commit()
            .map_err(|err| VaultError::Storage(err.to_string()))?;

        Ok(removed)
    }

    /// List all stored secret IDs in sorted order (requires the vault to be unlocked).
    pub fn list_secret_ids(&self) -> VaultResult<Vec<Uuid>> {
        if self.dek.read().is_none() {
            return Err(VaultError::Locked);
        }

        let read_txn = self
            .db
            .begin_read()
            .map_err(|err| VaultError::Storage(err.to_string()))?;
        let secrets = read_txn
            .open_table(VAULT_SECRETS_TABLE)
            .map_err(|err| VaultError::Storage(err.to_string()))?;

        let mut ids = Vec::new();
        let iter = secrets
            .iter()
            .map_err(|err| VaultError::Storage(err.to_string()))?;
        for item in iter {
            let (key, _) = item.map_err(|err| VaultError::Storage(err.to_string()))?;
            ids.push(Uuid::from_bytes(*key.value()));
        }
        ids.sort_unstable();
        Ok(ids)
    }

    fn read_header(&self) -> VaultResult<Option<VaultHeader>> {
        let read_txn = self
            .db
            .begin_read()
            .map_err(|err| VaultError::Storage(err.to_string()))?;
        let meta = read_txn
            .open_table(VAULT_META_TABLE)
            .map_err(|err| VaultError::Storage(err.to_string()))?;
        let Some(guard) = meta
            .get(HEADER_KEY)
            .map_err(|err| VaultError::Storage(err.to_string()))?
        else {
            return Ok(None);
        };

        let header: VaultHeader = serde_json::from_slice(guard.value())
            .map_err(|err| VaultError::Corrupted(err.to_string()))?;
        Ok(Some(header))
    }

    pub(crate) fn db(&self) -> &Database {
        &self.db
    }
}

#[cfg(unix)]
fn restrict_new_file_permissions(path: &Path) -> VaultResult<()> {
    use std::{fs::OpenOptions, os::unix::fs::OpenOptionsExt};

    if !path.exists() {
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)
            .map_err(|err| VaultError::Storage(err.to_string()))?;
    }
    Ok(())
}

#[cfg(not(unix))]
fn restrict_new_file_permissions(_path: &Path) -> VaultResult<()> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_send_sync<T: Send + Sync>() {}

    #[test]
    fn vault_lifecycle_lock_unlock_and_error_states() {
        assert_send_sync::<VaultStore>();

        let dir = tempfile::tempdir().expect("tempdir");
        let db_path = dir.path().join("nested").join("vault.redb");
        let store = VaultStore::open_with_kdf(&db_path, KdfParams::for_testing())
            .expect("open fresh vault");

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&db_path)
                .expect("vault metadata")
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600);
        }

        assert_eq!(store.status().expect("status"), VaultStatus::Uninitialized);
        assert!(matches!(
            store.unlock(&SecretString::new("pw")),
            Err(VaultError::NotInitialized)
        ));
        assert!(matches!(
            store.put_secret(Uuid::new_v4(), &SecretString::new("s")),
            Err(VaultError::Locked)
        ));
        assert!(matches!(
            store.initialize(&SecretString::new("")),
            Err(VaultError::InvalidMasterPassword)
        ));

        let master = SecretString::new("correct-horse-battery-staple");
        store.initialize(&master).expect("initialize vault");
        assert_eq!(store.status().expect("status"), VaultStatus::Unlocked);
        assert!(format!("{store:?}").contains("unlocked: true"));

        assert!(matches!(
            store.initialize(&master),
            Err(VaultError::AlreadyInitialized)
        ));

        store.lock();
        assert_eq!(store.status().expect("status"), VaultStatus::Locked);
        assert!(matches!(store.list_secret_ids(), Err(VaultError::Locked)));

        assert!(matches!(
            store.unlock(&SecretString::new("wrong-password")),
            Err(VaultError::InvalidMasterPassword)
        ));
        assert_eq!(store.status().expect("status"), VaultStatus::Locked);

        store.unlock(&master).expect("unlock with correct password");
        assert_eq!(store.status().expect("status"), VaultStatus::Unlocked);
    }

    #[test]
    fn secrets_persist_across_drop_and_reopen() {
        let dir = tempfile::tempdir().expect("tempdir");
        let db_path = dir.path().join("vault.redb");
        let master = SecretString::new("persist-master-pw");
        let id1 = Uuid::new_v4();
        let id2 = Uuid::new_v4();

        {
            let store =
                VaultStore::open_with_kdf(&db_path, KdfParams::for_testing()).expect("open");
            store.initialize(&master).expect("init");
            store
                .put_secret(id1, &SecretString::new("first-secret"))
                .expect("put 1");
            store
                .put_secret(id1, &SecretString::new("updated-secret-1"))
                .expect("overwrite 1");
            store
                .put_secret(id2, &SecretString::new("second-secret"))
                .expect("put 2");

            let mut expected = vec![id1, id2];
            expected.sort_unstable();
            assert_eq!(store.list_secret_ids().expect("list"), expected);
            assert!(store.delete_secret(id2).expect("delete 2"));
            assert!(!store.delete_secret(id2).expect("delete missing"));
        }

        let reopened =
            VaultStore::open_with_kdf(&db_path, KdfParams::for_testing()).expect("reopen");
        assert_eq!(reopened.status().expect("status"), VaultStatus::Locked);
        reopened.unlock(&master).expect("unlock");

        let got1 = reopened
            .get_secret(id1)
            .expect("get 1")
            .expect("id1 present");
        assert_eq!(got1.expose_secret(), "updated-secret-1");
        assert!(reopened.get_secret(id2).expect("get 2").is_none());
        assert_eq!(reopened.list_secret_ids().expect("list"), vec![id1]);
    }

    #[test]
    fn change_master_password_rotates_kek_and_preserves_secrets() {
        let dir = tempfile::tempdir().expect("tempdir");
        let db_path = dir.path().join("vault.redb");
        let old_pw = SecretString::new("old-master-password");
        let new_pw = SecretString::new("new-master-password-2026");
        let id = Uuid::new_v4();

        let store = VaultStore::open_with_kdf(&db_path, KdfParams::for_testing()).expect("open");
        store.initialize(&old_pw).expect("init");
        store
            .put_secret(id, &SecretString::new("ssh-private-key-pem"))
            .expect("put");

        assert!(matches!(
            store.change_master_password(&SecretString::new("bad"), &new_pw),
            Err(VaultError::InvalidMasterPassword)
        ));
        store
            .change_master_password(&old_pw, &new_pw)
            .expect("rotate password");
        drop(store);

        let reopened =
            VaultStore::open_with_kdf(&db_path, KdfParams::for_testing()).expect("reopen");
        assert!(matches!(
            reopened.unlock(&old_pw),
            Err(VaultError::InvalidMasterPassword)
        ));
        reopened.unlock(&new_pw).expect("unlock with new password");
        let decrypted = reopened
            .get_secret(id)
            .expect("get")
            .expect("secret exists");
        assert_eq!(decrypted.expose_secret(), "ssh-private-key-pem");
    }

    #[test]
    fn tampered_ciphertext_nonce_or_cross_entry_substitution_fails_aead() {
        let dir = tempfile::tempdir().expect("tempdir");
        let db_path = dir.path().join("vault.redb");
        let master = SecretString::new("tamper-test-master");
        let id_a = Uuid::new_v4();
        let id_b = Uuid::new_v4();
        let id_c = Uuid::new_v4();

        {
            let store =
                VaultStore::open_with_kdf(&db_path, KdfParams::for_testing()).expect("open");
            store.initialize(&master).expect("init");
            store
                .put_secret(id_a, &SecretString::new("secret-alpha"))
                .expect("put a");
            store
                .put_secret(id_b, &SecretString::new("secret-beta"))
                .expect("put b");
        }

        // Tamper directly with raw redb entries while VaultStore is closed.
        {
            let raw_db = Database::open(&db_path).expect("open raw redb");
            let write_txn = raw_db.begin_write().expect("begin_write");
            {
                let mut table = write_txn.open_table(VAULT_SECRETS_TABLE).expect("table");

                let raw_a = table
                    .get(id_a.as_bytes())
                    .expect("get a")
                    .expect("a")
                    .value()
                    .to_vec();
                let mut entry_a: EncryptedEntry = serde_json::from_slice(&raw_a).expect("parse a");
                entry_a.ciphertext[0] ^= 0xff;
                let tampered_a = serde_json::to_vec(&entry_a).expect("serialize a");
                table
                    .insert(id_a.as_bytes(), tampered_a.as_slice())
                    .expect("write tampered a");

                let raw_b = table
                    .get(id_b.as_bytes())
                    .expect("get b")
                    .expect("b")
                    .value()
                    .to_vec();
                let mut entry_b: EncryptedEntry = serde_json::from_slice(&raw_b).expect("parse b");
                // Copy uncorrupted entry_b under id_c to test UUID AAD substitution check.
                let swapped_b = serde_json::to_vec(&entry_b).expect("serialize b");
                table
                    .insert(id_c.as_bytes(), swapped_b.as_slice())
                    .expect("write swapped c");

                entry_b.nonce[0] ^= 0xff;
                let tampered_b = serde_json::to_vec(&entry_b).expect("serialize tampered b");
                table
                    .insert(id_b.as_bytes(), tampered_b.as_slice())
                    .expect("write tampered b");
            }
            write_txn.commit().expect("commit tamper");
        }

        let store = VaultStore::open_with_kdf(&db_path, KdfParams::for_testing()).expect("reopen");
        store.unlock(&master).expect("unlock");

        assert!(matches!(store.get_secret(id_a), Err(VaultError::Crypto)));
        assert!(matches!(store.get_secret(id_b), Err(VaultError::Crypto)));
        assert!(matches!(store.get_secret(id_c), Err(VaultError::Crypto)));
    }
}
