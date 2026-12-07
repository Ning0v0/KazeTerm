//! Fault-tolerant pure-Rust Xshell (`.xsh`) INI parser and recursive [`VaultStore`] importer.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use core_types::{
    AuthMethod, PortForwardRule, ProtocolKind, SessionProfile, VaultError, VaultResult,
    new_session_id,
};

use crate::openssh_import::ImportReport;
use crate::putty_import::decode_config_text;
use crate::sessions::{normalize_folder_segments, parse_folder_path};
use crate::store::VaultStore;

/// Result of parsing a single Xshell `.xsh` file without touching the database.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct XshellParseResult {
    pub session: Option<SessionProfile>,
    pub warnings: Vec<String>,
}

/// Parse Xshell `.xsh` bytes (UTF-8 or UTF-16LE/BE) into an optional [`SessionProfile`].
///
/// Any saved Xshell `Password` field is strictly ignored to protect credentials; a non-fatal
/// warning is added to [`XshellParseResult::warnings`] instead.
pub fn parse_xshell_xsh(
    bytes: &[u8],
    session_name: &str,
    folder: &[String],
) -> VaultResult<XshellParseResult> {
    let text = decode_config_text(bytes)?;
    let mut props: HashMap<(String, String), String> = HashMap::new();
    let mut current_section = String::new();

    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with(';') || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            current_section = line[1..line.len() - 1].trim().to_ascii_lowercase();
            continue;
        }
        if let Some((key, val)) = line.split_once('=') {
            props.insert(
                (current_section.clone(), key.trim().to_ascii_lowercase()),
                val.trim().to_owned(),
            );
        }
    }

    let get = |section: &str, key: &str| -> Option<&str> {
        props
            .get(&(section.to_ascii_lowercase(), key.to_ascii_lowercase()))
            .map(String::as_str)
    };

    let mut warnings = Vec::new();
    let raw_proto = get("connection", "protocol").unwrap_or("SSH").trim();
    let protocol = match raw_proto.to_ascii_uppercase().as_str() {
        "SSH" | "" => ProtocolKind::Ssh,
        "TELNET" => ProtocolKind::Telnet,
        "SERIAL" => ProtocolKind::Serial,
        "LOCAL" => ProtocolKind::LocalPty,
        other => {
            warnings.push(format!(
                "Xshell session '{session_name}': unsupported protocol '{other}', skipped"
            ));
            return Ok(XshellParseResult {
                session: None,
                warnings,
            });
        }
    };

    let host = get("connection", "host")
        .or_else(|| {
            (protocol == ProtocolKind::Serial)
                .then(|| get("connection:serial", "port").unwrap_or(""))
        })
        .unwrap_or("")
        .trim()
        .to_owned();

    if host.is_empty() && protocol != ProtocolKind::LocalPty {
        warnings.push(format!(
            "Xshell session '{session_name}': missing Host entry, skipped"
        ));
        return Ok(XshellParseResult {
            session: None,
            warnings,
        });
    }

    let port = match protocol {
        ProtocolKind::LocalPty | ProtocolKind::Serial => 0,
        _ => get("connection", "port")
            .and_then(|p| p.parse::<u16>().ok())
            .filter(|&p| p > 0)
            .or_else(|| protocol.default_port())
            .unwrap_or(0),
    };

    let username = get("connection:authentication", "username")
        .map(str::trim)
        .filter(|u| !u.is_empty())
        .map(str::to_owned);

    // Secret hygiene: never store or log raw/obfuscated password values.
    if get("connection:authentication", "password")
        .map(str::trim)
        .is_some_and(|pw| !pw.is_empty())
    {
        warnings.push(format!(
            "Xshell session '{session_name}': saved password skipped for security; re-enter credentials in KazeTerm's encrypted vault"
        ));
    }

    let method = get("connection:authentication", "method")
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let user_key = get("connection:authentication", "userkey")
        .map(str::trim)
        .filter(|k| !k.is_empty());

    let auth = match method.as_str() {
        "public key" | "publickey" => match user_key {
            Some(key) => AuthMethod::PublicKey {
                identity_file: PathBuf::from(key),
            },
            None => AuthMethod::Agent,
        },
        "password" => AuthMethod::Password,
        "keyboard interactive" | "keyboard-interactive" => AuthMethod::KeyboardInteractive,
        _ => match user_key {
            Some(key) => AuthMethod::PublicKey {
                identity_file: PathBuf::from(key),
            },
            None => AuthMethod::Agent,
        },
    };

    let forward_agent = get("connection:ssh", "agentforwarding").is_some_and(parse_xshell_bool);
    let keepalive_enabled = get("connection:keepalive", "keepalive").map(parse_xshell_bool);
    let keepalive_interval_secs = match keepalive_enabled {
        Some(false) => None,
        _ => get("connection:keepalive", "keepaliveinterval")
            .and_then(|v| v.parse::<u32>().ok())
            .filter(|&secs| secs > 0),
    };

    let mut port_forwards = Vec::new();
    let declared_count = get("connection:ssh:tunneling", "count")
        .and_then(|c| c.parse::<usize>().ok())
        .unwrap_or(0);
    let mut forwarding_indices: Vec<usize> = (0..declared_count).collect();
    for (sec, key) in props.keys() {
        if sec == "connection:ssh:tunneling"
            && let Some(suffix) = key.strip_prefix("forwarding_")
            && let Ok(idx) = suffix.parse::<usize>()
            && !forwarding_indices.contains(&idx)
        {
            forwarding_indices.push(idx);
        }
    }
    forwarding_indices.sort_unstable();

    for idx in forwarding_indices {
        let key = format!("forwarding_{idx}");
        if let Some(raw_rule) = get("connection:ssh:tunneling", &key)
            && !raw_rule.trim().is_empty()
        {
            match parse_xshell_tunnel_rule(raw_rule) {
                Ok(rule) => port_forwards.push(rule),
                Err(msg) => warnings.push(format!("Xshell session '{session_name}': {msg}")),
            }
        }
    }

    let profile = SessionProfile {
        id: new_session_id(),
        name: session_name.to_owned(),
        protocol,
        folder: normalize_folder_segments(folder),
        tags: vec!["xshell".to_owned()],
        tab_color: None,
        host: if host.is_empty() {
            "default-shell".to_owned()
        } else {
            host
        },
        port,
        username,
        auth,
        jump_hosts: Vec::new(),
        port_forwards,
        forward_agent,
        keepalive_interval_secs,
        serial: None,
        telnet: None,
        expect_rules: Vec::new(),
    };

    Ok(XshellParseResult {
        session: Some(profile),
        warnings,
    })
}

