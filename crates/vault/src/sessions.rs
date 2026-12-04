//! Session profile and folder hierarchy CRUD persistence backed by `redb`.

use std::{cmp::Ordering, collections::BTreeMap};

use core_types::{SessionId, SessionProfile, VaultError, VaultResult, new_session_id};
use redb::{ReadableDatabase, ReadableTable};

use crate::store::{VAULT_FOLDERS_TABLE, VAULT_SESSIONS_TABLE, VaultStore};

/// Split and normalize a folder path string (`"Prod/Databases"` or `"Prod\\Databases"`)
/// into trimmed non-empty segments.
pub fn parse_folder_path(path: &str) -> Vec<String> {
    path.split(['/', '\\'])
        .map(str::trim)
        .filter(|seg| !seg.is_empty())
        .map(str::to_owned)
        .collect()
}

/// Format normalized folder path segments into a canonical `/`-separated path string.
pub fn format_folder_path(segments: &[String]) -> String {
    segments.join("/")
}

pub(crate) fn normalize_folder_segments(segments: &[String]) -> Vec<String> {
    segments
        .iter()
        .flat_map(|seg| parse_folder_path(seg))
        .collect()
}

pub(crate) fn register_folder_hierarchy(
    folders: &mut redb::Table<'_, &str, &[u8]>,
    segments: &[String],
) -> VaultResult<()> {
    for depth in 1..=segments.len() {
        let key = format_folder_path(&segments[..depth]);
        folders
            .insert(key.as_str(), &[] as &[u8])
            .map_err(|err| VaultError::Storage(err.to_string()))?;
    }
    Ok(())
}

/// Hierarchical folder node for UI Session Manager rendering.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderNode {
    pub name: String,
    pub path: String,
    pub folders: Vec<FolderNode>,
    pub sessions: Vec<SessionProfile>,
}

/// Root container of the persisted session and folder hierarchy.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SessionTree {
    pub folders: Vec<FolderNode>,
    pub root_sessions: Vec<SessionProfile>,
}

#[derive(Default)]
struct TreeBuilder {
    children: BTreeMap<String, TreeBuilder>,
    sessions: Vec<SessionProfile>,
}

impl TreeBuilder {
    fn ensure_path(&mut self, segments: &[String]) -> &mut TreeBuilder {
        let mut cursor = self;
        for seg in segments {
            cursor = cursor.children.entry(seg.clone()).or_default();
        }
        cursor
    }

    fn into_nodes(self, parent_segments: &[String]) -> Vec<FolderNode> {
        let mut nodes: Vec<FolderNode> = self
            .children
            .into_iter()
            .map(|(name, mut child)| {
                let mut path_segs = parent_segments.to_vec();
                path_segs.push(name.clone());
                let path = format_folder_path(&path_segs);
                sort_sessions(&mut child.sessions);
                let sessions = std::mem::take(&mut child.sessions);
                let folders = child.into_nodes(&path_segs);
                FolderNode {
                    name,
                    path,
                    folders,
                    sessions,
                }
            })
            .collect();

        nodes.sort_by(|a, b| compare_ci(&a.name, &b.name));
        nodes
    }
}

fn compare_ci(a: &str, b: &str) -> Ordering {
    a.to_ascii_lowercase()
        .cmp(&b.to_ascii_lowercase())
        .then_with(|| a.cmp(b))
}

fn sort_sessions(sessions: &mut [SessionProfile]) {
    sessions.sort_by(|a, b| compare_ci(&a.name, &b.name).then_with(|| a.id.cmp(&b.id)));
}

impl VaultStore {
    /// Insert or update a non-secret [`SessionProfile`] and ensure its folder hierarchy exists.
    pub fn upsert_session(&self, profile: &SessionProfile) -> VaultResult<()> {
        let mut normalized = profile.clone();
        normalized.folder = normalize_folder_segments(&profile.folder);
        let bytes =
            serde_json::to_vec(&normalized).map_err(|err| VaultError::Storage(err.to_string()))?;

        let write_txn = self
            .db()
            .begin_write()
            .map_err(|err| VaultError::Storage(err.to_string()))?;
        {
            let mut folders = write_txn
                .open_table(VAULT_FOLDERS_TABLE)
                .map_err(|err| VaultError::Storage(err.to_string()))?;
            register_folder_hierarchy(&mut folders, &normalized.folder)?;

            let mut sessions = write_txn
                .open_table(VAULT_SESSIONS_TABLE)
                .map_err(|err| VaultError::Storage(err.to_string()))?;
            sessions
                .insert(normalized.id.as_bytes(), bytes.as_slice())
                .map_err(|err| VaultError::Storage(err.to_string()))?;
        }
        write_txn
            .commit()
            .map_err(|err| VaultError::Storage(err.to_string()))?;

        Ok(())
    }

