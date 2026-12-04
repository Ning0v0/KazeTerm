//! Fault-tolerant pure-Rust OpenSSH `~/.ssh/config` parser and [`VaultStore`] importer.

use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
};

use core_types::{
    AuthMethod, PortForwardRule, ProtocolKind, SessionId, SessionProfile, VaultError, VaultResult,
    new_session_id,
};

use crate::{
    sessions::{normalize_folder_segments, parse_folder_path, register_folder_hierarchy},
    store::{VAULT_FOLDERS_TABLE, VAULT_SESSIONS_TABLE, VaultStore},
};

/// Result of parsing an OpenSSH config string without touching the database.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenSshParseResult {
    pub sessions: Vec<SessionProfile>,
    pub skipped_patterns: Vec<String>,
    pub warnings: Vec<String>,
    pub(crate) unresolved_jumps: Vec<(SessionId, Vec<String>)>,
}

/// Summary returned after persisting imported OpenSSH sessions into [`VaultStore`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportReport {
    pub imported_sessions: Vec<SessionProfile>,
    pub skipped_patterns: Vec<String>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone)]
struct HostPattern {
    negated: bool,
    glob: String,
}

#[derive(Debug, Clone)]
struct HostBlock {
    patterns: Vec<HostPattern>,
    directives: Vec<(usize, String, Vec<String>)>,
}

/// Parse an OpenSSH configuration text into [`SessionProfile`]s using OpenSSH's
/// "first match wins" rule across matching `Host` blocks.
pub fn parse_openssh_config(input: &str, target_folder: &str) -> OpenSshParseResult {
    let mut blocks: Vec<HostBlock> = vec![HostBlock {
        patterns: vec![HostPattern {
            negated: false,
            glob: "*".to_owned(),
        }],
        directives: Vec::new(),
    }];

    let mut concrete_aliases: Vec<String> = Vec::new();
    let mut seen_aliases: HashSet<String> = HashSet::new();
    let mut skipped_patterns: Vec<String> = Vec::new();
    let mut seen_skipped: HashSet<String> = HashSet::new();
    let mut warnings: Vec<String> = Vec::new();
    let mut in_match_block = false;

    for (idx, raw_line) in input.lines().enumerate() {
        let line_no = idx + 1;
        let tokens = tokenize_ssh_line(raw_line);
        if tokens.is_empty() {
            continue;
        }

        let (keyword, args) = split_keyword_and_args(&tokens);
        let kw_lower = keyword.to_ascii_lowercase();

        if kw_lower == "match" {
            in_match_block = true;
            warnings.push(format!(
                "line {line_no}: `Match` block is not supported and was skipped"
            ));
            continue;
        }

        if kw_lower == "host" {
            in_match_block = false;
            if args.is_empty() {
                warnings.push(format!("line {line_no}: `Host` directive without patterns"));
                continue;
            }

            let mut patterns = Vec::with_capacity(args.len());
            for pat in args {
                if let Some(neg) = pat.strip_prefix('!') {
                    if seen_skipped.insert(pat.clone()) {
                        skipped_patterns.push(pat.clone());
                    }
                    patterns.push(HostPattern {
                        negated: true,
                        glob: neg.to_owned(),
                    });
                } else if pat.contains('*') || pat.contains('?') {
                    if seen_skipped.insert(pat.clone()) {
                        skipped_patterns.push(pat.clone());
                    }
                    patterns.push(HostPattern {
                        negated: false,
                        glob: pat,
                    });
                } else {
                    if seen_aliases.insert(pat.clone()) {
                        concrete_aliases.push(pat.clone());
                    }
                    patterns.push(HostPattern {
                        negated: false,
                        glob: pat,
                    });
                }
            }

            blocks.push(HostBlock {
                patterns,
                directives: Vec::new(),
            });
            continue;
        }

        if in_match_block {
            continue;
        }

        if let Some(current) = blocks.last_mut() {
            current.directives.push((line_no, keyword, args));
        }
    }

    let folder_segments = parse_folder_path(target_folder);
    let mut sessions: Vec<SessionProfile> = Vec::with_capacity(concrete_aliases.len());
    let mut raw_jump_chains: Vec<(SessionId, Vec<String>)> = Vec::new();
    let mut alias_to_id: HashMap<String, SessionId> = HashMap::new();

    for alias in &concrete_aliases {
        let resolved = resolve_alias_from_blocks(alias, &blocks, &mut warnings);
        let mut profile = SessionProfile::new(
            alias.clone(),
            ProtocolKind::Ssh,
            resolved.hostname.unwrap_or_else(|| alias.clone()),
        );
        profile.id = new_session_id();
        profile.folder = folder_segments.clone();
        profile.port = resolved.port.unwrap_or(22);
        profile.username = resolved.user;
        profile.auth = match resolved.identity_file {
            Some(path) => AuthMethod::PublicKey {
                identity_file: path,
            },
            None => AuthMethod::Agent,
        };
        profile.port_forwards = resolved.port_forwards;
        profile.forward_agent = resolved.forward_agent.unwrap_or(false);
        profile.keepalive_interval_secs =
            resolved.keepalive_secs.and_then(|v| (v > 0).then_some(v));

        alias_to_id.insert(alias.clone(), profile.id);
        if let Some(jump_spec) = resolved.proxy_jump {
            let hops: Vec<String> = jump_spec
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(extract_jump_alias)
                .collect();
            if !hops.is_empty() {
                raw_jump_chains.push((profile.id, hops));
            }
        }
        sessions.push(profile);
    }

    let mut session_idx_by_id: HashMap<SessionId, usize> = HashMap::new();
    for (idx, session) in sessions.iter().enumerate() {
        session_idx_by_id.insert(session.id, idx);
    }

    let mut unresolved_jumps: Vec<(SessionId, Vec<String>)> = Vec::new();
    for (session_id, hops) in raw_jump_chains {
        let mut resolved_ids = Vec::new();
        let mut missing = Vec::new();
        for hop in hops {
            if let Some(&hop_id) = alias_to_id.get(&hop) {
                if hop_id != session_id {
                    resolved_ids.push(hop_id);
                }
            } else {
                missing.push(hop);
            }
        }
        if let Some(&idx) = session_idx_by_id.get(&session_id) {
            sessions[idx].jump_hosts = resolved_ids;
        }
        if !missing.is_empty() {
            unresolved_jumps.push((session_id, missing));
        }
    }

    OpenSshParseResult {
        sessions,
        skipped_patterns,
        warnings,
        unresolved_jumps,
    }
}

