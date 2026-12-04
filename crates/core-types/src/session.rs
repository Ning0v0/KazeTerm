//! Session identity, profiles, and connection lifecycle types.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub type SessionId = Uuid;

/// Generate a fresh random session id (UUID v4).
pub fn new_session_id() -> SessionId {
    Uuid::new_v4()
}

/// Supported session transport protocols.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProtocolKind {
    Ssh,
    LocalPty,
    Serial,
    Telnet,
}

impl ProtocolKind {
    /// Default TCP port for network protocols, or `None` for local/serial transports.
    pub const fn default_port(self) -> Option<u16> {
        match self {
            Self::Ssh => Some(22),
            Self::Telnet => Some(23),
            Self::LocalPty | Self::Serial => None,
        }
    }
}

/// Terminal grid and cell pixel dimensions (`cell_width`/`cell_height` are `0` when unknown).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct TerminalSize {
    pub cols: u16,
    pub rows: u16,
    /// Cell width in pixels (`0` = unknown).
    pub cell_width: u16,
    /// Cell height in pixels (`0` = unknown).
    pub cell_height: u16,
}

impl TerminalSize {
    pub const fn new(cols: u16, rows: u16) -> Self {
        Self {
            cols,
            rows,
            cell_width: 0,
            cell_height: 0,
        }
    }
}

impl Default for TerminalSize {
    fn default() -> Self {
        Self::new(80, 24)
    }
}

/// Connection lifecycle state emitted by a session transport.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum ConnectionState {
    Connecting,
    Connected,
    Reconnecting { attempt: u32 },
    Disconnected { reason: String },
}

/// RGB color tag applied to session tabs and groups.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct TabColor {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

impl TabColor {
    pub const PROD_RED: Self = Self::rgb(0xE5, 0x48, 0x4D);
    pub const STAGING_YELLOW: Self = Self::rgb(0xE5, 0xC0, 0x7B);
    pub const DEV_GREEN: Self = Self::rgb(0x98, 0xC3, 0x79);

    pub const fn rgb(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b }
    }
}

/// Authentication strategy selector. Never contains secret material; plaintext credentials live in the vault.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "method", rename_all = "snake_case")]
pub enum AuthMethod {
    /// Password is stored encrypted in the vault, keyed by session id.
    Password,
    /// Passphrase, if any, is stored encrypted in the vault.
    PublicKey {
        identity_file: PathBuf,
    },
    Agent,
    KeyboardInteractive,
}

/// Port forwarding rule associated with an SSH session profile.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PortForwardRule {
    Local {
        bind_address: String,
        bind_port: u16,
        target_host: String,
        target_port: u16,
    },
    Remote {
        bind_address: String,
        bind_port: u16,
        target_host: String,
        target_port: u16,
    },
    /// Dynamic SOCKS5 proxy listener.
    Dynamic {
        bind_address: String,
        bind_port: u16,
    },
}

/// Saved session configuration stored in the session tree (contains no plaintext secrets).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionProfile {
    pub id: SessionId,
    pub name: String,
    pub protocol: ProtocolKind,
    /// Session-tree folder path, root first (e.g. `["Prod", "Databases"]`). Empty = root.
    #[serde(default)]
    pub folder: Vec<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub tab_color: Option<TabColor>,
    /// Hostname / IP (SSH, Telnet), device path (Serial), or shell program (LocalPty).
    pub host: String,
    /// `0` when not applicable (LocalPty / Serial).
    pub port: u16,
    #[serde(default)]
    pub username: Option<String>,
    pub auth: AuthMethod,
    /// Ordered ProxyJump chain (first hop first), referencing other profiles.
    #[serde(default)]
    pub jump_hosts: Vec<SessionId>,
    #[serde(default)]
    pub port_forwards: Vec<PortForwardRule>,
    /// Whether SSH agent forwarding is enabled (`ForwardAgent`).
    #[serde(default)]
    pub forward_agent: bool,
    /// KeepAlive probe interval in seconds (`ServerAliveInterval`), or `None` when disabled.
    #[serde(default)]
    pub keepalive_interval_secs: Option<u32>,
}