    /// Fetch a stored [`SessionProfile`] by its [`SessionId`].
    pub fn get_session(&self, id: SessionId) -> VaultResult<Option<SessionProfile>> {
        let read_txn = self
            .db()
            .begin_read()
            .map_err(|err| VaultError::Storage(err.to_string()))?;
        let sessions = read_txn
            .open_table(VAULT_SESSIONS_TABLE)
            .map_err(|err| VaultError::Storage(err.to_string()))?;
        let Some(guard) = sessions
            .get(id.as_bytes())
            .map_err(|err| VaultError::Storage(err.to_string()))?
        else {
            return Ok(None);
        };

        let profile: SessionProfile = serde_json::from_slice(guard.value())
            .map_err(|err| VaultError::Corrupted(err.to_string()))?;
        Ok(Some(profile))
    }

    /// Delete a stored [`SessionProfile`], returning `true` if it existed.
    pub fn delete_session(&self, id: SessionId) -> VaultResult<bool> {
        let write_txn = self
            .db()
            .begin_write()
            .map_err(|err| VaultError::Storage(err.to_string()))?;
        let removed = {
            let mut sessions = write_txn
                .open_table(VAULT_SESSIONS_TABLE)
                .map_err(|err| VaultError::Storage(err.to_string()))?;
            sessions
                .remove(id.as_bytes())
                .map_err(|err| VaultError::Storage(err.to_string()))?
                .is_some()
        };
        write_txn
            .commit()
            .map_err(|err| VaultError::Storage(err.to_string()))?;

        Ok(removed)
    }

    /// List all stored [`SessionProfile`]s sorted by folder path, name, and ID.
    pub fn list_sessions(&self) -> VaultResult<Vec<SessionProfile>> {
        let read_txn = self
            .db()
            .begin_read()
            .map_err(|err| VaultError::Storage(err.to_string()))?;
        let sessions = read_txn
            .open_table(VAULT_SESSIONS_TABLE)
            .map_err(|err| VaultError::Storage(err.to_string()))?;

        let mut list = Vec::new();
        let iter = sessions
            .iter()
            .map_err(|err| VaultError::Storage(err.to_string()))?;
        for item in iter {
            let (_, val) = item.map_err(|err| VaultError::Storage(err.to_string()))?;
            let profile: SessionProfile = serde_json::from_slice(val.value())
                .map_err(|err| VaultError::Corrupted(err.to_string()))?;
            list.push(profile);
        }

        list.sort_by(|a, b| {
            let fa = format_folder_path(&a.folder);
            let fb = format_folder_path(&b.folder);
            compare_ci(&fa, &fb)
                .then_with(|| compare_ci(&a.name, &b.name))
                .then_with(|| a.id.cmp(&b.id))
        });
        Ok(list)
    }

    /// Move an existing session into `new_folder` (empty string moves to root).
    pub fn move_session(&self, id: SessionId, new_folder: &str) -> VaultResult<()> {
        let mut profile = self
            .get_session(id)?
            .ok_or_else(|| VaultError::NotFound(id.to_string()))?;
        profile.folder = parse_folder_path(new_folder);
        self.upsert_session(&profile)
    }

    /// Clone an existing session profile with a fresh [`SessionId`] (never copies vault secrets).
    pub fn clone_session(
        &self,
        id: SessionId,
        new_name: Option<String>,
    ) -> VaultResult<SessionProfile> {
        let existing = self
            .get_session(id)?
            .ok_or_else(|| VaultError::NotFound(id.to_string()))?;

        let mut cloned = existing;
        cloned.id = new_session_id();
        cloned.name = new_name.unwrap_or_else(|| format!("{} (Copy)", cloned.name));
        self.upsert_session(&cloned)?;
        Ok(cloned)
    }

