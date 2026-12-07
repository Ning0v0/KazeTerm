//! Fault-tolerant pure-Rust PuTTY `.reg` exporter parser and [`VaultStore`] importer.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use core_types::{
    AuthMethod, PortForwardRule, ProtocolKind, SessionProfile, VaultError, VaultResult,
    new_session_id,
};

use crate::openssh_import::ImportReport;
use crate::sessions::{normalize_folder_segments, parse_folder_path, register_folder_hierarchy};
use crate::store::{VAULT_FOLDERS_TABLE, VAULT_SESSIONS_TABLE, VaultStore};

const PUTTY_SESSIONS_PREFIXES: &[&str] = &[
    r"hkey_current_user\software\simontatham\putty\sessions\",
    r"hkcu\software\simontatham\putty\sessions\",
];

/// Result of parsing a PuTTY `.reg` export without touching the database.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PuttyParseResult {
    pub sessions: Vec<SessionProfile>,
    pub skipped_patterns: Vec<String>,
    pub warnings: Vec<String>,
}

/// Decode UTF-8 (with optional BOM) or UTF-16LE/BE configuration bytes and normalize newlines.
pub(crate) fn decode_config_text(bytes: &[u8]) -> VaultResult<String> {
    if bytes.is_empty() {
        return Ok(String::new());
    }

    let decoded = if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        decode_utf16(rest, true)?
    } else if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        decode_utf16(rest, false)?
    } else if let Some(rest) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        std::str::from_utf8(rest)
            .map(str::to_owned)
            .map_err(|err| VaultError::Import(format!("invalid UTF-8 after BOM: {err}")))?
    } else if looks_like_bomless_utf16le(bytes) {
        decode_utf16(bytes, true)?
    } else {
        std::str::from_utf8(bytes)
            .map(str::to_owned)
            .map_err(|err| VaultError::Import(format!("invalid UTF-8 encoding: {err}")))?
    };

    let without_bom = decoded.strip_prefix('\u{FEFF}').unwrap_or(&decoded);
    Ok(without_bom.replace("\r\n", "\n").replace('\r', "\n"))
}

fn looks_like_bomless_utf16le(bytes: &[u8]) -> bool {
    bytes.len() >= 4
        && bytes.len().is_multiple_of(2)
        && bytes[0] != 0
        && bytes[1] == 0
        && bytes[2] != 0
        && bytes[3] == 0
}

fn decode_utf16(bytes: &[u8], little_endian: bool) -> VaultResult<String> {
    if !bytes.len().is_multiple_of(2) {
        return Err(VaultError::Import(
            "odd byte count in UTF-16 configuration file".to_owned(),
        ));
    }
    let units: Vec<u16> = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|&pair| {
            if little_endian {
                u16::from_le_bytes(pair)
            } else {
                u16::from_be_bytes(pair)
            }
        })
        .collect();
    String::from_utf16(&units)
        .map_err(|err| VaultError::Import(format!("invalid UTF-16 encoding: {err}")))
}

/// Parse a PuTTY `.reg` export (`REGEDIT4` or `Windows Registry Editor Version 5.00`) into [`SessionProfile`]s.
pub fn parse_putty_reg(bytes: &[u8], target_folder: &str) -> VaultResult<PuttyParseResult> {
    let text = decode_config_text(bytes)?;
    let logical_lines = join_reg_continuations(&text);
    let base_folder = normalize_folder_segments(&parse_folder_path(target_folder));

    let mut sessions = Vec::new();
    let mut skipped_patterns = Vec::new();
    let mut warnings = Vec::new();

    let mut current_name: Option<String> = None;
    let mut current_props: HashMap<String, RegValue> = HashMap::new();

    for (idx, raw_line) in logical_lines.into_iter().enumerate() {
        let line_no = idx + 1;
        let line = raw_line.trim();
        if line.is_empty()
            || line.starts_with(';')
            || line.eq_ignore_ascii_case("regedit4")
            || line
                .to_ascii_lowercase()
                .starts_with("windows registry editor")
        {
            continue;
        }

        if line.starts_with('[') && line.ends_with(']') {
            if let Some(name) = current_name.take() {
                finalize_putty_session(
                    name,
                    &current_props,
                    &base_folder,
                    &mut sessions,
                    &mut skipped_patterns,
                    &mut warnings,
                );
            }
            current_props.clear();

            let key_path = &line[1..line.len() - 1];
            let lower = key_path.to_ascii_lowercase();
            let encoded = PUTTY_SESSIONS_PREFIXES.iter().find_map(|prefix| {
                lower
                    .strip_prefix(prefix)
                    .map(|_| &key_path[prefix.len()..])
            });
            if let Some(encoded_name) = encoded
                && !encoded_name.trim().is_empty()
            {
                let decoded_name = percent_decode(encoded_name.trim());
                current_name = Some(decoded_name);
            }
            continue;
        }

        if current_name.is_none() {
            continue;
        }

        if let Some((key, val)) = parse_reg_assignment(line) {
            current_props.insert(key, val);
        } else {
            warnings.push(format!(
                "line {line_no}: unrecognized registry entry inside PuTTY session block"
            ));
        }
    }

    if let Some(name) = current_name.take() {
        finalize_putty_session(
            name,
            &current_props,
            &base_folder,
            &mut sessions,
            &mut skipped_patterns,
            &mut warnings,
        );
    }

    Ok(PuttyParseResult {
        sessions,
        skipped_patterns,
        warnings,
    })
}