impl SessionProfile {
    pub fn new(name: impl Into<String>, protocol: ProtocolKind, host: impl Into<String>) -> Self {
        Self {
            id: new_session_id(),
            name: name.into(),
            protocol,
            folder: Vec::new(),
            tags: Vec::new(),
            tab_color: None,
            host: host.into(),
            port: protocol.default_port().unwrap_or(0),
            username: None,
            auth: AuthMethod::Agent,
            jump_hosts: Vec::new(),
            port_forwards: Vec::new(),
            forward_agent: false,
            keepalive_interval_secs: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_profile_full_round_trip() {
        let profile = SessionProfile {
            id: new_session_id(),
            name: "prod-db-01".to_owned(),
            protocol: ProtocolKind::Ssh,
            folder: vec!["Prod".to_owned(), "Databases".to_owned()],
            tags: vec!["postgres".to_owned(), "primary".to_owned()],
            tab_color: Some(TabColor::PROD_RED),
            host: "10.0.1.42".to_owned(),
            port: 2222,
            username: Some("deploy".to_owned()),
            auth: AuthMethod::PublicKey {
                identity_file: PathBuf::from("/home/deploy/.ssh/id_ed25519"),
            },
            jump_hosts: vec![new_session_id(), new_session_id()],
            port_forwards: vec![
                PortForwardRule::Local {
                    bind_address: "127.0.0.1".to_owned(),
                    bind_port: 5432,
                    target_host: "localhost".to_owned(),
                    target_port: 5432,
                },
                PortForwardRule::Remote {
                    bind_address: "0.0.0.0".to_owned(),
                    bind_port: 8080,
                    target_host: "127.0.0.1".to_owned(),
                    target_port: 3000,
                },
                PortForwardRule::Dynamic {
                    bind_address: "127.0.0.1".to_owned(),
                    bind_port: 1080,
                },
            ],
            forward_agent: true,
            keepalive_interval_secs: Some(30),
        };

        let json = serde_json::to_string(&profile).expect("serialize profile");
        let decoded: SessionProfile = serde_json::from_str(&json).expect("deserialize profile");
        assert_eq!(decoded, profile);
    }

    #[test]
    fn session_profile_minimal_json_defaults() {
        let id = new_session_id();
        let raw = format!(
            r#"{{
                "id": "{id}",
                "name": "bastion",
                "protocol": "ssh",
                "host": "bastion.example.com",
                "port": 22,
                "auth": {{ "method": "agent" }}
            }}"#
        );
        let decoded: SessionProfile = serde_json::from_str(&raw).expect("deserialize minimal");
        assert_eq!(decoded.id, id);
        assert!(decoded.folder.is_empty());
        assert!(decoded.tags.is_empty());
        assert_eq!(decoded.tab_color, None);
        assert_eq!(decoded.username, None);
        assert!(decoded.jump_hosts.is_empty());
        assert!(decoded.port_forwards.is_empty());
        assert!(!decoded.forward_agent);
        assert_eq!(decoded.keepalive_interval_secs, None);
    }

    #[test]
    fn terminal_size_round_trip_and_default() {
        let size = TerminalSize {
            cols: 120,
            rows: 40,
            cell_width: 9,
            cell_height: 18,
        };
        let json = serde_json::to_string(&size).expect("serialize size");
        let decoded: TerminalSize = serde_json::from_str(&json).expect("deserialize size");
        assert_eq!(decoded, size);
        assert_eq!(TerminalSize::default(), TerminalSize::new(80, 24));
    }

    #[test]
    fn connection_state_round_trip() {
        let state = ConnectionState::Reconnecting { attempt: 3 };
        let json = serde_json::to_string(&state).expect("serialize state");
        let decoded: ConnectionState = serde_json::from_str(&json).expect("deserialize state");
        assert_eq!(decoded, state);
    }

    #[test]
    fn profile_new_defaults_and_unique_ids() {
        let ssh = SessionProfile::new("x", ProtocolKind::Ssh, "h");
        assert_eq!(ssh.port, 22);

        let serial = SessionProfile::new("s", ProtocolKind::Serial, "/dev/ttyUSB0");
        assert_eq!(serial.port, 0);

        assert_ne!(new_session_id(), new_session_id());
    }
}