impl VaultStore {
    /// Parse OpenSSH config text, resolve `ProxyJump` hops across both the config and existing
    /// vault sessions, and atomically persist the imported sessions into [`VaultStore`].
    pub fn import_openssh_config(
        &self,
        input: &str,
        target_folder: Option<&str>,
    ) -> VaultResult<ImportReport> {
        let folder = target_folder.unwrap_or("");
        let mut parsed = parse_openssh_config(input, folder);
        let existing_sessions = self.list_sessions()?;

        let mut existing_by_name: HashMap<String, SessionId> = HashMap::new();
        let mut existing_by_host: HashMap<String, SessionId> = HashMap::new();
        for existing in &existing_sessions {
            existing_by_name
                .entry(existing.name.clone())
                .or_insert(existing.id);
            existing_by_host
                .entry(existing.host.clone())
                .or_insert(existing.id);
        }

        let mut session_idx_by_id: HashMap<SessionId, usize> = HashMap::new();
        for (idx, session) in parsed.sessions.iter().enumerate() {
            session_idx_by_id.insert(session.id, idx);
        }

        for (session_id, missing_hops) in parsed.unresolved_jumps {
            for hop in missing_hops {
                if let Some(&hop_id) = existing_by_name
                    .get(&hop)
                    .or_else(|| existing_by_host.get(&hop))
                {
                    if let Some(&idx) = session_idx_by_id.get(&session_id) {
                        parsed.sessions[idx].jump_hosts.push(hop_id);
                    }
                } else {
                    let host_name = session_idx_by_id
                        .get(&session_id)
                        .map(|&idx| parsed.sessions[idx].name.as_str())
                        .unwrap_or("unknown");
                    parsed.warnings.push(format!(
                        "host '{host_name}': unresolved ProxyJump target '{hop}'"
                    ));
                }
            }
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

            for session in &mut parsed.sessions {
                session.folder = normalize_folder_segments(&session.folder);
                register_folder_hierarchy(&mut folders, &session.folder)?;
                let bytes = serde_json::to_vec(session)
                    .map_err(|err| VaultError::Storage(err.to_string()))?;
                sessions
                    .insert(session.id.as_bytes(), bytes.as_slice())
                    .map_err(|err| VaultError::Storage(err.to_string()))?;
            }
        }
        write_txn
            .commit()
            .map_err(|err| VaultError::Storage(err.to_string()))?;

        Ok(ImportReport {
            imported_sessions: parsed.sessions,
            skipped_patterns: parsed.skipped_patterns,
            warnings: parsed.warnings,
        })
    }

