//! Headless-testable session credential & ProxyJump launch plan resolver.

use std::collections::HashSet;
use std::fmt;
use std::path::PathBuf;

use core_types::{
    AuthMethod, ExpectResponse, ExpectRule, PortForwardRule, ProtocolKind, SecretString,
    SerialConfig, SessionId, SessionProfile, TabColor, TelnetConfig, VaultError,
};
use protocol::{JumpHopConfig, ReconnectPolicy, SshConfig};
use vault::{VaultStatus, VaultStore};

use crate::workspace::layout::default_config_dir;

/// Return the default on-disk path for KazeTerm's encrypted `vault.redb` database.
pub fn default_vault_path() -> PathBuf {
    default_config_dir().join("vault.redb")
}

/// Resolve the host user's default OpenSSH configuration path (`~/.ssh/config`).
pub fn default_openssh_config_path() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .filter(|val| !val.is_empty())?;
    Some(PathBuf::from(home).join(".ssh").join("config"))
}

/// Errors returned while resolving a saved [`SessionProfile`] into a launch plan.
#[derive(Debug)]
pub enum LaunchError {
    Vault(VaultError),
    VaultLocked,
    SessionNotFound(SessionId),
    MissingJumpHost(SessionId),
    JumpCycle(SessionId),
    UnsupportedProtocol(ProtocolKind),
    InvalidConfig(String),
}

impl fmt::Display for LaunchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Vault(err) => write!(f, "vault error: {err}"),
            Self::VaultLocked => {
                f.write_str("Vault is locked; unlock the vault to access stored credentials")
            }
            Self::SessionNotFound(id) => write!(f, "session profile not found: {id}"),
            Self::MissingJumpHost(id) => write!(f, "referenced ProxyJump host not found: {id}"),
            Self::JumpCycle(id) => write!(f, "cycle detected in ProxyJump chain at session {id}"),
            Self::UnsupportedProtocol(protocol) => {
                write!(f, "unsupported protocol for launch: {protocol:?}")
            }
            Self::InvalidConfig(msg) => write!(f, "invalid session configuration: {msg}"),
        }
    }
}

impl std::error::Error for LaunchError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Vault(err) => Some(err),
            _ => None,
        }
    }
}

impl From<VaultError> for LaunchError {
    fn from(err: VaultError) -> Self {
        match err {
            VaultError::Locked | VaultError::NotInitialized => Self::VaultLocked,
            other => Self::Vault(other),
        }
    }
}

/// Fully resolved SSH connection plan ready to hand to `protocol::SshTransport`.
pub struct SshLaunchPlan {
    pub session_id: SessionId,
    pub title: String,
    pub tab_color: Option<TabColor>,
    pub jump_hops: Vec<JumpHopConfig>,
    pub target: SshConfig,
    pub port_forwards: Vec<PortForwardRule>,
    pub expect_rules: Vec<ExpectRule>,
}

impl fmt::Debug for SshLaunchPlan {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SshLaunchPlan")
            .field("session_id", &self.session_id)
            .field("title", &self.title)
            .field("tab_color", &self.tab_color)
            .field("jump_hops_count", &self.jump_hops.len())
            .field("target", &self.target)
            .field("port_forwards_count", &self.port_forwards.len())
            .field("expect_rules_count", &self.expect_rules.len())
            .finish()
    }
}

/// Fully resolved Serial connection plan ready to hand to `protocol::SerialTransport`.
#[derive(Debug, Clone)]
pub struct SerialLaunchPlan {
    pub session_id: SessionId,
    pub title: String,
    pub tab_color: Option<TabColor>,
    pub config: SerialConfig,
    pub expect_rules: Vec<ExpectRule>,
}

/// Fully resolved Telnet connection plan ready to hand to `protocol::TelnetTransport`.
#[derive(Debug, Clone)]
pub struct TelnetLaunchPlan {
    pub session_id: SessionId,
    pub title: String,
    pub tab_color: Option<TabColor>,
    pub config: TelnetConfig,
    pub expect_rules: Vec<ExpectRule>,
}