fn parse_xshell_bool(raw: &str) -> bool {
    matches!(
        raw.trim().to_ascii_lowercase().as_str(),
        "1" | "true" | "yes" | "on"
    )
}

fn parse_xshell_tunnel_rule(raw: &str) -> Result<PortForwardRule, String> {
    let parts: Vec<&str> = raw.split(',').map(str::trim).collect();
    if parts.len() < 3 {
        return Err(format!("malformed tunneling rule '{raw}'"));
    }

    let kind_lower = parts[0].to_ascii_lowercase();
    match kind_lower.as_str() {
        "socks" | "socks4/5" | "socks5" | "dynamic" | "2" => {
            let (bind_address, bind_port) = if parts.len() >= 4 && !parts[2].is_empty() {
                if let Ok(port) = parts[2].parse::<u16>() {
                    let addr = if parts[1].is_empty() {
                        "127.0.0.1".to_owned()
                    } else {
                        parts[1].to_owned()
                    };
                    (addr, port)
                } else {
                    parse_bind_with_fallback(parts[1])?
                }
            } else if let Ok(port) = parts[2].parse::<u16>() {
                let addr = if parts[1].is_empty() {
                    "127.0.0.1".to_owned()
                } else {
                    parts[1].to_owned()
                };
                (addr, port)
            } else {
                parse_bind_with_fallback(parts[1])?
            };
            Ok(PortForwardRule::Dynamic {
                bind_address,
                bind_port,
            })
        }
        "local" | "outgoing" | "0" | "remote" | "incoming" | "1" => {
            let is_remote = matches!(kind_lower.as_str(), "remote" | "incoming" | "1");
            let (bind_address, bind_port, target_host, target_port) = if parts.len() >= 5 {
                let addr = if parts[1].is_empty() {
                    "127.0.0.1".to_owned()
                } else {
                    parts[1].to_owned()
                };
                let bport = parts[2]
                    .parse::<u16>()
                    .map_err(|_| format!("invalid bind port in '{raw}'"))?;
                let thost = if parts[3].is_empty() {
                    "127.0.0.1".to_owned()
                } else {
                    parts[3].to_owned()
                };
                let tport = parts[4]
                    .parse::<u16>()
                    .map_err(|_| format!("invalid target port in '{raw}'"))?;
                (addr, bport, thost, tport)
            } else if parts.len() == 4 {
                let bport = parts[1]
                    .parse::<u16>()
                    .map_err(|_| format!("invalid bind port in '{raw}'"))?;
                let thost = if parts[2].is_empty() {
                    "127.0.0.1".to_owned()
                } else {
                    parts[2].to_owned()
                };
                let tport = parts[3]
                    .parse::<u16>()
                    .map_err(|_| format!("invalid target port in '{raw}'"))?;
                ("127.0.0.1".to_owned(), bport, thost, tport)
            } else {
                return Err(format!("malformed tunnel rule '{raw}'"));
            };

            if is_remote {
                Ok(PortForwardRule::Remote {
                    bind_address,
                    bind_port,
                    target_host,
                    target_port,
                })
            } else {
                Ok(PortForwardRule::Local {
                    bind_address,
                    bind_port,
                    target_host,
                    target_port,
                })
            }
        }
        other => Err(format!("unsupported tunnel type '{other}' in '{raw}'")),
    }
}

