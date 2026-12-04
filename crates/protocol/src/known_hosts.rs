//! Pure-Rust persistent Trust-On-First-Use (TOFU) SSH `known_hosts` verifier.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use core_types::{TransportResult, async_trait};

use crate::ssh::{HostKeyInfo, HostKeyVerifier};

/// Single persisted server host-key record stored inside [`KnownHostsStore`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KnownHostRecord {
    pub host: String,
    pub port: u16,
    pub algorithm: String,
    pub sha256_fingerprint: String,
    pub key_openssh: String,
}

impl KnownHostRecord {
    fn from_info(info: &HostKeyInfo) -> Self {
        Self {
            host: normalize_host(&info.host),
            port: effective_port(info.port),
            algorithm: info.algorithm.trim().to_owned(),
            sha256_fingerprint: info.sha256_fingerprint.trim().to_owned(),
            key_openssh: info.key_openssh.trim().to_owned(),
        }
    }

    fn key(&self) -> (String, u16, String) {
        (self.host.clone(), self.port, self.algorithm.clone())
    }
}

fn normalize_host(host: &str) -> String {
    host.trim().to_ascii_lowercase()
}

const fn effective_port(port: u16) -> u16 {
    if port == 0 { 22 } else { port }
}

/// Resolve the OS-specific KazeTerm `known_hosts` path for explicit environment values.
pub fn resolve_known_hosts_path_for(
    os: &str,
    home: Option<&str>,
    xdg_config_home: Option<&str>,
    appdata: Option<&str>,
    userprofile: Option<&str>,
) -> PathBuf {
    fn non_empty(opt: Option<&str>) -> Option<&str> {
        opt.map(str::trim).filter(|s| !s.is_empty())
    }

    let dir = match os {
        "macos" => {
            if let Some(home_dir) = non_empty(home) {
                PathBuf::from(home_dir)
                    .join("Library")
                    .join("Application Support")
                    .join("KazeTerm")
            } else {
                PathBuf::from(".kazeterm")
            }
        }
        "windows" => {
            if let Some(app_data) = non_empty(appdata) {
                PathBuf::from(app_data).join("KazeTerm")
            } else if let Some(profile) = non_empty(userprofile) {
                PathBuf::from(profile)
                    .join("AppData")
                    .join("Roaming")
                    .join("KazeTerm")
            } else {
                PathBuf::from(".kazeterm")
            }
        }
        _ => {
            if let Some(xdg) = non_empty(xdg_config_home) {
                PathBuf::from(xdg).join("kazeterm")
            } else if let Some(home_dir) = non_empty(home) {
                PathBuf::from(home_dir).join(".config").join("kazeterm")
            } else {
                PathBuf::from(".kazeterm")
            }
        }
    };
    dir.join("known_hosts")
}

/// Return the default cross-platform `known_hosts` file path inside KazeTerm's config directory.
pub fn default_known_hosts_path() -> PathBuf {
    let home = std::env::var("HOME").ok();
    let xdg = std::env::var("XDG_CONFIG_HOME").ok();
    let appdata = std::env::var("APPDATA").ok();
    let userprofile = std::env::var("USERPROFILE").ok();
    resolve_known_hosts_path_for(
        std::env::consts::OS,
        home.as_deref(),
        xdg.as_deref(),
        appdata.as_deref(),
        userprofile.as_deref(),
    )
}

/// Thread-safe, atomically persisted Trust-On-First-Use (TOFU) `known_hosts` store.
#[derive(Debug)]
pub struct KnownHostsStore {
    path: Option<PathBuf>,
    entries: Mutex<HashMap<(String, u16, String), KnownHostRecord>>,
}

impl KnownHostsStore {
    /// Return the process-wide shared default [`KnownHostsStore`] backed by [`default_known_hosts_path`].
    pub fn global_default() -> Arc<Self> {
        static GLOBAL: OnceLock<Arc<KnownHostsStore>> = OnceLock::new();
        Arc::clone(GLOBAL.get_or_init(|| Arc::new(Self::default_location())))
    }