/// Hydrate [`ExpectRule`] responses from `vault` without exposing plaintext secrets in logs.
pub fn resolve_expect_rules(
    vault: &VaultStore,
    profile: &SessionProfile,
) -> Result<Vec<ExpectRule>, LaunchError> {
    if profile.expect_rules.is_empty() {
        return Ok(Vec::new());
    }
    let needs_vault = profile
        .expect_rules
        .iter()
        .any(|rule| rule.enabled && rule.has_stored_response);
    if !needs_vault {
        return Ok(profile.expect_rules.clone());
    }

    match vault.status().map_err(LaunchError::Vault)? {
        VaultStatus::Unlocked => {}
        VaultStatus::Locked | VaultStatus::Uninitialized => return Err(LaunchError::VaultLocked),
    }

    let mut resolved = Vec::with_capacity(profile.expect_rules.len());
    for rule in &profile.expect_rules {
        let mut next = rule.clone();
        if rule.enabled
            && rule.has_stored_response
            && let Some(secret) = vault.get_secret(rule.id).map_err(LaunchError::from)?
        {
            next.response = ExpectResponse::from(secret);
        }
        resolved.push(next);
    }
    Ok(resolved)
}

/// Resolve a saved Serial [`SessionProfile`] into a validated launch plan.
pub fn resolve_serial_launch_plan(
    vault: &VaultStore,
    session_id: SessionId,
) -> Result<SerialLaunchPlan, LaunchError> {
    let profile = vault
        .get_session(session_id)
        .map_err(LaunchError::Vault)?
        .ok_or(LaunchError::SessionNotFound(session_id))?;

    if profile.protocol != ProtocolKind::Serial {
        return Err(LaunchError::UnsupportedProtocol(profile.protocol));
    }

    let config = profile.effective_serial_config();
    if config.port_name.trim().is_empty() {
        return Err(LaunchError::InvalidConfig(
            "serial port path/name cannot be empty".to_owned(),
        ));
    }
    if config.baud_rate == 0 {
        return Err(LaunchError::InvalidConfig(
            "serial baud rate must be greater than zero".to_owned(),
        ));
    }

    let title = if profile.name.trim().is_empty() {
        config.port_name.clone()
    } else {
        profile.name.clone()
    };

    let expect_rules = resolve_expect_rules(vault, &profile)?;

    Ok(SerialLaunchPlan {
        session_id: profile.id,
        title,
        tab_color: profile.tab_color,
        config,
        expect_rules,
    })
}

/// Resolve a saved Telnet [`SessionProfile`] into a validated launch plan.
pub fn resolve_telnet_launch_plan(
    vault: &VaultStore,
    session_id: SessionId,
) -> Result<TelnetLaunchPlan, LaunchError> {
    let profile = vault
        .get_session(session_id)
        .map_err(LaunchError::Vault)?
        .ok_or(LaunchError::SessionNotFound(session_id))?;

    if profile.protocol != ProtocolKind::Telnet {
        return Err(LaunchError::UnsupportedProtocol(profile.protocol));
    }

    let config = profile.effective_telnet_config();
    if config.host.trim().is_empty() {
        return Err(LaunchError::InvalidConfig(
            "telnet host cannot be empty".to_owned(),
        ));
    }
    if config.port == 0 {
        return Err(LaunchError::InvalidConfig(
            "telnet port must be between 1 and 65535".to_owned(),
        ));
    }

    let title = if profile.name.trim().is_empty() {
        config.host.clone()
    } else {
        profile.name.clone()
    };

    let expect_rules = resolve_expect_rules(vault, &profile)?;

    Ok(TelnetLaunchPlan {
        session_id: profile.id,
        title,
        tab_color: profile.tab_color,
        config,
        expect_rules,
    })
}

/// Resolve an SSH [`SessionProfile`] and its recursive `jump_hosts` chain into a launch plan.
///
/// Bastion hops are returned in outer-to-inner order (`hop[0] -> ... -> hop[N-1] -> target`)
/// matching `protocol::SshTransport::connect_via_jump_chain`.
pub fn resolve_ssh_launch_plan(
    vault: &VaultStore,
    session_id: SessionId,
) -> Result<SshLaunchPlan, LaunchError> {
    let profile = vault
        .get_session(session_id)
        .map_err(LaunchError::Vault)?
        .ok_or(LaunchError::SessionNotFound(session_id))?;

    if profile.protocol != ProtocolKind::Ssh {
        return Err(LaunchError::UnsupportedProtocol(profile.protocol));
    }

    let mut visiting = HashSet::new();
    visiting.insert(profile.id);
    let mut jump_hops = Vec::new();
    for &hop_id in &profile.jump_hosts {
        collect_jump_hops(vault, hop_id, &mut visiting, &mut jump_hops)?;
    }

    let (secret, passphrase) = resolve_profile_secrets(vault, &profile)?;
    let mut target = SshConfig::from_profile(&profile, secret, passphrase)
        .with_reconnect(ReconnectPolicy::default_exponential());
    if target.username.trim().is_empty() {
        target.username = default_username();
    }

    let title = if profile.name.trim().is_empty() {
        profile.host.clone()
    } else {
        profile.name.clone()
    };

    let expect_rules = resolve_expect_rules(vault, &profile)?;

    Ok(SshLaunchPlan {
        session_id: profile.id,
        title,
        tab_color: profile.tab_color,
        jump_hops,
        target,
        port_forwards: profile.port_forwards,
        expect_rules,
    })
}