#[derive(Debug, Clone)]
enum RegValue {
    Str(String),
    Dword(u32),
}

fn join_reg_continuations(text: &str) -> Vec<String> {
    let mut lines = Vec::new();
    let mut pending: Option<String> = None;

    for raw in text.lines() {
        let current = match pending.take() {
            Some(mut prev) => {
                prev.push_str(raw.trim_start());
                prev
            }
            None => raw.to_owned(),
        };

        let trimmed_end = current.trim_end();
        if let Some(stripped) = trimmed_end.strip_suffix('\\') {
            pending = Some(stripped.to_owned());
        } else {
            lines.push(current);
        }
    }

    if let Some(leftover) = pending {
        lines.push(leftover);
    }
    lines
}

fn parse_reg_assignment(line: &str) -> Option<(String, RegValue)> {
    let trimmed = line.trim();
    if let Some(rest) = trimmed.strip_prefix('@') {
        let val_str = rest.trim_start().strip_prefix('=')?.trim();
        let val = parse_reg_value(val_str)?;
        return Some(("@".to_owned(), val));
    }

    let rest = trimmed.strip_prefix('"')?;
    let (key, after_key) = parse_quoted_reg_string(rest)?;
    let val_str = after_key.trim_start().strip_prefix('=')?.trim();
    let val = parse_reg_value(val_str)?;
    Some((key, val))
}

fn parse_reg_value(raw: &str) -> Option<RegValue> {
    let trimmed = raw.trim();
    if let Some(after_quote) = trimmed.strip_prefix('"') {
        let (val, remainder) = parse_quoted_reg_string(after_quote)?;
        if remainder.trim().is_empty() {
            return Some(RegValue::Str(val));
        }
        return None;
    }

    let lower = trimmed.to_ascii_lowercase();
    if let Some(hex_str) = lower.strip_prefix("dword:") {
        let parsed = u32::from_str_radix(hex_str.trim(), 16).ok()?;
        return Some(RegValue::Dword(parsed));
    }

    None
}

fn parse_quoted_reg_string(after_open_quote: &str) -> Option<(String, &str)> {
    let mut out = String::new();
    let mut chars = after_open_quote.char_indices();
    while let Some((idx, ch)) = chars.next() {
        match ch {
            '"' => {
                let rest = &after_open_quote[idx + ch.len_utf8()..];
                return Some((out, rest));
            }
            '\\' => match chars.next() {
                Some((_, escaped)) => out.push(escaped),
                None => return None,
            },
            other => out.push(other),
        }
    }
    None
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_nibble(bytes[i + 1]), hex_nibble(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn get_str<'a>(props: &'a HashMap<String, RegValue>, key: &str) -> Option<&'a str> {
    match props.get(key) {
        Some(RegValue::Str(s)) => Some(s.as_str()),
        _ => None,
    }
}

fn get_dword(props: &HashMap<String, RegValue>, key: &str) -> Option<u32> {
    match props.get(key) {
        Some(RegValue::Dword(v)) => Some(*v),
        _ => None,
    }
}