    /// Construct a store backed by [`default_known_hosts_path`].
    pub fn default_location() -> Self {
        Self::at_path(default_known_hosts_path())
    }

    /// Construct a persistent store backed by `path`, loading any existing records on disk.
    pub fn at_path(path: impl Into<PathBuf>) -> Self {
        let path = path.into();
        let entries = load_records(&path).unwrap_or_default();
        Self {
            path: Some(path),
            entries: Mutex::new(entries),
        }
    }

    /// Construct an isolated in-memory TOFU store (no disk I/O, useful for tests).
    pub fn in_memory() -> Self {
        Self {
            path: None,
            entries: Mutex::new(HashMap::new()),
        }
    }

    /// File path backing this store, if persistent.
    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    /// Number of currently trusted `(host, port, algorithm)` records.
    pub fn len(&self) -> usize {
        self.entries
            .lock()
            .expect("known_hosts mutex poisoned")
            .len()
    }

    /// Whether no host keys have been trusted yet.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Snapshot all currently trusted host-key records sorted deterministically.
    pub fn list_records(&self) -> Vec<KnownHostRecord> {
        let guard = self.entries.lock().expect("known_hosts mutex poisoned");
        let mut records: Vec<_> = guard.values().cloned().collect();
        records.sort_by(|a, b| {
            a.host
                .cmp(&b.host)
                .then_with(|| a.port.cmp(&b.port))
                .then_with(|| a.algorithm.cmp(&b.algorithm))
        });
        records
    }

    /// Look up the trusted record for `(host, port, algorithm)`, if present.
    pub fn get(&self, host: &str, port: u16, algorithm: &str) -> Option<KnownHostRecord> {
        let key = (
            normalize_host(host),
            effective_port(port),
            algorithm.trim().to_owned(),
        );
        self.entries
            .lock()
            .expect("known_hosts mutex poisoned")
            .get(&key)
            .cloned()
    }

    /// Remove a stored record for `(host, port, algorithm)`, persisting the update if present.
    pub fn remove(&self, host: &str, port: u16, algorithm: &str) -> Result<bool, String> {
        let key = (
            normalize_host(host),
            effective_port(port),
            algorithm.trim().to_owned(),
        );
        let mut guard = self.entries.lock().expect("known_hosts mutex poisoned");
        let removed = guard.remove(&key).is_some();
        if removed && let Some(path) = &self.path {
            persist_records(path, &guard)?;
        }
        Ok(removed)
    }

    /// Verify a presented server [`HostKeyInfo`] under Trust-On-First-Use (TOFU) semantics.
    ///
    /// - First connection for `(host, port, algorithm)` trusts and persists the key.
    /// - Subsequent connections must match both `sha256_fingerprint` and `key_openssh`.
    /// - Any mismatch fails with a detailed expected-vs-presented MITM error message.
    pub fn verify_or_trust(&self, info: &HostKeyInfo) -> Result<(), String> {
        let record = KnownHostRecord::from_info(info);
        if record.host.is_empty() || record.host.chars().any(char::is_whitespace) {
            return Err("invalid SSH hostname for known_hosts verification".to_owned());
        }
        if record.algorithm.is_empty()
            || record.sha256_fingerprint.is_empty()
            || record.key_openssh.is_empty()
        {
            return Err(format!(
                "incomplete SSH host key presented by {}:{}",
                record.host, record.port
            ));
        }

        let key = record.key();
        let mut guard = self.entries.lock().expect("known_hosts mutex poisoned");
        if let Some(existing) = guard.get(&key) {
            if existing.sha256_fingerprint == record.sha256_fingerprint
                && existing.key_openssh == record.key_openssh
            {
                return Ok(());
            }
            return Err(format!(
                "REMOTE HOST IDENTIFICATION HAS CHANGED (possible MITM) for {}:{} ({}): expected fingerprint {}, presented fingerprint {}",
                record.host,
                record.port,
                record.algorithm,
                existing.sha256_fingerprint,
                record.sha256_fingerprint
            ));
        }

        if let Some(path) = &self.path {
            let mut updated = guard.clone();
            updated.insert(key.clone(), record.clone());
            persist_records(path, &updated)?;
        }
        guard.insert(key, record);
        Ok(())
    }
}