    /// Create a folder path (and any missing ancestor folders). Empty paths are no-ops.
    pub fn create_folder(&self, path: &str) -> VaultResult<()> {
        let segments = parse_folder_path(path);
        if segments.is_empty() {
            return Ok(());
        }

        let write_txn = self
            .db()
            .begin_write()
            .map_err(|err| VaultError::Storage(err.to_string()))?;
        {
            let mut folders = write_txn
                .open_table(VAULT_FOLDERS_TABLE)
                .map_err(|err| VaultError::Storage(err.to_string()))?;
            register_folder_hierarchy(&mut folders, &segments)?;
        }
        write_txn
            .commit()
            .map_err(|err| VaultError::Storage(err.to_string()))?;

        Ok(())
    }

    /// List all persisted normalized folder paths in sorted order.
    pub fn list_folders(&self) -> VaultResult<Vec<String>> {
        let read_txn = self
            .db()
            .begin_read()
            .map_err(|err| VaultError::Storage(err.to_string()))?;
        let folders = read_txn
            .open_table(VAULT_FOLDERS_TABLE)
            .map_err(|err| VaultError::Storage(err.to_string()))?;

        let mut list = Vec::new();
        let iter = folders
            .iter()
            .map_err(|err| VaultError::Storage(err.to_string()))?;
        for item in iter {
            let (key, _) = item.map_err(|err| VaultError::Storage(err.to_string()))?;
            list.push(key.value().to_owned());
        }
        list.sort_by(|a, b| compare_ci(a, b));
        Ok(list)
    }

    /// Atomically rename `old_path` to `new_path`, updating nested folders and all matching sessions.
    /// Returns the number of session profiles updated.
    pub fn rename_folder(&self, old_path: &str, new_path: &str) -> VaultResult<usize> {
        let old_segs = parse_folder_path(old_path);
        if old_segs.is_empty() {
            return Err(VaultError::NotFound(
                "folder path cannot be empty".to_owned(),
            ));
        }
        let new_segs = parse_folder_path(new_path);

        let write_txn = self
            .db()
            .begin_write()
            .map_err(|err| VaultError::Storage(err.to_string()))?;

        let updated_sessions = {
            let mut folders = write_txn
                .open_table(VAULT_FOLDERS_TABLE)
                .map_err(|err| VaultError::Storage(err.to_string()))?;
            let mut sessions = write_txn
                .open_table(VAULT_SESSIONS_TABLE)
                .map_err(|err| VaultError::Storage(err.to_string()))?;

            let mut matched_folders: Vec<(String, Vec<String>)> = Vec::new();
            {
                let iter = folders
                    .iter()
                    .map_err(|err| VaultError::Storage(err.to_string()))?;
                for item in iter {
                    let (key, _) = item.map_err(|err| VaultError::Storage(err.to_string()))?;
                    let key_str = key.value().to_owned();
                    let segs = parse_folder_path(&key_str);
                    if segs.starts_with(&old_segs) {
                        matched_folders.push((key_str, segs));
                    }
                }
            }

            let mut matched_sessions: Vec<SessionProfile> = Vec::new();
            {
                let iter = sessions
                    .iter()
                    .map_err(|err| VaultError::Storage(err.to_string()))?;
                for item in iter {
                    let (_, val) = item.map_err(|err| VaultError::Storage(err.to_string()))?;
                    let mut profile: SessionProfile = serde_json::from_slice(val.value())
                        .map_err(|err| VaultError::Corrupted(err.to_string()))?;
                    profile.folder = normalize_folder_segments(&profile.folder);
                    if profile.folder.starts_with(&old_segs) {
                        matched_sessions.push(profile);
                    }
                }
            }

            if matched_folders.is_empty() && matched_sessions.is_empty() {
                return Err(VaultError::NotFound(format_folder_path(&old_segs)));
            }

            if old_segs == new_segs {
                return Ok(0);
            }

            for (old_key, _) in &matched_folders {
                let _ = folders
                    .remove(old_key.as_str())
                    .map_err(|err| VaultError::Storage(err.to_string()))?;
            }
            register_folder_hierarchy(&mut folders, &new_segs)?;
            for (_, segs) in &matched_folders {
                let mut renamed_segs = new_segs.clone();
                renamed_segs.extend_from_slice(&segs[old_segs.len()..]);
                register_folder_hierarchy(&mut folders, &renamed_segs)?;
            }

            let mut count = 0usize;
            for mut profile in matched_sessions {
                let mut renamed_segs = new_segs.clone();
                renamed_segs.extend_from_slice(&profile.folder[old_segs.len()..]);
                profile.folder = renamed_segs;
                let bytes = serde_json::to_vec(&profile)
                    .map_err(|err| VaultError::Storage(err.to_string()))?;
                sessions
                    .insert(profile.id.as_bytes(), bytes.as_slice())
                    .map_err(|err| VaultError::Storage(err.to_string()))?;
                count += 1;
            }
            count
        };

        write_txn
            .commit()
            .map_err(|err| VaultError::Storage(err.to_string()))?;
        Ok(updated_sessions)
    }