fn finalize_putty_session(
    name: String,
    props: &HashMap<String, RegValue>,
    base_folder: &[String],
    sessions: &mut Vec<SessionProfile>,
    skipped_patterns: &mut Vec<String>,
    warnings: &mut Vec<String>,
) {
    if name.eq_ignore_ascii_case("default settings") {
        skipped_patterns.push(name);
        return;
    }

    let raw_proto = get_str(props, "Protocol").unwrap_or("ssh");
    let protocol = match raw_proto.to_ascii_lowercase().as_str() {
        "ssh" | "" => ProtocolKind::Ssh,
        "telnet" => ProtocolKind::Telnet,
        "serial" => ProtocolKind::Serial,
        other => {
            warnings.push(format!(
                "PuTTY session '{name}': unsupported protocol '{other}' skipped"
            ));
            skipped_patterns.push(name);
            return;
        }
    };

    let raw_host = match protocol {
        ProtocolKind::Serial => get_str(props, "SerialLine")
            .filter(|s| !s.trim().is_empty())
            .or_else(|| get_str(props, "HostName"))
            .unwrap_or("")
            .trim(),
        _ => get_str(props, "HostName").unwrap_or("").trim(),
    };

    if raw_host.is_empty() {
        warnings.push(format!(
            "PuTTY session '{name}': missing HostName/SerialLine, skipped"
        ));
        return;
    }

    let (embedded_user, host) = if protocol != ProtocolKind::Serial
        && let Some((u, h)) = raw_host.rsplit_once('@')
    {
        (Some(u.trim()), h.trim())
    } else {
        (None, raw_host)
    };

    let explicit_user = get_str(props, "UserName")
        .map(str::trim)
        .filter(|u| !u.is_empty());
    let username = explicit_user
        .or(embedded_user.filter(|u| !u.is_empty()))
        .map(str::to_owned);

    let port = match protocol {
        ProtocolKind::Serial => 0,
        _ => get_dword(props, "PortNumber")
            .and_then(|p| u16::try_from(p).ok())
            .filter(|&p| p > 0)
            .or_else(|| protocol.default_port())
            .unwrap_or(0),
    };

    let key_path = get_str(props, "PublicKeyFile")
        .map(str::trim)
        .filter(|p| !p.is_empty());
    let auth = match key_path {
        Some(path) => AuthMethod::PublicKey {
            identity_file: PathBuf::from(path),
        },
        None => AuthMethod::Agent,
    };

    let forward_agent = get_dword(props, "AgentFwd").is_some_and(|v| v != 0);
    let keepalive_interval_secs = get_dword(props, "PingIntervalSecs").filter(|&secs| secs > 0);

    let mut port_forwards = Vec::new();
    if let Some(raw_fwds) = get_str(props, "PortForwardings") {
        for spec in raw_fwds.split(',').map(str::trim).filter(|s| !s.is_empty()) {
            match parse_putty_port_forwarding(spec) {
                Ok(rule) => port_forwards.push(rule),
                Err(msg) => warnings.push(format!("PuTTY session '{name}': {msg}")),
            }
        }
    }

    sessions.push(SessionProfile {
        id: new_session_id(),
        name,
        protocol,
        folder: base_folder.to_vec(),
        tags: vec!["putty".to_owned()],
        tab_color: None,
        host: host.to_owned(),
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
    });
}

fn parse_putty_port_forwarding(spec: &str) -> Result<PortForwardRule, String> {
    let mut chars = spec.chars();
    let first = chars
        .next()
        .ok_or_else(|| "empty port forwarding spec".to_owned())?;

    let (kind_char, rest) = if matches!(first, '4' | '6') {
        let next = chars
            .next()
            .ok_or_else(|| format!("invalid port forwarding spec '{spec}'"))?;
        let offset = first.len_utf8() + next.len_utf8();
        (next.to_ascii_uppercase(), &spec[offset..])
    } else {
        (first.to_ascii_uppercase(), &spec[first.len_utf8()..])
    };

    match kind_char {
        'D' => {
            let (bind_address, bind_port) = split_bind_host_port(rest)?;
            Ok(PortForwardRule::Dynamic {
                bind_address,
                bind_port,
            })
        }
        'L' | 'R' => {
            let (src, dst) = rest
                .split_once('=')
                .ok_or_else(|| format!("malformed tunnel rule '{spec}'"))?;
            let (bind_address, bind_port) = split_bind_host_port(src)?;
            let (target_host, target_port) = split_target_host_port(dst)?;
            if kind_char == 'L' {
                Ok(PortForwardRule::Local {
                    bind_address,
                    bind_port,
                    target_host,
                    target_port,
                })
            } else {
                Ok(PortForwardRule::Remote {
                    bind_address,
                    bind_port,
                    target_host,
                    target_port,
                })
            }
        }
        other => Err(format!(
            "unsupported forwarding prefix '{other}' in '{spec}'"
        )),
    }
}