#[async_trait]
impl HostKeyVerifier for KnownHostsStore {
    async fn verify_host_key(&self, info: &HostKeyInfo) -> TransportResult<bool> {
        Ok(self.verify_or_trust(info).is_ok())
    }
}

fn format_host_port(host: &str, port: u16) -> String {
    format!("[{host}]:{port}")
}

fn parse_host_port(token: &str) -> Option<(String, u16)> {
    let inner = token.strip_prefix('[')?;
    let (host, port_str) = inner.rsplit_once("]:")?;
    let port: u16 = port_str.parse().ok()?;
    let norm = normalize_host(host);
    if norm.is_empty() {
        return None;
    }
    Some((norm, effective_port(port)))
}

fn parse_record_line(line: &str) -> Option<KnownHostRecord> {
    let trimmed = line.trim();
    if trimmed.is_empty() || trimmed.starts_with('#') {
        return None;
    }

    let mut parts = trimmed.splitn(4, '\t');
    let (host_port, algorithm, fingerprint, key_openssh) =
        match (parts.next(), parts.next(), parts.next(), parts.next()) {
            (Some(hp), Some(alg), Some(fp), Some(key)) => (hp, alg, fp, key),
            _ => {
                let mut ws = trimmed.split_whitespace();
                let hp = ws.next()?;
                let alg = ws.next()?;
                let fp = ws.next()?;
                let rem = ws.collect::<Vec<_>>().join(" ");
                return parse_fields(hp, alg, fp, &rem);
            }
        };
    parse_fields(host_port, algorithm, fingerprint, key_openssh)
}

fn parse_fields(
    host_port: &str,
    algorithm: &str,
    fingerprint: &str,
    key_openssh: &str,
) -> Option<KnownHostRecord> {
    let (host, port) = parse_host_port(host_port.trim())?;
    let algorithm = algorithm.trim();
    let sha256_fingerprint = fingerprint.trim();
    let key_openssh = key_openssh.trim();
    if algorithm.is_empty() || sha256_fingerprint.is_empty() || key_openssh.is_empty() {
        return None;
    }
    Some(KnownHostRecord {
        host,
        port,
        algorithm: algorithm.to_owned(),
        sha256_fingerprint: sha256_fingerprint.to_owned(),
        key_openssh: key_openssh.to_owned(),
    })
}

fn load_records(path: &Path) -> Result<HashMap<(String, u16, String), KnownHostRecord>, String> {
    let content = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(HashMap::new()),
        Err(err) => {
            return Err(format!(
                "failed to read known_hosts file `{}`: {err}",
                path.display()
            ));
        }
    };

    let mut map = HashMap::new();
    for line in content.lines() {
        if let Some(rec) = parse_record_line(line) {
            map.insert(rec.key(), rec);
        }
    }
    Ok(map)
}