    /// Delete a folder path. When `recursive` is `false`, returns an error if the folder contains
    /// child folders or sessions; when `recursive` is `true`, removes all nested folders and sessions
    /// and returns the number of removed sessions.
    pub fn delete_folder(&self, path: &str, recursive: bool) -> VaultResult<usize> {
        let target_segs = parse_folder_path(path);
        if target_segs.is_empty() {
            return Ok(0);
        }

        let write_txn = self
            .db()
            .begin_write()
            .map_err(|err| VaultError::Storage(err.to_string()))?;

        let deleted_sessions = {
            let mut folders = write_txn
                .open_table(VAULT_FOLDERS_TABLE)
                .map_err(|err| VaultError::Storage(err.to_string()))?;
            let mut sessions = write_txn
                .open_table(VAULT_SESSIONS_TABLE)
                .map_err(|err| VaultError::Storage(err.to_string()))?;

            let mut matched_folders: Vec<(String, Vec<String>)> = Vec::new();
            {
                let iter = folders
                    .iter()
                    .map_err(|err| VaultError::Storage(err.to_string()))?;
                for item in iter {
                    let (key, _) = item.map_err(|err| VaultError::Storage(err.to_string()))?;
                    let key_str = key.value().to_owned();
                    let segs = parse_folder_path(&key_str);
                    if segs.starts_with(&target_segs) {
                        matched_folders.push((key_str, segs));
                    }
                }
            }

            let mut matched_session_ids: Vec<SessionId> = Vec::new();
            {
                let iter = sessions
                    .iter()
                    .map_err(|err| VaultError::Storage(err.to_string()))?;
                for item in iter {
                    let (_, val) = item.map_err(|err| VaultError::Storage(err.to_string()))?;
                    let profile: SessionProfile = serde_json::from_slice(val.value())
                        .map_err(|err| VaultError::Corrupted(err.to_string()))?;
                    if normalize_folder_segments(&profile.folder).starts_with(&target_segs) {
                        matched_session_ids.push(profile.id);
                    }
                }
            }

            if !recursive {
                let has_child_folder = matched_folders
                    .iter()
                    .any(|(_, segs)| segs.len() > target_segs.len());
                if has_child_folder || !matched_session_ids.is_empty() {
                    return Err(VaultError::Storage(format!(
                        "folder '{}' is not empty",
                        format_folder_path(&target_segs)
                    )));
                }
                let exact_key = format_folder_path(&target_segs);
                let _ = folders
                    .remove(exact_key.as_str())
                    .map_err(|err| VaultError::Storage(err.to_string()))?;
                0
            } else {
                for (folder_key, _) in &matched_folders {
                    let _ = folders
                        .remove(folder_key.as_str())
                        .map_err(|err| VaultError::Storage(err.to_string()))?;
                }
                for id in &matched_session_ids {
                    let _ = sessions
                        .remove(id.as_bytes())
                        .map_err(|err| VaultError::Storage(err.to_string()))?;
                }
                matched_session_ids.len()
            }
        };

        write_txn
            .commit()
            .map_err(|err| VaultError::Storage(err.to_string()))?;
        Ok(deleted_sessions)
    }

    /// Construct a deterministic, sorted [`SessionTree`] combining folders and sessions.
    pub fn build_session_tree(&self) -> VaultResult<SessionTree> {
        let folder_paths = self.list_folders()?;
        let session_list = self.list_sessions()?;

        let mut root = TreeBuilder::default();
        for folder_path in folder_paths {
            let segs = parse_folder_path(&folder_path);
            if !segs.is_empty() {
                let _ = root.ensure_path(&segs);
            }
        }

        for mut session in session_list {
            session.folder = normalize_folder_segments(&session.folder);
            if session.folder.is_empty() {
                root.sessions.push(session);
            } else {
                let segs = session.folder.clone();
                root.ensure_path(&segs).sessions.push(session);
            }
        }

        sort_sessions(&mut root.sessions);
        let root_sessions = std::mem::take(&mut root.sessions);
        let folders = root.into_nodes(&[]);
        Ok(SessionTree {
            folders,
            root_sessions,
        })
    }