fn split_bind_host_port(raw: &str) -> Result<(String, u16), String> {
    let trimmed = raw.trim();
    if let Ok(port) = trimmed.parse::<u16>()
        && port > 0
    {
        return Ok(("127.0.0.1".to_owned(), port));
    }
    split_target_host_port(trimmed)
}

fn split_target_host_port(raw: &str) -> Result<(String, u16), String> {
    let trimmed = raw.trim();
    if let Some(rest) = trimmed.strip_prefix('[')
        && let Some((host, after)) = rest.split_once(']')
        && let Some(port_str) = after.strip_prefix(':')
    {
        let port = port_str
            .parse::<u16>()
            .map_err(|_| format!("invalid port in '{raw}'"))?;
        return Ok((host.to_owned(), port));
    }

    let (host, port_str) = trimmed
        .rsplit_once(':')
        .ok_or_else(|| format!("expected host:port in '{raw}'"))?;
    let host = if host.trim().is_empty() {
        "127.0.0.1".to_owned()
    } else {
        host.trim().to_owned()
    };
    let port = port_str
        .trim()
        .parse::<u16>()
        .map_err(|_| format!("invalid port in '{raw}'"))?;
    Ok((host, port))
}

impl VaultStore {
    /// Parse and persist PuTTY `.reg` bytes into `VAULT_SESSIONS_TABLE` & `VAULT_FOLDERS_TABLE`.
    pub fn import_putty_reg(
        &self,
        bytes: &[u8],
        target_folder: Option<&str>,
    ) -> VaultResult<ImportReport> {
        let folder = target_folder.unwrap_or("PuTTY");
        let parsed = parse_putty_reg(bytes, folder)?;
        let report = ImportReport {
            imported_sessions: parsed.sessions,
            skipped_patterns: parsed.skipped_patterns,
            warnings: parsed.warnings,
        };

        self.persist_imported_sessions(&report.imported_sessions)?;
        Ok(report)
    }

    /// Read a PuTTY `.reg` export file from disk and import its sessions into [`VaultStore`].
    pub fn import_putty_reg_file(
        &self,
        path: impl AsRef<Path>,
        target_folder: Option<&str>,
    ) -> VaultResult<ImportReport> {
        let bytes = std::fs::read(path.as_ref())
            .map_err(|err| VaultError::Import(format!("failed to read .reg file: {err}")))?;
        self.import_putty_reg(&bytes, target_folder)
    }

