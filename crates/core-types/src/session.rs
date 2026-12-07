//! Session identity, profiles, and connection lifecycle types.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::secret::ExpectResponse;

const fn default_true() -> bool {
    true
}

pub type SessionId = Uuid;

/// Generate a fresh random session id (UUID v4).
pub fn new_session_id() -> SessionId {
    Uuid::new_v4()
}

/// Default Serial baud rate (`115200` bps).
pub const DEFAULT_SERIAL_BAUD_RATE: u32 = 115_200;

/// Common standard serial baud rates surfaced in session configuration presets.
pub const COMMON_SERIAL_BAUD_RATES: &[u32] = &[
    9_600, 19_200, 38_400, 57_600, 115_200, 230_400, 460_800, 921_600,
];

/// Default TCP port for Telnet sessions (`23`).
pub const DEFAULT_TELNET_PORT: u16 = 23;

/// Default terminal type reported during Telnet `TTYPE` negotiation.
pub const DEFAULT_TELNET_TERM_TYPE: &str = "xterm-256color";

const fn default_serial_baud_rate() -> u32 {
    DEFAULT_SERIAL_BAUD_RATE
}

const fn default_telnet_port() -> u16 {
    DEFAULT_TELNET_PORT
}

/// Number of data bits per serial character frame.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SerialDataBits {
    Five,
    Six,
    Seven,
    #[default]
    Eight,
}

impl SerialDataBits {
    pub const ALL: [Self; 4] = [Self::Five, Self::Six, Self::Seven, Self::Eight];

    pub const fn as_u8(self) -> u8 {
        match self {
            Self::Five => 5,
            Self::Six => 6,
            Self::Seven => 7,
            Self::Eight => 8,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Five => "5",
            Self::Six => "6",
            Self::Seven => "7",
            Self::Eight => "8",
        }
    }
}

/// Number of stop bits per serial character frame.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SerialStopBits {
    #[default]
    One,
    Two,
}

impl SerialStopBits {
    pub const ALL: [Self; 2] = [Self::One, Self::Two];

    pub const fn as_u8(self) -> u8 {
        match self {
            Self::One => 1,
            Self::Two => 2,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::One => "1",
            Self::Two => "2",
        }
    }
}

/// Parity checking mode for a serial connection.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SerialParity {
    #[default]
    None,
    Odd,
    Even,
}

impl SerialParity {
    pub const ALL: [Self; 3] = [Self::None, Self::Odd, Self::Even];

    pub const fn short_label(self) -> &'static str {
        match self {
            Self::None => "N",
            Self::Odd => "O",
            Self::Even => "E",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::None => "None",
            Self::Odd => "Odd",
            Self::Even => "Even",
        }
    }
}

/// Flow control mode for a serial connection.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SerialFlowControl {
    #[default]
    None,
    Software,
    Hardware,
}

impl SerialFlowControl {
    pub const ALL: [Self; 3] = [Self::None, Self::Software, Self::Hardware];

    pub const fn label(self) -> &'static str {
        match self {
            Self::None => "None",
            Self::Software => "Software",
            Self::Hardware => "Hardware",
        }
    }
}

/// Configuration for a serial port session (`SerialTransport`).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SerialConfig {
    /// OS serial port path or name (e.g., `/dev/ttyUSB0`, `/dev/cu.usbserial-*`, `COM3`).
    #[serde(default)]
    pub port_name: String,
    #[serde(default = "default_serial_baud_rate")]
    pub baud_rate: u32,
    #[serde(default)]
    pub data_bits: SerialDataBits,
    #[serde(default)]
    pub stop_bits: SerialStopBits,
    #[serde(default)]
    pub parity: SerialParity,
    #[serde(default)]
    pub flow_control: SerialFlowControl,
}

impl Default for SerialConfig {
    fn default() -> Self {
        Self {
            port_name: String::new(),
            baud_rate: DEFAULT_SERIAL_BAUD_RATE,
            data_bits: SerialDataBits::default(),
            stop_bits: SerialStopBits::default(),
            parity: SerialParity::default(),
            flow_control: SerialFlowControl::default(),
        }
    }
}

impl SerialConfig {
    pub fn new(port_name: impl Into<String>) -> Self {
        Self {
            port_name: port_name.into(),
            ..Self::default()
        }
    }

    pub fn with_baud_rate(mut self, baud_rate: u32) -> Self {
        self.baud_rate = baud_rate;
        self
    }

    pub fn with_data_bits(mut self, data_bits: SerialDataBits) -> Self {
        self.data_bits = data_bits;
        self
    }

    pub fn with_stop_bits(mut self, stop_bits: SerialStopBits) -> Self {
        self.stop_bits = stop_bits;
        self
    }