fn collect_jump_hops(
    vault: &VaultStore,
    hop_id: SessionId,
    visiting: &mut HashSet<SessionId>,
    out_hops: &mut Vec<JumpHopConfig>,
) -> Result<(), LaunchError> {
    if !visiting.insert(hop_id) {
        return Err(LaunchError::JumpCycle(hop_id));
    }

    let hop_profile = vault
        .get_session(hop_id)
        .map_err(LaunchError::Vault)?
        .ok_or(LaunchError::MissingJumpHost(hop_id))?;

    if hop_profile.protocol != ProtocolKind::Ssh {
        visiting.remove(&hop_id);
        return Err(LaunchError::UnsupportedProtocol(hop_profile.protocol));
    }

    for &nested_hop_id in &hop_profile.jump_hosts {
        collect_jump_hops(vault, nested_hop_id, visiting, out_hops)?;
    }

    let (secret, passphrase) = resolve_profile_secrets(vault, &hop_profile)?;
    let mut hop = JumpHopConfig::from_profile(&hop_profile, secret, passphrase);
    if hop.username.trim().is_empty() {
        hop.username = default_username();
    }
    out_hops.push(hop);

    visiting.remove(&hop_id);
    Ok(())
}

fn resolve_profile_secrets(
    vault: &VaultStore,
    profile: &SessionProfile,
) -> Result<(Option<SecretString>, Option<SecretString>), LaunchError> {
    match &profile.auth {
        AuthMethod::Agent => Ok((None, None)),
        AuthMethod::Password | AuthMethod::KeyboardInteractive => {
            let secret = vault.get_secret(profile.id).map_err(LaunchError::from)?;
            Ok((secret, None))
        }
        AuthMethod::PublicKey { .. } => match vault.status().map_err(LaunchError::Vault)? {
            VaultStatus::Unlocked => {
                let passphrase = vault.get_secret(profile.id).map_err(LaunchError::from)?;
                Ok((None, passphrase))
            }
            VaultStatus::Uninitialized => Ok((None, None)),
            VaultStatus::Locked => Err(LaunchError::VaultLocked),
        },
    }
}