    /// Read an OpenSSH config file from disk and import it into [`VaultStore`].
    pub fn import_openssh_config_file(
        &self,
        path: impl AsRef<Path>,
        target_folder: Option<&str>,
    ) -> VaultResult<ImportReport> {
        let path_ref = path.as_ref();
        let contents = std::fs::read_to_string(path_ref).map_err(|err| {
            VaultError::Import(format!(
                "failed to read OpenSSH config '{}': {err}",
                path_ref.display()
            ))
        })?;
        self.import_openssh_config(&contents, target_folder)
    }
}

#[derive(Default)]
struct ResolvedHost {
    hostname: Option<String>,
    user: Option<String>,
    port: Option<u16>,
    identity_file: Option<PathBuf>,
    proxy_jump: Option<String>,
    proxy_jump_disabled: bool,
    forward_agent: Option<bool>,
    keepalive_secs: Option<u32>,
    port_forwards: Vec<PortForwardRule>,
}

fn resolve_alias_from_blocks(
    alias: &str,
    blocks: &[HostBlock],
    warnings: &mut Vec<String>,
) -> ResolvedHost {
    let mut out = ResolvedHost::default();
    let mut warned_extra_identity = false;

    for block in blocks {
        if !block_matches_alias(&block.patterns, alias) {
            continue;
        }

        for (line_no, kw, args) in &block.directives {
            let first = args.first().map(String::as_str);
            let kw_lower = kw.to_ascii_lowercase();
            match kw_lower.as_str() {
                "hostname" => {
                    if out.hostname.is_none()
                        && let Some(val) = first.filter(|s| !s.is_empty())
                    {
                        out.hostname = Some(val.to_owned());
                    }
                }
                "user" => {
                    if out.user.is_none()
                        && let Some(val) = first.filter(|s| !s.is_empty())
                    {
                        out.user = Some(val.to_owned());
                    }
                }
                "port" => {
                    if out.port.is_none()
                        && let Some(val) = first
                    {
                        match val.parse::<u16>() {
                            Ok(p) if p > 0 => out.port = Some(p),
                            _ => warnings.push(format!(
                                "line {line_no}: invalid Port '{val}' for host '{alias}'"
                            )),
                        }
                    }
                }
                "identityfile" => {
                    if let Some(val) =
                        first.filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("none"))
                    {
                        let expanded = expand_tilde(val);
                        if out.identity_file.is_none() {
                            out.identity_file = Some(expanded);
                        } else if !warned_extra_identity
                            && out.identity_file.as_ref() != Some(&expanded)
                        {
                            warned_extra_identity = true;
                            warnings.push(format!(
                                "host '{alias}': multiple IdentityFile directives found; keeping '{}'",
                                out.identity_file
                                    .as_ref()
                                    .map(|p| p.display().to_string())
                                    .unwrap_or_default()
                            ));
                        }
                    }
                }
                "proxyjump" => {
                    if !out.proxy_jump_disabled
                        && out.proxy_jump.is_none()
                        && let Some(val) = first.filter(|s| !s.is_empty())
                    {
                        if val.eq_ignore_ascii_case("none") {
                            out.proxy_jump_disabled = true;
                        } else {
                            out.proxy_jump = Some(val.to_owned());
                        }
                    }
                }
                "forwardagent" => {
                    if out.forward_agent.is_none()
                        && let Some(val) = first
                    {
                        match parse_ssh_bool(val) {
                            Some(b) => out.forward_agent = Some(b),
                            None => warnings.push(format!(
                                "line {line_no}: invalid ForwardAgent '{val}' for host '{alias}'"
                            )),
                        }
                    }
                }
                "serveraliveinterval" => {
                    if out.keepalive_secs.is_none()
                        && let Some(val) = first
                    {
                        match val.parse::<u32>() {
                            Ok(secs) => out.keepalive_secs = Some(secs),
                            Err(_) => warnings.push(format!(
                                "line {line_no}: invalid ServerAliveInterval '{val}' for host '{alias}'"
                            )),
                        }
                    }
                }
                "localforward" => match parse_two_arg_forward(args, true) {
                    Ok(rule) => {
                        if !out.port_forwards.contains(&rule) {
                            out.port_forwards.push(rule);
                        }
                    }
                    Err(msg) => warnings.push(format!("line {line_no}: {msg}")),
                },
                "remoteforward" => match parse_two_arg_forward(args, false) {
                    Ok(rule) => {
                        if !out.port_forwards.contains(&rule) {
                            out.port_forwards.push(rule);
                        }
                    }
                    Err(msg) => warnings.push(format!("line {line_no}: {msg}")),
                },
                "dynamicforward" => match parse_dynamic_forward(args) {
                    Ok(rule) => {
                        if !out.port_forwards.contains(&rule) {
                            out.port_forwards.push(rule);
                        }
                    }
                    Err(msg) => warnings.push(format!("line {line_no}: {msg}")),
                },
                // Common benign directives we recognize without emitting noise, vs unknown ones.
                "identitiesonly"
                | "serveralivecountmax"
                | "compression"
                | "stricthostkeychecking"
                | "userknownhostsfile"
                | "addkeystoagent"
                | "usekeychain"
                | "controlmaster"
                | "controlpath"
                | "controlpersist"
                | "connecttimeout" => {}
                _ => {
                    warnings.push(format!(
                        "line {line_no}: unrecognized SSH directive '{kw}' for host '{alias}'"
                    ));
                }
            }
        }
    }

    out
}