fn parse_bind_with_fallback(raw: &str) -> Result<(String, u16), String> {
    let port = raw
        .trim()
        .parse::<u16>()
        .map_err(|_| format!("invalid SOCKS port in '{raw}'"))?;
    Ok(("127.0.0.1".to_owned(), port))
}

fn session_name_from_xsh_path(path: &Path) -> String {
    path.file_stem()
        .and_then(|s| s.to_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Xshell Session")
        .to_owned()
}

fn collect_xsh_files_sorted(
    root: &Path,
    current_dir: &Path,
    out: &mut Vec<PathBuf>,
) -> VaultResult<()> {
    let mut entries: Vec<_> = std::fs::read_dir(current_dir)
        .map_err(|err| {
            VaultError::Import(format!("failed to scan '{}': {err}", current_dir.display()))
        })?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|err| VaultError::Import(format!("failed to read directory entry: {err}")))?;

    entries.sort_by_key(|a| a.file_name().to_string_lossy().to_ascii_lowercase());

    for entry in entries {
        let path = entry.path();
        if path.is_dir() {
            collect_xsh_files_sorted(root, &path, out)?;
        } else if path
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("xsh"))
        {
            out.push(path);
        }
    }
    let _ = root;
    Ok(())
}

impl VaultStore {
    /// Import a single Xshell `.xsh` session file into `target_folder` (defaults to `"Xshell"`).
    pub fn import_xshell_file(
        &self,
        path: impl AsRef<Path>,
        target_folder: Option<&str>,
    ) -> VaultResult<ImportReport> {
        let path = path.as_ref();
        let bytes = std::fs::read(path)
            .map_err(|err| VaultError::Import(format!("failed to read .xsh file: {err}")))?;
        let folder_segs =
            normalize_folder_segments(&parse_folder_path(target_folder.unwrap_or("Xshell")));
        let name = session_name_from_xsh_path(path);
        let parsed = parse_xshell_xsh(&bytes, &name, &folder_segs)?;

        let imported_sessions: Vec<SessionProfile> = parsed.session.into_iter().collect();
        self.persist_imported_sessions(&imported_sessions)?;

        Ok(ImportReport {
            imported_sessions,
            skipped_patterns: Vec::new(),
            warnings: parsed.warnings,
        })
    }