    pub(crate) fn persist_imported_sessions(
        &self,
        sessions_to_save: &[SessionProfile],
    ) -> VaultResult<()> {
        if sessions_to_save.is_empty() {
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
            let mut sessions = write_txn
                .open_table(VAULT_SESSIONS_TABLE)
                .map_err(|err| VaultError::Storage(err.to_string()))?;

            for profile in sessions_to_save {
                let mut normalized = profile.clone();
                normalized.folder = normalize_folder_segments(&profile.folder);
                register_folder_hierarchy(&mut folders, &normalized.folder)?;
                let encoded = serde_json::to_vec(&normalized)
                    .map_err(|err| VaultError::Storage(err.to_string()))?;
                sessions
                    .insert(normalized.id.as_bytes(), encoded.as_slice())
                    .map_err(|err| VaultError::Storage(err.to_string()))?;
            }
        }
        write_txn
            .commit()
            .map_err(|err| VaultError::Storage(err.to_string()))?;

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use tempfile::tempdir;

    use super::*;
    use crate::KdfParams;

    const SAMPLE_REG: &str = r#"Windows Registry Editor Version 5.00

[HKEY_CURRENT_USER\Software\SimonTatham\PuTTY\Sessions\Default%20Settings]
"HostName"=""
"PortNumber"=dword:00000016
"Protocol"="ssh"

[HKEY_CURRENT_USER\Software\SimonTatham\PuTTY\Sessions\Prod%20API%20Box]
"HostName"="deploy@10.20.30.40"
"PortNumber"=dword:000008ae
"Protocol"="ssh"
"PublicKeyFile"="C:\\Users\\alice\\.ssh\\id_ed25519.ppk"
"AgentFwd"=dword:00000001
"PingIntervalSecs"=dword:0000001e
"PortForwardings"="L8080=127.0.0.1:80,R9000=localhost:9000,4D1080"

[HKEY_CURRENT_USER\Software\SimonTatham\PuTTY\Sessions\Legacy%20Switch]
"HostName"="switch.corp.local"
"UserName"="netadmin"
"PortNumber"=dword:00000017
"Protocol"="telnet"

[HKEY_CURRENT_USER\Software\SimonTatham\PuTTY\Sessions\COM3%20Debug]
"SerialLine"="COM3"
"Protocol"="serial"
"#;

    fn encode_utf16le_with_bom(text: &str) -> Vec<u8> {
        let mut out = vec![0xFF, 0xFE];
        for unit in text.replace('\n', "\r\n").encode_utf16() {
            out.extend_from_slice(&unit.to_le_bytes());
        }
        out
    }

    #[test]
    fn parses_utf8_and_utf16le_putty_reg_with_decoding_forwards_and_default_skip() {
        for bytes in [
            SAMPLE_REG.as_bytes().to_vec(),
            encode_utf16le_with_bom(SAMPLE_REG),
        ] {
            let res = parse_putty_reg(&bytes, "PuTTY/Imported").expect("parse reg");
            assert_eq!(res.skipped_patterns, vec!["Default Settings".to_owned()]);
            assert_eq!(res.sessions.len(), 3);

            let prod = &res.sessions[0];
            assert_eq!(prod.name, "Prod API Box");
            assert_eq!(prod.folder, vec!["PuTTY", "Imported"]);
            assert_eq!(prod.protocol, ProtocolKind::Ssh);
            assert_eq!(prod.host, "10.20.30.40");
            assert_eq!(prod.username.as_deref(), Some("deploy"));
            assert_eq!(prod.port, 2222); // 0x08ae
            assert!(prod.forward_agent);
            assert_eq!(prod.keepalive_interval_secs, Some(30));
            assert_eq!(
                prod.auth,
                AuthMethod::PublicKey {
                    identity_file: PathBuf::from(r"C:\Users\alice\.ssh\id_ed25519.ppk"),
                }
            );
            assert_eq!(
                prod.port_forwards,
                vec![
                    PortForwardRule::Local {
                        bind_address: "127.0.0.1".to_owned(),
                        bind_port: 8080,
                        target_host: "127.0.0.1".to_owned(),
                        target_port: 80,
                    },
                    PortForwardRule::Remote {
                        bind_address: "127.0.0.1".to_owned(),
                        bind_port: 9000,
                        target_host: "localhost".to_owned(),
                        target_port: 9000,
                    },
                    PortForwardRule::Dynamic {
                        bind_address: "127.0.0.1".to_owned(),
                        bind_port: 1080,
                    },
                ]
            );

            let telnet = &res.sessions[1];
            assert_eq!(telnet.name, "Legacy Switch");
            assert_eq!(telnet.protocol, ProtocolKind::Telnet);
            assert_eq!(telnet.port, 23);
            assert_eq!(telnet.username.as_deref(), Some("netadmin"));

            let serial = &res.sessions[2];
            assert_eq!(serial.name, "COM3 Debug");
            assert_eq!(serial.protocol, ProtocolKind::Serial);
            assert_eq!(serial.host, "COM3");
            assert_eq!(serial.port, 0);
        }
    }

    #[test]
    fn vault_store_imports_and_persists_putty_reg_file() {
        let dir = tempdir().expect("tempdir");
        let reg_path = dir.path().join("sessions.reg");
        std::fs::write(&reg_path, encode_utf16le_with_bom(SAMPLE_REG)).expect("write reg");

        let db_path = dir.path().join("vault.redb");
        let store =
            VaultStore::open_with_kdf(&db_path, KdfParams::for_testing()).expect("open store");
        let report = store
            .import_putty_reg_file(&reg_path, None)
            .expect("import putty file");
        assert_eq!(report.imported_sessions.len(), 3);
        drop(store);

        let reopened =
            VaultStore::open_with_kdf(&db_path, KdfParams::for_testing()).expect("reopen store");
        let listed = reopened.list_sessions().expect("list sessions");
        assert_eq!(listed.len(), 3);
        assert!(listed.iter().all(|s| s.folder == vec!["PuTTY"]));
    }
}