fn default_username() -> String {
    std::env::var("USER")
        .or_else(|_| std::env::var("USERNAME"))
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use core_types::{
        AuthMethod, ProtocolKind, SecretString, SessionProfile, TabColor, new_session_id,
    };
    use protocol::SshAuthCredentials;
    use tempfile::tempdir;
    use vault::KdfParams;

    use super::*;

    fn make_ssh_profile(
        name: &str,
        host: &str,
        username: &str,
        auth: AuthMethod,
    ) -> SessionProfile {
        SessionProfile {
            id: new_session_id(),
            name: name.to_owned(),
            protocol: ProtocolKind::Ssh,
            folder: Vec::new(),
            tags: Vec::new(),
            tab_color: None,
            host: host.to_owned(),
            port: 22,
            username: Some(username.to_owned()),
            auth,
            jump_hosts: Vec::new(),
            port_forwards: Vec::new(),
            forward_agent: false,
            keepalive_interval_secs: Some(15),
            serial: None,
            telnet: None,
            expect_rules: Vec::new(),
        }
    }

    #[test]
    fn default_vault_path_ends_with_vault_redb() {
        let path = default_vault_path();
        assert_eq!(
            path.file_name().and_then(|n| n.to_str()),
            Some("vault.redb")
        );
    }

    #[test]
    fn resolve_single_hop_password_and_public_key_sessions() {
        let dir = tempdir().expect("tempdir");
        let store =
            VaultStore::open_with_kdf(dir.path().join("vault.redb"), KdfParams::for_testing())
                .expect("open vault");
        let master = SecretString::new("master-pass-123");
        store.initialize(&master).expect("init");

        let mut pw_profile = make_ssh_profile(
            "prod-api",
            "api.example.com",
            "deploy",
            AuthMethod::Password,
        );
        pw_profile.tab_color = Some(TabColor::PROD_RED);
        store.upsert_session(&pw_profile).expect("save pw session");
        let secret_pw = "super-secret-password-999";
        store
            .put_secret(pw_profile.id, &SecretString::new(secret_pw))
            .expect("put pw secret");

        let pw_plan = resolve_ssh_launch_plan(&store, pw_profile.id).expect("resolve pw");
        assert_eq!(pw_plan.title, "prod-api");
        assert_eq!(pw_plan.tab_color, Some(TabColor::PROD_RED));
        assert!(pw_plan.jump_hops.is_empty());
        assert_eq!(pw_plan.target.host, "api.example.com");
        assert_eq!(pw_plan.target.username, "deploy");
        match &pw_plan.target.auth {
            SshAuthCredentials::Password(pw) => assert_eq!(pw.expose_secret(), secret_pw),
            other => panic!("expected Password auth, got {other:?}"),
        }
        let debug_str = format!("{pw_plan:?}");
        assert!(!debug_str.contains(secret_pw), "Debug must redact secrets");

        let key_profile = make_ssh_profile(
            "key-host",
            "key.example.com",
            "ubuntu",
            AuthMethod::PublicKey {
                identity_file: PathBuf::from("/tmp/id_ed25519"),
            },
        );
        store
            .upsert_session(&key_profile)
            .expect("save key session");
        let secret_pass = "key-passphrase-abc";
        store
            .put_secret(key_profile.id, &SecretString::new(secret_pass))
            .expect("put passphrase");

        let key_plan = resolve_ssh_launch_plan(&store, key_profile.id).expect("resolve key");
        match &key_plan.target.auth {
            SshAuthCredentials::PrivateKeyFile { path, passphrase } => {
                assert_eq!(path, &PathBuf::from("/tmp/id_ed25519"));
                assert_eq!(
                    passphrase.as_ref().map(SecretString::expose_secret),
                    Some(secret_pass)
                );
            }
            other => panic!("expected PrivateKeyFile auth, got {other:?}"),
        }
        assert!(key_plan.target.reconnect.enabled);
        assert!(!format!("{key_plan:?}").contains(secret_pass));
    }

    #[test]
    fn resolve_multi_hop_jump_chain_preserves_outer_to_inner_order() {
        let dir = tempdir().expect("tempdir");
        let store =
            VaultStore::open_with_kdf(dir.path().join("vault.redb"), KdfParams::for_testing())
                .expect("open vault");
        store
            .initialize(&SecretString::new("master-pass"))
            .expect("init");

        let outer_bastion =
            make_ssh_profile("bastion-outer", "outer.corp", "jump1", AuthMethod::Agent);
        let mut inner_bastion =
            make_ssh_profile("bastion-inner", "inner.corp", "jump2", AuthMethod::Password);
        inner_bastion.jump_hosts = vec![outer_bastion.id];

        let mut target = make_ssh_profile("db-target", "db.internal", "dba", AuthMethod::Agent);
        target.jump_hosts = vec![inner_bastion.id];

        store.upsert_session(&outer_bastion).expect("outer");
        store.upsert_session(&inner_bastion).expect("inner");
        store
            .put_secret(inner_bastion.id, &SecretString::new("inner-secret"))
            .expect("inner secret");
        store.upsert_session(&target).expect("target");

        let plan = resolve_ssh_launch_plan(&store, target.id).expect("resolve multi-hop");
        assert_eq!(plan.jump_hops.len(), 2);
        assert_eq!(plan.jump_hops[0].host, "outer.corp");
        assert_eq!(plan.jump_hops[1].host, "inner.corp");
        assert_eq!(plan.target.host, "db.internal");
    }

    #[test]
    fn resolve_returns_vault_locked_for_password_and_key_when_locked_but_allows_agent() {
        let dir = tempdir().expect("tempdir");
        let store =
            VaultStore::open_with_kdf(dir.path().join("vault.redb"), KdfParams::for_testing())
                .expect("open vault");
        store
            .initialize(&SecretString::new("master-pass"))
            .expect("init");

        let pw_profile =
            make_ssh_profile("pw-host", "pw.example.com", "user", AuthMethod::Password);
        let key_profile = make_ssh_profile(
            "key-host",
            "key.example.com",
            "user",
            AuthMethod::PublicKey {
                identity_file: PathBuf::from("/tmp/id_ed25519"),
            },
        );
        let agent_profile =
            make_ssh_profile("agent-host", "agent.example.com", "user", AuthMethod::Agent);

        store.upsert_session(&pw_profile).expect("pw");
        store.upsert_session(&key_profile).expect("key");
        store.upsert_session(&agent_profile).expect("agent");

        store.lock();

        assert!(matches!(
            resolve_ssh_launch_plan(&store, pw_profile.id),
            Err(LaunchError::VaultLocked)
        ));
        assert!(matches!(
            resolve_ssh_launch_plan(&store, key_profile.id),
            Err(LaunchError::VaultLocked)
        ));
        let agent_plan =
            resolve_ssh_launch_plan(&store, agent_profile.id).expect("agent allowed while locked");
        assert_eq!(agent_plan.target.host, "agent.example.com");
    }

    #[test]
    fn resolve_returns_missing_jump_host_for_unknown_hop() {
        let dir = tempdir().expect("tempdir");
        let store =
            VaultStore::open_with_kdf(dir.path().join("vault.redb"), KdfParams::for_testing())
                .expect("open vault");

        let unknown_hop_id = new_session_id();
        let mut target = make_ssh_profile("app", "app.internal", "app", AuthMethod::Agent);
        target.jump_hosts = vec![unknown_hop_id];
        store.upsert_session(&target).expect("target");

        let err = resolve_ssh_launch_plan(&store, target.id).expect_err("missing hop");
        assert!(matches!(err, LaunchError::MissingJumpHost(id) if id == unknown_hop_id));
    }

    #[test]
    fn resolve_detects_direct_and_indirect_jump_cycles() {
        let dir = tempdir().expect("tempdir");
        let store =
            VaultStore::open_with_kdf(dir.path().join("vault.redb"), KdfParams::for_testing())
                .expect("open vault");

        // Direct self-cycle: A -> A
        let mut self_loop = make_ssh_profile("self", "self.internal", "u", AuthMethod::Agent);
        self_loop.jump_hosts = vec![self_loop.id];
        store.upsert_session(&self_loop).expect("self loop");
        assert!(matches!(
            resolve_ssh_launch_plan(&store, self_loop.id),
            Err(LaunchError::JumpCycle(id)) if id == self_loop.id
        ));

        // Indirect cycle: A -> B -> A
        let mut node_a = make_ssh_profile("a", "a.internal", "u", AuthMethod::Agent);
        let mut node_b = make_ssh_profile("b", "b.internal", "u", AuthMethod::Agent);
        node_a.jump_hosts = vec![node_b.id];
        node_b.jump_hosts = vec![node_a.id];
        store.upsert_session(&node_a).expect("node_a");
        store.upsert_session(&node_b).expect("node_b");
        assert!(matches!(
            resolve_ssh_launch_plan(&store, node_a.id),
            Err(LaunchError::JumpCycle(id)) if id == node_a.id
        ));
    }

    #[test]
    fn resolve_serial_and_telnet_launch_plans_cover_explicit_legacy_and_invalid_configs() {
        use core_types::{SerialDataBits, SerialFlowControl, SerialParity, SerialStopBits};

        let dir = tempdir().expect("tempdir");
        let store =
            VaultStore::open_with_kdf(dir.path().join("vault.redb"), KdfParams::for_testing())
                .expect("open vault");

        let mut serial_profile =
            SessionProfile::new("router-uart", ProtocolKind::Serial, "/dev/ttyUSB0");
        serial_profile.serial = Some(
            SerialConfig::new("/dev/ttyUSB0")
                .with_baud_rate(57_600)
                .with_data_bits(SerialDataBits::Seven)
                .with_parity(SerialParity::Even)
                .with_stop_bits(SerialStopBits::Two)
                .with_flow_control(SerialFlowControl::Hardware),
        );
        serial_profile.tab_color = Some(TabColor::DEV_GREEN);
        store.upsert_session(&serial_profile).expect("save serial");

        let serial_plan =
            resolve_serial_launch_plan(&store, serial_profile.id).expect("resolve serial");
        assert_eq!(serial_plan.title, "router-uart");
        assert_eq!(serial_plan.tab_color, Some(TabColor::DEV_GREEN));
        assert_eq!(serial_plan.config.port_name, "/dev/ttyUSB0");
        assert_eq!(serial_plan.config.baud_rate, 57_600);
        assert_eq!(serial_plan.config.parity, SerialParity::Even);

        // Legacy imported serial profile with empty `serial` falls back to `host`.
        let mut legacy_serial = SessionProfile::new("", ProtocolKind::Serial, "COM5");
        legacy_serial.serial = None;
        store
            .upsert_session(&legacy_serial)
            .expect("save legacy serial");
        let legacy_serial_plan =
            resolve_serial_launch_plan(&store, legacy_serial.id).expect("resolve legacy serial");
        assert_eq!(legacy_serial_plan.title, "COM5");
        assert_eq!(legacy_serial_plan.config.port_name, "COM5");
        assert_eq!(legacy_serial_plan.config.baud_rate, 115_200);

        // Invalid serial config (0 baud) and wrong protocol checks
        let mut bad_serial = SessionProfile::new("bad-ser", ProtocolKind::Serial, "COM6");
        bad_serial.serial = Some(SerialConfig::new("COM6").with_baud_rate(0));
        store.upsert_session(&bad_serial).expect("save bad serial");
        assert!(matches!(
            resolve_serial_launch_plan(&store, bad_serial.id),
            Err(LaunchError::InvalidConfig(_))
        ));
        assert!(matches!(
            resolve_telnet_launch_plan(&store, serial_profile.id),
            Err(LaunchError::UnsupportedProtocol(ProtocolKind::Serial))
        ));

        let mut telnet_profile =
            SessionProfile::new("core-switch", ProtocolKind::Telnet, "10.0.0.5");
        telnet_profile.telnet = Some(
            TelnetConfig::new("10.0.0.5")
                .with_port(2323)
                .with_term_type("vt100"),
        );
        telnet_profile.tab_color = Some(TabColor::STAGING_YELLOW);
        store.upsert_session(&telnet_profile).expect("save telnet");

        let telnet_plan =
            resolve_telnet_launch_plan(&store, telnet_profile.id).expect("resolve telnet");
        assert_eq!(telnet_plan.title, "core-switch");
        assert_eq!(telnet_plan.tab_color, Some(TabColor::STAGING_YELLOW));
        assert_eq!(telnet_plan.config.host, "10.0.0.5");
        assert_eq!(telnet_plan.config.port, 2323);
        assert_eq!(telnet_plan.config.effective_term_type(), "vt100");

        // Empty telnet host is rejected.
        let mut bad_telnet = SessionProfile::new("bad-tel", ProtocolKind::Telnet, "");
        bad_telnet.telnet = None;
        store.upsert_session(&bad_telnet).expect("save bad telnet");
        assert!(matches!(
            resolve_telnet_launch_plan(&store, bad_telnet.id),
            Err(LaunchError::InvalidConfig(_))
        ));
        assert!(matches!(
            resolve_serial_launch_plan(&store, telnet_profile.id),
            Err(LaunchError::UnsupportedProtocol(ProtocolKind::Telnet))
        ));
    }

    #[test]
    fn resolve_expect_rules_hydrates_vault_secrets_and_enforces_lock() {
        let dir = tempdir().expect("tempdir");
        let store =
            VaultStore::open_with_kdf(dir.path().join("vault.redb"), KdfParams::for_testing())
                .expect("open vault");
        store
            .initialize(&SecretString::new("master-pass"))
            .expect("init");

        let mut rule = ExpectRule::new("Enable password:", "");
        rule.has_stored_response = true;
        let expect_secret = "enable-secret-42";
        store
            .put_secret(rule.id, &SecretString::new(expect_secret))
            .expect("store expect secret");

        let mut profile = SessionProfile::new("switch", ProtocolKind::Telnet, "10.1.1.1");
        profile.expect_rules.push(rule);
        store.upsert_session(&profile).expect("save profile");

        let plan = resolve_telnet_launch_plan(&store, profile.id).expect("resolve unlocked");
        assert_eq!(plan.expect_rules.len(), 1);
        assert_eq!(plan.expect_rules[0].response.expose_secret(), expect_secret);
        assert!(!format!("{plan:?}").contains(expect_secret));

        store.lock();
        assert!(matches!(
            resolve_telnet_launch_plan(&store, profile.id),
            Err(LaunchError::VaultLocked)
        ));
    }
}