    /// Recursively scan `dir` for `.xsh` files, preserving nested subfolders under `target_folder`.
    pub fn import_xshell_dir(
        &self,
        dir: impl AsRef<Path>,
        target_folder: Option<&str>,
    ) -> VaultResult<ImportReport> {
        let dir = dir.as_ref();
        let base_segs =
            normalize_folder_segments(&parse_folder_path(target_folder.unwrap_or("Xshell")));

        let mut xsh_files = Vec::new();
        collect_xsh_files_sorted(dir, dir, &mut xsh_files)?;

        let mut imported_sessions = Vec::new();
        let mut warnings = Vec::new();

        for file_path in xsh_files {
            let mut folder_segs = base_segs.clone();
            if let Ok(rel_parent) = file_path.parent().unwrap_or(dir).strip_prefix(dir) {
                for component in rel_parent.components() {
                    if let std::path::Component::Normal(seg) = component
                        && let Some(s) = seg.to_str()
                    {
                        folder_segs.extend(parse_folder_path(s));
                    }
                }
            }

            let bytes = match std::fs::read(&file_path) {
                Ok(b) => b,
                Err(err) => {
                    warnings.push(format!("failed to read '{}': {err}", file_path.display()));
                    continue;
                }
            };
            let name = session_name_from_xsh_path(&file_path);
            match parse_xshell_xsh(&bytes, &name, &folder_segs) {
                Ok(parsed) => {
                    warnings.extend(parsed.warnings);
                    if let Some(session) = parsed.session {
                        imported_sessions.push(session);
                    }
                }
                Err(err) => warnings.push(format!("{}: {err}", file_path.display())),
            }
        }

        self.persist_imported_sessions(&imported_sessions)?;

        Ok(ImportReport {
            imported_sessions,
            skipped_patterns: Vec::new(),
            warnings,
        })
    }
}

#[cfg(test)]
mod tests {
    use tempfile::tempdir;

    use super::*;
    use crate::KdfParams;

    const LEAKED_SECRET: &str = "xshell-super-secret-plaintext-123";

    fn sample_xsh_utf8() -> String {
        format!(
            r#"[CONNECTION]
Host=prod-db.internal
Port=2202
Protocol=SSH

[CONNECTION:AUTHENTICATION]
UserName=dba
Method=Public Key
UserKey=id_rsa_prod
Password={LEAKED_SECRET}

[CONNECTION:SSH]
AgentForwarding=1

[CONNECTION:KEEPALIVE]
KeepAlive=1
KeepAliveInterval=45

[CONNECTION:SSH:TUNNELING]
Count=3
Forwarding_0=Local,127.0.0.1,15432,127.0.0.1,5432
Forwarding_1=Remote,0.0.0.0,9090,localhost,8080
Forwarding_2=SOCKS,127.0.0.1,1080
"#
        )
    }

    fn encode_utf16le_with_bom(text: &str) -> Vec<u8> {
        let mut out = vec![0xFF, 0xFE];
        for unit in text.replace('\n', "\r\n").encode_utf16() {
            out.extend_from_slice(&unit.to_le_bytes());
        }
        out
    }