fn persist_records(
    path: &Path,
    records: &HashMap<(String, u16, String), KnownHostRecord>,
) -> Result<(), String> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(|err| {
            format!(
                "failed to create known_hosts directory `{}`: {err}",
                parent.display()
            )
        })?;
    }

    let mut sorted: Vec<_> = records.values().collect();
    sorted.sort_by(|a, b| {
        a.host
            .cmp(&b.host)
            .then_with(|| a.port.cmp(&b.port))
            .then_with(|| a.algorithm.cmp(&b.algorithm))
    });

    let mut buf = String::from("# KazeTerm known_hosts (TOFU)\n");
    for rec in sorted {
        buf.push_str(&format!(
            "{}\t{}\t{}\t{}\n",
            format_host_port(&rec.host, rec.port),
            rec.algorithm,
            rec.sha256_fingerprint,
            rec.key_openssh.trim(),
        ));
    }

    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("known_hosts");
    let tmp_path = path.with_file_name(format!("{file_name}.tmp.{}", std::process::id()));
    fs::write(&tmp_path, buf.as_bytes()).map_err(|err| {
        format!(
            "failed to write temporary known_hosts `{}`: {err}",
            tmp_path.display()
        )
    })?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let _ = fs::set_permissions(&tmp_path, fs::Permissions::from_mode(0o600));
    }

    if let Err(err) = fs::rename(&tmp_path, path) {
        if err.kind() == std::io::ErrorKind::AlreadyExists {
            let _ = fs::remove_file(path);
            if let Err(retry_err) = fs::rename(&tmp_path, path) {
                let _ = fs::remove_file(&tmp_path);
                return Err(format!(
                    "failed to persist known_hosts `{}`: {retry_err}",
                    path.display()
                ));
            }
            return Ok(());
        }
        let _ = fs::remove_file(&tmp_path);
        return Err(format!(
            "failed to persist known_hosts `{}`: {err}",
            path.display()
        ));
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_info(host: &str, port: u16, alg: &str, fp: &str, key: &str) -> HostKeyInfo {
        HostKeyInfo {
            host: host.to_owned(),
            port,
            algorithm: alg.to_owned(),
            sha256_fingerprint: fp.to_owned(),
            key_openssh: key.to_owned(),
        }
    }

    #[test]
    fn tofu_accepts_new_persists_matches_and_rejects_changed_key() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("known_hosts");
        let store = KnownHostsStore::at_path(&path);

        let key1 = sample_info(
            "prod.example.com",
            22,
            "ssh-ed25519",
            "SHA256:AAAA1111",
            "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIkeyone",
        );

        // First connection: trusted and persisted.
        store
            .verify_or_trust(&key1)
            .expect("first key must be trusted");
        assert_eq!(store.len(), 1);
        assert!(path.exists(), "known_hosts file should be created");

        // Reload from disk and verify case-insensitive matching host succeeds.
        let reloaded = KnownHostsStore::at_path(&path);
        assert_eq!(reloaded.len(), 1);
        let key1_upper = sample_info(
            "PROD.EXAMPLE.COM",
            22,
            "ssh-ed25519",
            "SHA256:AAAA1111",
            "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIkeyone",
        );
        reloaded
            .verify_or_trust(&key1_upper)
            .expect("matching key after reload must succeed");

        // Changed key for same host/port/algorithm must be rejected with clear fingerprints.
        let mitm_key = sample_info(
            "prod.example.com",
            22,
            "ssh-ed25519",
            "SHA256:EVIL9999",
            "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIevilkey",
        );
        let err = reloaded
            .verify_or_trust(&mitm_key)
            .expect_err("changed host key must be rejected");
        assert!(err.contains("CHANGED"), "unexpected error: {err}");
        assert!(err.contains("SHA256:AAAA1111"));
        assert!(err.contains("SHA256:EVIL9999"));

        // Different port on same host is tracked independently.
        let alt_port = sample_info(
            "prod.example.com",
            2222,
            "ssh-ed25519",
            "SHA256:ALT2222",
            "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIaltport",
        );
        reloaded
            .verify_or_trust(&alt_port)
            .expect("different port should trust independently");
        assert_eq!(reloaded.len(), 2);

        // Removing key lets new key be re-trusted.
        assert!(
            reloaded
                .remove("prod.example.com", 22, "ssh-ed25519")
                .expect("remove")
        );
        reloaded
            .verify_or_trust(&mitm_key)
            .expect("key should trust after explicit removal");
    }

    #[test]
    fn resolves_platform_known_hosts_paths() {
        assert_eq!(
            resolve_known_hosts_path_for("macos", Some("/Users/dev"), None, None, None),
            PathBuf::from("/Users/dev/Library/Application Support/KazeTerm/known_hosts")
        );
        assert_eq!(
            resolve_known_hosts_path_for("linux", Some("/home/dev"), Some("/xdg/cfg"), None, None),
            PathBuf::from("/xdg/cfg/kazeterm/known_hosts")
        );
        assert_eq!(
            resolve_known_hosts_path_for(
                "windows",
                None,
                None,
                Some("C:\\Users\\dev\\AppData\\Roaming"),
                None
            ),
            PathBuf::from("C:\\Users\\dev\\AppData\\Roaming")
                .join("KazeTerm")
                .join("known_hosts")
        );
    }
}