fn block_matches_alias(patterns: &[HostPattern], alias: &str) -> bool {
    let mut matched_positive = false;
    for pat in patterns {
        if pat.negated {
            if matches_ssh_pattern(&pat.glob, alias) {
                return false;
            }
        } else if matches_ssh_pattern(&pat.glob, alias) {
            matched_positive = true;
        }
    }
    matched_positive
}

fn matches_ssh_pattern(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let (mut star_pi, mut star_ti) = (None, 0usize);

    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star_pi = Some(pi);
            star_ti = ti;
            pi += 1;
        } else if let Some(sp) = star_pi {
            pi = sp + 1;
            star_ti += 1;
            ti = star_ti;
        } else {
            return false;
        }
    }

    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }

    pi == p.len()
}

fn tokenize_ssh_line(line: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut in_quotes = false;
    let mut has_token = false;

    for ch in line.chars() {
        if ch == '"' {
            in_quotes = !in_quotes;
            has_token = true;
            continue;
        }
        if !in_quotes {
            if ch == '#' {
                break;
            }
            if ch.is_whitespace() {
                if has_token || !current.is_empty() {
                    tokens.push(std::mem::take(&mut current));
                    has_token = false;
                }
                continue;
            }
        }
        current.push(ch);
        has_token = true;
    }

    if has_token || !current.is_empty() {
        tokens.push(current);
    }
    tokens
}