    /// Filter sessions by case-insensitive substring across name/host/username/folder/tags,
    /// plus an optional exact (case-insensitive) tag filter.
    pub fn search_sessions(
        &self,
        query: &str,
        tag: Option<&str>,
    ) -> VaultResult<Vec<SessionProfile>> {
        let query_lower = query.trim().to_ascii_lowercase();
        let tag_filter = tag
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .map(str::to_ascii_lowercase);

        let all = self.list_sessions()?;
        let filtered = all
            .into_iter()
            .filter(|profile| {
                if let Some(required_tag) = &tag_filter
                    && !profile
                        .tags
                        .iter()
                        .any(|t| t.eq_ignore_ascii_case(required_tag))
                {
                    return false;
                }

                if query_lower.is_empty() {
                    return true;
                }

                let folder_str = format_folder_path(&profile.folder).to_ascii_lowercase();
                profile.name.to_ascii_lowercase().contains(&query_lower)
                    || profile.host.to_ascii_lowercase().contains(&query_lower)
                    || profile
                        .username
                        .as_deref()
                        .is_some_and(|u| u.to_ascii_lowercase().contains(&query_lower))
                    || folder_str.contains(&query_lower)
                    || profile
                        .tags
                        .iter()
                        .any(|t| t.to_ascii_lowercase().contains(&query_lower))
            })
            .collect();

        Ok(filtered)
    }
}

#[cfg(test)]
mod tests {
    use core_types::{AuthMethod, ProtocolKind, TabColor};

    use super::*;
    use crate::KdfParams;

    fn open_test_vault() -> (tempfile::TempDir, VaultStore) {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("sessions.redb");
        let store =
            VaultStore::open_with_kdf(&path, KdfParams::for_testing()).expect("open test vault");
        (dir, store)
    }

    fn make_ssh_profile(name: &str, host: &str, folder: &[&str], tags: &[&str]) -> SessionProfile {
        let mut profile = SessionProfile::new(name, ProtocolKind::Ssh, host);
        profile.folder = folder.iter().map(|s| (*s).to_owned()).collect();
        profile.tags = tags.iter().map(|s| (*s).to_owned()).collect();
        profile.username = Some("ops".to_owned());
        profile.tab_color = Some(TabColor::PROD_RED);
        profile.auth = AuthMethod::Agent;
        profile
    }

    #[test]
    fn session_crud_move_clone_and_tree_persistence() {
        let dir = tempfile::tempdir().expect("tempdir");
        let db_path = dir.path().join("vault.redb");

        let mut root_s = make_ssh_profile("local-bastion", "127.0.0.1", &[], &["bastion"]);
        root_s.username = Some("admin".to_owned());
        let prod_db = make_ssh_profile("prod-db", "10.0.1.10", &["Prod", "Databases"], &["pg"]);
        let prod_web = make_ssh_profile("prod-web", "10.0.1.20", &["Prod", "Web"], &["nginx"]);

        let cloned_id;
        {
            let store =
                VaultStore::open_with_kdf(&db_path, KdfParams::for_testing()).expect("open");
            store.upsert_session(&root_s).expect("upsert root");
            store.upsert_session(&prod_db).expect("upsert db");
            store.upsert_session(&prod_web).expect("upsert web");
            store.create_folder("Empty/Sub").expect("empty folder");

            assert_eq!(
                store.get_session(prod_db.id).expect("get"),
                Some(prod_db.clone())
            );
            assert_eq!(store.list_sessions().expect("list").len(), 3);

            let cloned = store
                .clone_session(prod_db.id, None)
                .expect("clone prod-db");
            assert_ne!(cloned.id, prod_db.id);
            assert_eq!(cloned.name, "prod-db (Copy)");
            assert_eq!(cloned.host, prod_db.host);
            cloned_id = cloned.id;

            store
                .move_session(cloned_id, "Staging/Databases")
                .expect("move cloned");
            assert!(store.delete_session(prod_web.id).expect("delete web"));
            assert!(!store.delete_session(prod_web.id).expect("delete missing"));
        }

        let reopened =
            VaultStore::open_with_kdf(&db_path, KdfParams::for_testing()).expect("reopen");
        let tree = reopened.build_session_tree().expect("build tree");
        assert_eq!(tree.root_sessions.len(), 1);
        assert_eq!(tree.root_sessions[0].name, "local-bastion");

        let folder_names: Vec<&str> = tree.folders.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(folder_names, vec!["Empty", "Prod", "Staging"]);
        assert_eq!(tree.folders[0].folders[0].path, "Empty/Sub");
        assert_eq!(tree.folders[1].folders[0].sessions[0].id, prod_db.id);
        assert_eq!(tree.folders[2].folders[0].sessions[0].id, cloned_id);
    }