    #[test]
    fn parses_utf8_and_utf16le_xshell_with_tunnels_and_password_hygiene() {
        let xsh_text = sample_xsh_utf8();
        for bytes in [
            xsh_text.as_bytes().to_vec(),
            encode_utf16le_with_bom(&xsh_text),
        ] {
            let folder = vec!["Xshell".to_owned(), "Prod".to_owned()];
            let res = parse_xshell_xsh(&bytes, "ProdDB", &folder).expect("parse xsh");
            let session = res.session.expect("session parsed");

            assert_eq!(session.name, "ProdDB");
            assert_eq!(session.folder, folder);
            assert_eq!(session.protocol, ProtocolKind::Ssh);
            assert_eq!(session.host, "prod-db.internal");
            assert_eq!(session.port, 2202);
            assert_eq!(session.username.as_deref(), Some("dba"));
            assert_eq!(
                session.auth,
                AuthMethod::PublicKey {
                    identity_file: PathBuf::from("id_rsa_prod"),
                }
            );
            assert!(session.forward_agent);
            assert_eq!(session.keepalive_interval_secs, Some(45));
            assert_eq!(
                session.port_forwards,
                vec![
                    PortForwardRule::Local {
                        bind_address: "127.0.0.1".to_owned(),
                        bind_port: 15432,
                        target_host: "127.0.0.1".to_owned(),
                        target_port: 5432,
                    },
                    PortForwardRule::Remote {
                        bind_address: "0.0.0.0".to_owned(),
                        bind_port: 9090,
                        target_host: "localhost".to_owned(),
                        target_port: 8080,
                    },
                    PortForwardRule::Dynamic {
                        bind_address: "127.0.0.1".to_owned(),
                        bind_port: 1080,
                    },
                ]
            );

            // Ensure password was flagged cleanly and NEVER leaked into JSON or warnings
            assert_eq!(res.warnings.len(), 1);
            assert!(res.warnings[0].contains("saved password skipped"));
            assert!(!res.warnings[0].contains(LEAKED_SECRET));
            let serialized = serde_json::to_string(&session).expect("serialize");
            assert!(!serialized.contains(LEAKED_SECRET));
        }
    }

    #[test]
    fn recursive_xshell_dir_import_mirrors_nested_folders_in_session_tree() {
        let dir = tempdir().expect("tempdir");
        let xsh_root = dir.path().join("xshell_sessions");
        std::fs::create_dir_all(xsh_root.join("EU/Database")).expect("mkdirs");
        std::fs::create_dir_all(xsh_root.join("US")).expect("mkdirs");

        std::fs::write(
            xsh_root.join("jump.xsh"),
            "[CONNECTION]\nHost=jump.example.com\nProtocol=SSH\n",
        )
        .expect("write root xsh");
        std::fs::write(
            xsh_root.join("EU/Database/pg.xsh"),
            encode_utf16le_with_bom(&sample_xsh_utf8()),
        )
        .expect("write nested xsh");
        std::fs::write(
            xsh_root.join("US/serial_console.xsh"),
            "[CONNECTION]\nHost=COM1\nProtocol=SERIAL\n",
        )
        .expect("write serial xsh");

        let db_path = dir.path().join("vault.redb");
        let store =
            VaultStore::open_with_kdf(&db_path, KdfParams::for_testing()).expect("open store");
        let report = store
            .import_xshell_dir(&xsh_root, Some("Xshell"))
            .expect("import dir");
        assert_eq!(report.imported_sessions.len(), 3);
        assert_eq!(report.warnings.len(), 1); // From pg.xsh saved password

        let tree = store.build_session_tree().expect("session tree");
        let xshell_folder = tree
            .folders
            .iter()
            .find(|f| f.name == "Xshell")
            .expect("Xshell folder");
        assert_eq!(xshell_folder.sessions.len(), 1);
        assert_eq!(xshell_folder.sessions[0].name, "jump");

        let eu = xshell_folder
            .folders
            .iter()
            .find(|f| f.name == "EU")
            .expect("EU subfolder");
        let eu_db = eu
            .folders
            .iter()
            .find(|f| f.name == "Database")
            .expect("Database subfolder");
        assert_eq!(eu_db.sessions[0].name, "pg");
        assert_eq!(eu_db.sessions[0].folder, vec!["Xshell", "EU", "Database"]);
    }
}