    pub fn with_parity(mut self, parity: SerialParity) -> Self {
        self.parity = parity;
        self
    }

    pub fn with_flow_control(mut self, flow_control: SerialFlowControl) -> Self {
        self.flow_control = flow_control;
        self
    }

    /// Compact human-readable serial framing summary (e.g. `"115200 8N1"`).
    pub fn summary(&self) -> String {
        format!(
            "{} {}{}{}",
            self.baud_rate,
            self.data_bits.as_u8(),
            self.parity.short_label(),
            self.stop_bits.as_u8()
        )
    }
}

/// Configuration for a Telnet session (`TelnetTransport`).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct TelnetConfig {
    #[serde(default)]
    pub host: String,
    #[serde(default = "default_telnet_port")]
    pub port: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub term_type: Option<String>,
}

impl Default for TelnetConfig {
    fn default() -> Self {
        Self {
            host: String::new(),
            port: DEFAULT_TELNET_PORT,
            term_type: None,
        }
    }
}

impl TelnetConfig {
    pub fn new(host: impl Into<String>) -> Self {
        Self {
            host: host.into(),
            ..Self::default()
        }
    }

    pub fn with_port(mut self, port: u16) -> Self {
        self.port = port;
        self
    }

    pub fn with_term_type(mut self, term_type: impl Into<String>) -> Self {
        let trimmed = term_type.into();
        let trimmed = trimmed.trim();
        self.term_type = if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_owned())
        };
        self
    }

    /// Effective terminal type advertised during Telnet `TTYPE` subnegotiation.
    pub fn effective_term_type(&self) -> &str {
        self.term_type
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(DEFAULT_TELNET_TERM_TYPE)
    }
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

/// Automated Expect-style login / prompt rule attached to a [`SessionProfile`].
///
/// Plaintext `response` bytes live only in memory and are skipped during `serde` serialization;
/// persistent responses are stored encrypted in `VaultStore` keyed by `self.id`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExpectRule {
    #[serde(default = "new_session_id")]
    pub id: SessionId,
    pub pattern: String,
    #[serde(default)]
    pub is_regex: bool,
    #[serde(skip)]
    pub response: ExpectResponse,
    #[serde(default)]
    pub has_stored_response: bool,
    #[serde(default = "default_true")]
    pub send_newline: bool,
    #[serde(default = "default_true")]
    pub once: bool,
    #[serde(default)]
    pub delay_ms: u64,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

impl ExpectRule {
    pub fn new(pattern: impl Into<String>, response: impl Into<ExpectResponse>) -> Self {
        let response = response.into();
        let has_stored_response = !response.is_empty();
        Self {
            id: new_session_id(),
            pattern: pattern.into(),
            is_regex: false,
            response,
            has_stored_response,
            send_newline: true,
            once: true,
            delay_ms: 0,
            enabled: true,
        }
    }

    pub fn with_regex(mut self, is_regex: bool) -> Self {
        self.is_regex = is_regex;
        self
    }

    pub fn with_send_newline(mut self, send_newline: bool) -> Self {
        self.send_newline = send_newline;
        self
    }

    pub fn with_once(mut self, once: bool) -> Self {
        self.once = once;
        self
    }

    pub fn with_delay_ms(mut self, delay_ms: u64) -> Self {
        self.delay_ms = delay_ms;
        self
    }

    pub fn with_enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }
}

/// Supported session transcript recording formats.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecordingFormat {
    PlainText,
    AsciinemaV2,
}

impl RecordingFormat {
    pub const fn file_extension(self) -> &'static str {
        match self {
            Self::PlainText => "log",
            Self::AsciinemaV2 => "cast",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::PlainText => "Plain Text",
            Self::AsciinemaV2 => "Asciinema v2",
        }
    }
}

/// Metadata describing an active or completed terminal session recording.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordingMetadata {
    pub format: RecordingFormat,
    pub path: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    pub width: u16,
    pub height: u16,
    pub started_at_unix_secs: u64,
}

/// Live recording status surfaced by session views and status bar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecordingStatus {
    Idle,
    Active {
        format: RecordingFormat,
        path: PathBuf,
        bytes_written: u64,
        events_written: u64,
    },
    Failed(String),
}

/// Direction of a Zmodem (`rz`/`sz`) file transfer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ZmodemDirection {
    Receive,
    Send,
}

/// Lifecycle state of an active Zmodem transfer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum ZmodemState {
    Detecting,
    Negotiating,
    Transferring,
    Completed,
    Cancelled,
    Failed { message: String },
}