    #[test]
    fn folder_crud_rename_and_recursive_delete() {
        let (_dir, store) = open_test_vault();
        let db = make_ssh_profile("db-01", "10.0.2.1", &["Prod", "Databases"], &["db"]);
        let api = make_ssh_profile("api-01", "10.0.2.2", &["Prod", "API"], &["api"]);
        let dev = make_ssh_profile("dev-01", "10.0.3.1", &["Dev"], &["dev"]);

        store.upsert_session(&db).expect("upsert db");
        store.upsert_session(&api).expect("upsert api");
        store.upsert_session(&dev).expect("upsert dev");
        store.create_folder("EmptyLeaf").expect("create empty");

        let renamed = store
            .rename_folder("Prod", "Production/Primary")
            .expect("rename folder");
        assert_eq!(renamed, 2);

        let db_after = store.get_session(db.id).expect("get db").expect("exists");
        assert_eq!(db_after.folder, vec!["Production", "Primary", "Databases"]);
        let api_after = store.get_session(api.id).expect("get api").expect("exists");
        assert_eq!(api_after.folder, vec!["Production", "Primary", "API"]);

        // Non-recursive delete fails on non-empty folder, succeeds on empty folder.
        assert!(store.delete_folder("Production", false).is_err());
        assert_eq!(
            store.delete_folder("EmptyLeaf", false).expect("del empty"),
            0
        );

        // Recursive delete removes all nested folders and sessions under Production.
        let removed_count = store
            .delete_folder("Production", true)
            .expect("recursive delete");
        assert_eq!(removed_count, 2);
        assert!(store.get_session(db.id).expect("get db").is_none());
        assert!(store.get_session(api.id).expect("get api").is_none());
        assert!(store.get_session(dev.id).expect("get dev").is_some());
        assert_eq!(store.list_folders().expect("folders"), vec!["Dev"]);
    }

    #[test]
    fn search_sessions_filters_by_query_and_tag() {
        let (_dir, store) = open_test_vault();
        let mut s1 = make_ssh_profile(
            "Core-DB",
            "10.10.1.5",
            &["Prod", "EU"],
            &["postgres", "vip"],
        );
        s1.username = Some("dbadmin".to_owned());
        let mut s2 = make_ssh_profile("Edge-Proxy", "edge.staging.net", &["Staging"], &["nginx"]);
        s2.username = Some("ubuntu".to_owned());
        let s3 = make_ssh_profile(
            "Analytics-DB",
            "10.10.2.9",
            &["Prod"],
            &["clickhouse", "vip"],
        );

        store.upsert_session(&s1).expect("s1");
        store.upsert_session(&s2).expect("s2");
        store.upsert_session(&s3).expect("s3");

        assert_eq!(store.search_sessions("db", None).expect("q db").len(), 2);
        assert_eq!(
            store.search_sessions("ubuntu", None).expect("q user"),
            vec![s2.clone()]
        );
        assert_eq!(
            store.search_sessions("eu", None).expect("q folder"),
            vec![s1.clone()]
        );
        assert_eq!(
            store
                .search_sessions("", Some("VIP"))
                .expect("tag vip")
                .len(),
            2
        );
        assert_eq!(
            store
                .search_sessions("core", Some("vip"))
                .expect("query + tag"),
            vec![s1]
        );
        assert!(
            store
                .search_sessions("edge", Some("vip"))
                .expect("mismatch")
                .is_empty()
        );
    }
}