fn split_keyword_and_args(tokens: &[String]) -> (String, Vec<String>) {
    let first = &tokens[0];
    if let Some((kw, rest)) = first.split_once('=') {
        let mut args = Vec::new();
        if !rest.is_empty() {
            args.push(rest.to_owned());
        }
        args.extend(tokens[1..].iter().cloned());
        return (kw.to_owned(), args);
    }

    let mut args: Vec<String> = Vec::new();
    for (idx, tok) in tokens[1..].iter().enumerate() {
        if idx == 0 && tok == "=" {
            continue;
        }
        if idx == 0
            && let Some(stripped) = tok.strip_prefix('=')
            && !stripped.is_empty()
        {
            args.push(stripped.to_owned());
            continue;
        }
        args.push(tok.clone());
    }
    (first.clone(), args)
}

fn expand_tilde(raw: &str) -> PathBuf {
    if raw == "~"
        && let Some(home) = home_dir()
    {
        return home;
    }
    if let Some(rest) = raw.strip_prefix("~/").or_else(|| raw.strip_prefix("~\\"))
        && let Some(home) = home_dir()
    {
        return home.join(rest);
    }
    PathBuf::from(raw)
}

fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
}

fn parse_ssh_bool(val: &str) -> Option<bool> {
    match val.to_ascii_lowercase().as_str() {
        "yes" | "true" | "1" => Some(true),
        "no" | "false" | "0" => Some(false),
        _ => None,
    }
}

fn extract_jump_alias(raw: &str) -> String {
    let no_user = raw.rsplit_once('@').map_or(raw, |(_, host)| host);
    if let Some(rest) = no_user.strip_prefix('[')
        && let Some((host, _)) = rest.split_once(']')
    {
        return host.to_owned();
    }
    match no_user.rsplit_once(':') {
        Some((host, port)) if !host.contains(':') && port.parse::<u16>().is_ok() => host.to_owned(),
        _ => no_user.to_owned(),
    }
}

fn parse_bind_endpoint(spec: &str) -> Result<(String, u16), String> {
    if let Ok(port) = spec.parse::<u16>() {
        return Ok(("127.0.0.1".to_owned(), port));
    }
    if let Some(rest) = spec.strip_prefix('[')
        && let Some((addr, port_part)) = rest.split_once("]:")
    {
        let port = port_part
            .parse::<u16>()
            .map_err(|_| format!("invalid bind port in '{spec}'"))?;
        return Ok((normalize_bind_addr(addr), port));
    }
    let (addr, port_str) = spec
        .rsplit_once(':')
        .ok_or_else(|| format!("invalid bind specification '{spec}'"))?;
    let port = port_str
        .parse::<u16>()
        .map_err(|_| format!("invalid bind port in '{spec}'"))?;
    Ok((normalize_bind_addr(addr), port))
}

fn parse_target_endpoint(spec: &str) -> Result<(String, u16), String> {
    if let Some(rest) = spec.strip_prefix('[')
        && let Some((host, port_part)) = rest.split_once("]:")
    {
        let port = port_part
            .parse::<u16>()
            .map_err(|_| format!("invalid target port in '{spec}'"))?;
        return Ok((host.to_owned(), port));
    }
    let (host, port_str) = spec
        .rsplit_once(':')
        .ok_or_else(|| format!("invalid target specification '{spec}'"))?;
    let port = port_str
        .parse::<u16>()
        .map_err(|_| format!("invalid target port in '{spec}'"))?;
    Ok((host.to_owned(), port))
}

fn normalize_bind_addr(addr: &str) -> String {
    if addr.is_empty() || addr == "*" {
        "0.0.0.0".to_owned()
    } else {
        addr.to_owned()
    }
}