/// Progress snapshot emitted during Zmodem `rz`/`sz` transfers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ZmodemProgress {
    pub direction: ZmodemDirection,
    pub file_name: String,
    pub bytes_transferred: u64,
    pub total_bytes: Option<u64>,
    pub state: ZmodemState,
}

impl ZmodemProgress {
    /// Progress fraction in `0.0..=1.0`, or `None` if total size is unknown/zero.
    pub fn fraction(&self) -> Option<f32> {
        let total = self.total_bytes.filter(|&t| t > 0)?;
        Some((self.bytes_transferred as f64 / total as f64).clamp(0.0, 1.0) as f32)
    }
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
    /// Optional Serial transport settings (used when `protocol == ProtocolKind::Serial`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub serial: Option<SerialConfig>,
    /// Optional Telnet transport settings (used when `protocol == ProtocolKind::Telnet`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub telnet: Option<TelnetConfig>,
    /// Automated Expect-style login / prompt rules (responses stored encrypted in vault).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub expect_rules: Vec<ExpectRule>,
}

impl SessionProfile {
    pub fn new(name: impl Into<String>, protocol: ProtocolKind, host: impl Into<String>) -> Self {
        let host = host.into();
        let port = protocol.default_port().unwrap_or(0);
        let serial = (protocol == ProtocolKind::Serial).then(|| SerialConfig::new(host.clone()));
        let telnet = (protocol == ProtocolKind::Telnet)
            .then(|| TelnetConfig::new(host.clone()).with_port(port));
        Self {
            id: new_session_id(),
            name: name.into(),
            protocol,
            folder: Vec::new(),
            tags: Vec::new(),
            tab_color: None,
            host,
            port,
            username: None,
            auth: AuthMethod::Agent,
            jump_hosts: Vec::new(),
            port_forwards: Vec::new(),
            forward_agent: false,
            keepalive_interval_secs: None,
            serial,
            telnet,
            expect_rules: Vec::new(),
        }
    }

    /// Resolve effective [`SerialConfig`], backfilling `port_name` from `host` for legacy/imported profiles.
    pub fn effective_serial_config(&self) -> SerialConfig {
        let mut cfg = self.serial.clone().unwrap_or_default();
        if cfg.port_name.trim().is_empty() && !self.host.trim().is_empty() {
            cfg.port_name = self.host.trim().to_owned();
        }
        cfg
    }

    /// Resolve effective [`TelnetConfig`], backfilling `host`/`port` for legacy/imported profiles.
    pub fn effective_telnet_config(&self) -> TelnetConfig {
        let mut cfg = self.telnet.clone().unwrap_or_else(|| TelnetConfig {
            host: self.host.clone(),
            port: if self.port > 0 {
                self.port
            } else {
                DEFAULT_TELNET_PORT
            },
            term_type: None,
        });
        if cfg.host.trim().is_empty() && !self.host.trim().is_empty() {
            cfg.host = self.host.trim().to_owned();
        }
        if cfg.port == 0 {
            cfg.port = if self.port > 0 {
                self.port
            } else {
                DEFAULT_TELNET_PORT
            };
        }
        cfg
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
            serial: None,
            telnet: None,
            expect_rules: Vec::new(),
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
        assert_eq!(decoded.serial, None);
        assert_eq!(decoded.telnet, None);
        assert!(decoded.expect_rules.is_empty());
    }

    #[test]
    fn expect_rule_redacts_response_and_omits_plaintext_in_json() {
        let mut profile = SessionProfile::new("auto-login", ProtocolKind::Ssh, "10.0.0.2");
        let secret_val = "s3cr3t-login-pw";
        profile.expect_rules.push(
            ExpectRule::new("Password:", secret_val)
                .with_regex(false)
                .with_delay_ms(50)
                .with_once(true)
                .with_send_newline(true),
        );

        let debug_str = format!("{profile:?}");
        assert!(!debug_str.contains(secret_val));
        assert!(debug_str.contains("[REDACTED]"));

        let json = serde_json::to_string(&profile).expect("serialize profile with expect rules");
        assert!(!json.contains(secret_val));
        let decoded: SessionProfile = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(decoded.expect_rules.len(), 1);
        assert_eq!(decoded.expect_rules[0].pattern, "Password:");
        assert!(decoded.expect_rules[0].has_stored_response);
        assert!(decoded.expect_rules[0].response.is_empty());
    }

    #[test]
    fn recording_and_zmodem_progress_types_behave_cleanly() {
        assert_eq!(RecordingFormat::PlainText.file_extension(), "log");
        assert_eq!(RecordingFormat::AsciinemaV2.file_extension(), "cast");

        let meta = RecordingMetadata {
            format: RecordingFormat::AsciinemaV2,
            path: PathBuf::from("/tmp/demo.cast"),
            title: Some("prod-web".to_owned()),
            width: 120,
            height: 40,
            started_at_unix_secs: 1_700_000_000,
        };
        let meta_json = serde_json::to_string(&meta).expect("serialize metadata");
        let meta_dec: RecordingMetadata = serde_json::from_str(&meta_json).expect("deserialize");
        assert_eq!(meta_dec, meta);

        let prog = ZmodemProgress {
            direction: ZmodemDirection::Receive,
            file_name: "archive.tar.gz".to_owned(),
            bytes_transferred: 512,
            total_bytes: Some(1024),
            state: ZmodemState::Transferring,
        };
        assert_eq!(prog.fraction(), Some(0.5));

        let unknown = ZmodemProgress {
            direction: ZmodemDirection::Send,
            file_name: "a.bin".to_owned(),
            bytes_transferred: 100,
            total_bytes: None,
            state: ZmodemState::Negotiating,
        };
        assert_eq!(unknown.fraction(), None);
    }

    #[test]
    fn serial_and_telnet_configs_default_round_trip_and_fallback() {
        let default_serial: SerialConfig =
            serde_json::from_str("{}").expect("deserialize default serial config");
        assert_eq!(default_serial.port_name, "");
        assert_eq!(default_serial.baud_rate, DEFAULT_SERIAL_BAUD_RATE);
        assert_eq!(default_serial.data_bits, SerialDataBits::Eight);
        assert_eq!(default_serial.stop_bits, SerialStopBits::One);
        assert_eq!(default_serial.parity, SerialParity::None);
        assert_eq!(default_serial.flow_control, SerialFlowControl::None);
        assert_eq!(default_serial.summary(), "115200 8N1");

        let default_telnet: TelnetConfig =
            serde_json::from_str("{}").expect("deserialize default telnet config");
        assert_eq!(default_telnet.host, "");
        assert_eq!(default_telnet.port, DEFAULT_TELNET_PORT);
        assert_eq!(default_telnet.term_type, None);
        assert_eq!(
            default_telnet.effective_term_type(),
            DEFAULT_TELNET_TERM_TYPE
        );

        let mut serial_profile = SessionProfile::new("uart0", ProtocolKind::Serial, "/dev/ttyUSB0");
        serial_profile.serial = Some(
            SerialConfig::new("/dev/ttyUSB0")
                .with_baud_rate(9_600)
                .with_data_bits(SerialDataBits::Seven)
                .with_stop_bits(SerialStopBits::Two)
                .with_parity(SerialParity::Even)
                .with_flow_control(SerialFlowControl::Hardware),
        );
        let serial_json = serde_json::to_string(&serial_profile).expect("serialize serial profile");
        let decoded_serial: SessionProfile =
            serde_json::from_str(&serial_json).expect("deserialize serial profile");
        assert_eq!(decoded_serial, serial_profile);
        assert_eq!(
            decoded_serial.effective_serial_config().summary(),
            "9600 7E2"
        );

        // Legacy/imported profile without explicit `serial`/`telnet` sub-structs backfills from host/port.
        let mut legacy_serial = SessionProfile::new("legacy-ser", ProtocolKind::Serial, "COM4");
        legacy_serial.serial = None;
        assert_eq!(legacy_serial.effective_serial_config().port_name, "COM4");
        assert_eq!(legacy_serial.effective_serial_config().baud_rate, 115_200);

        let mut legacy_telnet =
            SessionProfile::new("legacy-tel", ProtocolKind::Telnet, "switch.corp");
        legacy_telnet.telnet = None;
        legacy_telnet.port = 2323;
        let eff_telnet = legacy_telnet.effective_telnet_config();
        assert_eq!(eff_telnet.host, "switch.corp");
        assert_eq!(eff_telnet.port, 2323);
        assert_eq!(eff_telnet.effective_term_type(), "xterm-256color");

        let mut custom_telnet =
            SessionProfile::new("vt100-tel", ProtocolKind::Telnet, "bbs.example.org");
        custom_telnet.telnet = Some(
            TelnetConfig::new("bbs.example.org")
                .with_port(23)
                .with_term_type("vt100"),
        );
        let telnet_json = serde_json::to_string(&custom_telnet).expect("serialize telnet profile");
        let decoded_telnet: SessionProfile =
            serde_json::from_str(&telnet_json).expect("deserialize telnet profile");
        assert_eq!(decoded_telnet, custom_telnet);
        assert_eq!(
            decoded_telnet
                .effective_telnet_config()
                .effective_term_type(),
            "vt100"
        );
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