fn parse_two_arg_forward(args: &[String], is_local: bool) -> Result<PortForwardRule, String> {
    if args.len() < 2 {
        return Err("port forward requires bind and target arguments".to_owned());
    }
    let (bind_address, bind_port) = parse_bind_endpoint(&args[0])?;
    let (target_host, target_port) = parse_target_endpoint(&args[1])?;
    Ok(if is_local {
        PortForwardRule::Local {
            bind_address,
            bind_port,
            target_host,
            target_port,
        }
    } else {
        PortForwardRule::Remote {
            bind_address,
            bind_port,
            target_host,
            target_port,
        }
    })
}

fn parse_dynamic_forward(args: &[String]) -> Result<PortForwardRule, String> {
    let spec = args
        .first()
        .ok_or_else(|| "DynamicForward requires a bind port".to_owned())?;
    let (bind_address, bind_port) = parse_bind_endpoint(spec)?;
    Ok(PortForwardRule::Dynamic {
        bind_address,
        bind_port,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::KdfParams;

    #[test]
    fn parses_comments_kv_syntax_wildcards_first_match_wins_and_forwards() {
        let cfg = r#"
# Global fallback defaults
Host *
    User=fallback_user
    ServerAliveInterval 60
    ForwardAgent no

Host *.prod.internal
    User=prod_user
    Port=2222
    IdentityFile "~/.ssh/id_prod"
    ServerAliveInterval 30
    UnknownVendorDirective yes

Host app-01.prod.internal
    HostName 10.20.30.40
    # First match wins: keeps User=prod_user? No, app-01 appears AFTER *.prod.internal!
    # Wait: in OpenSSH config, earlier matching blocks win, while later blocks act as fallbacks.
    User app_override
    LocalForward 127.0.0.1:5432 localhost:5432
    RemoteForward *:8080 [::1]:3000
    DynamicForward 1080

Host web1 web2
    HostName 192.168.1.50
    Port 2200
    ForwardAgent yes
    IdentityFile ~/.ssh/id_web
    IdentityFile ~/.ssh/id_web_secondary
"#;

        let parsed = parse_openssh_config(cfg, "Imported/Prod");
        assert_eq!(parsed.sessions.len(), 3);
        assert_eq!(parsed.skipped_patterns, vec!["*", "*.prod.internal"]);
        assert!(
            parsed
                .warnings
                .iter()
                .any(|w| w.contains("UnknownVendorDirective"))
        );
        assert!(
            parsed
                .warnings
                .iter()
                .any(|w| w.contains("multiple IdentityFile"))
        );

        let app = parsed
            .sessions
            .iter()
            .find(|s| s.name == "app-01.prod.internal")
            .expect("app-01");
        assert_eq!(app.host, "10.20.30.40");
        // First match wins: `Host *` set User=fallback_user first!
        assert_eq!(app.username.as_deref(), Some("fallback_user"));
        assert_eq!(app.port, 2222);
        assert_eq!(app.keepalive_interval_secs, Some(60));
        assert!(!app.forward_agent);
        assert!(matches!(app.auth, AuthMethod::PublicKey { .. }));
        if let AuthMethod::PublicKey { identity_file } = &app.auth {
            assert!(!identity_file.to_string_lossy().starts_with('~'));
            assert!(identity_file.to_string_lossy().ends_with("id_prod"));
        }
        assert_eq!(
            app.port_forwards,
            vec![
                PortForwardRule::Local {
                    bind_address: "127.0.0.1".to_owned(),
                    bind_port: 5432,
                    target_host: "localhost".to_owned(),
                    target_port: 5432,
                },
                PortForwardRule::Remote {
                    bind_address: "0.0.0.0".to_owned(),
                    bind_port: 8080,
                    target_host: "::1".to_owned(),
                    target_port: 3000,
                },
                PortForwardRule::Dynamic {
                    bind_address: "127.0.0.1".to_owned(),
                    bind_port: 1080,
                },
            ]
        );

        let web1 = parsed
            .sessions
            .iter()
            .find(|s| s.name == "web1")
            .expect("web1");
        let web2 = parsed
            .sessions
            .iter()
            .find(|s| s.name == "web2")
            .expect("web2");
        assert_eq!(web1.host, "192.168.1.50");
        assert_eq!(web2.host, "192.168.1.50");
        assert_ne!(web1.id, web2.id);
        assert_eq!(web1.folder, vec!["Imported", "Prod"]);
    }

    #[test]
    fn first_match_wins_specific_before_wildcard() {
        let cfg = r#"
Host db-primary
    HostName 10.99.0.10
    User postgres
    ForwardAgent yes
    ServerAliveInterval 15

Host *
    User generic
    ForwardAgent no
    ServerAliveInterval 60
"#;
        let parsed = parse_openssh_config(cfg, "");
        assert_eq!(parsed.sessions.len(), 1);
        let db = &parsed.sessions[0];
        assert_eq!(db.username.as_deref(), Some("postgres"));
        assert!(db.forward_agent);
        assert_eq!(db.keepalive_interval_secs, Some(15));
    }

    #[test]
    fn resolves_multi_hop_proxy_jump_in_config_and_existing_vault() {
        let dir = tempfile::tempdir().expect("tempdir");
        let db_path = dir.path().join("vault.redb");
        let store = VaultStore::open_with_kdf(&db_path, KdfParams::for_testing()).expect("open");

        let cfg1 = r#"
Host bastion1
    HostName 1.2.3.4
    User jump1

Host bastion2
    HostName 10.0.0.2
    User jump2
    ProxyJump bastion1

Host target-db
    HostName 10.0.1.50
    User db
    ProxyJump jump1@bastion1:22,bastion2
"#;
        let report1 = store
            .import_openssh_config(cfg1, Some("Infra"))
            .expect("import 1");
        assert!(report1.warnings.is_empty(), "{:?}", report1.warnings);

        let b1 = report1
            .imported_sessions
            .iter()
            .find(|s| s.name == "bastion1")
            .expect("b1");
        let b2 = report1
            .imported_sessions
            .iter()
            .find(|s| s.name == "bastion2")
            .expect("b2");
        let target = report1
            .imported_sessions
            .iter()
            .find(|s| s.name == "target-db")
            .expect("target");

        assert_eq!(b2.jump_hosts, vec![b1.id]);
        assert_eq!(target.jump_hosts, vec![b1.id, b2.id]);

        // Second import referencing existing vault session + unknown jump host.
        let cfg2 = r#"
Host app-node
    HostName 10.0.2.9
    ProxyJump bastion2,missing-hop
"#;
        let report2 = store
            .import_openssh_config(cfg2, Some("Infra/Apps"))
            .expect("import 2");
        assert_eq!(report2.imported_sessions.len(), 1);
        assert_eq!(report2.imported_sessions[0].jump_hosts, vec![b2.id]);
        assert!(report2.warnings.iter().any(|w| w.contains("missing-hop")));
    }

    #[test]
    fn import_openssh_config_file_persists_to_vault() {
        let dir = tempfile::tempdir().expect("tempdir");
        let db_path = dir.path().join("vault.redb");
        let ssh_cfg_path = dir.path().join("ssh_config");
        std::fs::write(
            &ssh_cfg_path,
            "Host work-box\n  HostName work.example.com\n  User alice\n",
        )
        .expect("write ssh config");

        {
            let store =
                VaultStore::open_with_kdf(&db_path, KdfParams::for_testing()).expect("open");
            let report = store
                .import_openssh_config_file(&ssh_cfg_path, Some("Imported/Work"))
                .expect("import file");
            assert_eq!(report.imported_sessions.len(), 1);
        }

        let reopened =
            VaultStore::open_with_kdf(&db_path, KdfParams::for_testing()).expect("reopen");
        let tree = reopened.build_session_tree().expect("tree");
        assert_eq!(tree.folders[0].name, "Imported");
        assert_eq!(tree.folders[0].folders[0].name, "Work");
        assert_eq!(
            tree.folders[0].folders[0].sessions[0].host,
            "work.example.com"
        );
    }
}
