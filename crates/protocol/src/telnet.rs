//! Pure-Rust async Telnet transport (`tokio::net::TcpStream`) with streaming IAC state machine
//! implementing RFC 854 / 855 / 1073 (NAWS) / 1091 (TTYPE).

use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use core_types::{
    Bytes, ConnectionState, SessionEvent, SessionTransport, TelnetConfig, TerminalSize,
    TransportError, TransportResult, async_trait,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    sync::{Notify, mpsc},
};

use crate::local_pty::SessionEventReceiver;

const EVENT_CHANNEL_CAPACITY: usize = 256;
const WRITE_CHANNEL_CAPACITY: usize = 256;
const READ_BUFFER_SIZE: usize = 16 * 1024;
const MAX_SUBNEG_LEN: usize = 4096;

/// Default TCP connect timeout for [`TelnetTransport::connect`].
pub const DEFAULT_TELNET_CONNECT_TIMEOUT: Duration = Duration::from_secs(15);

// Telnet commands (RFC 854)
pub const TELNET_IAC: u8 = 0xFF;
pub const TELNET_DONT: u8 = 0xFE;
pub const TELNET_DO: u8 = 0xFD;
pub const TELNET_WONT: u8 = 0xFC;
pub const TELNET_WILL: u8 = 0xFB;
pub const TELNET_SB: u8 = 0xFA;
pub const TELNET_GA: u8 = 0xF9;
pub const TELNET_EL: u8 = 0xF8;
pub const TELNET_EC: u8 = 0xF7;
pub const TELNET_AYT: u8 = 0xF6;
pub const TELNET_AO: u8 = 0xF5;
pub const TELNET_IP: u8 = 0xF4;
pub const TELNET_BRK: u8 = 0xF3;
pub const TELNET_DM: u8 = 0xF2;
pub const TELNET_NOP: u8 = 0xF1;
pub const TELNET_SE: u8 = 0xF0;

// Negotiated Telnet options (RFC 857 / 858 / 1073 / 1091)
pub const OPT_ECHO: u8 = 1;
pub const OPT_SGA: u8 = 3;
pub const OPT_TTYPE: u8 = 24;
pub const OPT_NAWS: u8 = 31;

const TTYPE_IS: u8 = 0;
const TTYPE_SEND: u8 = 1;

/// Escape raw outbound payload bytes by doubling `0xFF` (`IAC`) per RFC 854.
pub fn escape_telnet_data(data: &[u8]) -> Vec<u8> {
    let extra = data.iter().filter(|&&b| b == TELNET_IAC).count();
    if extra == 0 {
        return data.to_vec();
    }
    let mut out = Vec::with_capacity(data.len() + extra);
    for &byte in data {
        out.push(byte);
        if byte == TELNET_IAC {
            out.push(TELNET_IAC);
        }
    }
    out
}

/// Encode a `NAWS` (`IAC SB 31 <width-be> <height-be> IAC SE`) subnegotiation frame with `0xFF` escaping.
pub fn encode_naws_subnegotiation(size: TerminalSize) -> Vec<u8> {
    let cols = size.cols.max(1).to_be_bytes();
    let rows = size.rows.max(1).to_be_bytes();
    let mut frame = Vec::with_capacity(13);
    frame.extend_from_slice(&[TELNET_IAC, TELNET_SB, OPT_NAWS]);
    for byte in [cols[0], cols[1], rows[0], rows[1]] {
        frame.push(byte);
        if byte == TELNET_IAC {
            frame.push(TELNET_IAC);
        }
    }
    frame.extend_from_slice(&[TELNET_IAC, TELNET_SE]);
    frame
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ParseState {
    Data,
    Iac,
    Negotiate(u8),
    Subnegotiation,
    SubnegotiationIac,
}

/// Result produced by feeding a chunk into [`TelnetParser`].
#[derive(Debug, Default, PartialEq, Eq)]
pub struct TelnetParseOutput {
    /// Clean terminal payload bytes (with Telnet commands removed and `IAC IAC` unescaped).
    pub data: Vec<u8>,
    /// Outbound Telnet negotiation / subnegotiation replies to write back to the socket.
    pub replies: Vec<u8>,
}

/// Streaming Telnet IAC state machine resilient to split TCP reads.
#[derive(Debug)]
pub struct TelnetParser {
    state: ParseState,
    remote_enabled: [bool; 256],
    local_enabled: [bool; 256],
    term_type: String,
    window_size: TerminalSize,
    sb_buf: Vec<u8>,
}

impl TelnetParser {
    /// Construct a parser advertising `term_type` for `TTYPE` and `window_size` for `NAWS`.
    pub fn new(term_type: impl Into<String>, window_size: TerminalSize) -> Self {
        let term = term_type.into();
        let term_type = if term.trim().is_empty() {
            core_types::DEFAULT_TELNET_TERM_TYPE.to_owned()
        } else {
            term.trim().to_owned()
        };
        Self {
            state: ParseState::Data,
            remote_enabled: [false; 256],
            local_enabled: [false; 256],
            term_type,
            window_size,
            sb_buf: Vec::new(),
        }
    }

    pub fn set_window_size(&mut self, size: TerminalSize) {
        self.window_size = size;
    }

    pub fn naws_enabled(&self) -> bool {
        self.local_enabled[OPT_NAWS as usize]
    }

    /// Feed raw socket bytes and extract terminal output bytes plus any negotiation replies.
    pub fn feed(&mut self, input: &[u8]) -> TelnetParseOutput {
        let mut out = TelnetParseOutput {
            data: Vec::with_capacity(input.len()),
            replies: Vec::new(),
        };

        for &byte in input {
            match self.state {
                ParseState::Data => {
                    if byte == TELNET_IAC {
                        self.state = ParseState::Iac;
                    } else {
                        out.data.push(byte);
                    }
                }
                ParseState::Iac => match byte {
                    TELNET_IAC => {
                        out.data.push(TELNET_IAC);
                        self.state = ParseState::Data;
                    }
                    TELNET_WILL | TELNET_WONT | TELNET_DO | TELNET_DONT => {
                        self.state = ParseState::Negotiate(byte);
                    }
                    TELNET_SB => {
                        self.sb_buf.clear();
                        self.state = ParseState::Subnegotiation;
                    }
                    // Single-byte Telnet commands (NOP, DM, BRK, IP, AO, AYT, EC, EL, GA, SE)
                    _ => {
                        self.state = ParseState::Data;
                    }
                },
                ParseState::Negotiate(cmd) => {
                    self.handle_negotiation(cmd, byte, &mut out.replies);
                    self.state = ParseState::Data;
                }
                ParseState::Subnegotiation => {
                    if byte == TELNET_IAC {
                        self.state = ParseState::SubnegotiationIac;
                    } else if self.sb_buf.len() < MAX_SUBNEG_LEN {
                        self.sb_buf.push(byte);
                    }
                }
                ParseState::SubnegotiationIac => match byte {
                    TELNET_IAC => {
                        if self.sb_buf.len() < MAX_SUBNEG_LEN {
                            self.sb_buf.push(TELNET_IAC);
                        }
                        self.state = ParseState::Subnegotiation;
                    }
                    TELNET_SE => {
                        self.handle_subnegotiation(&mut out.replies);
                        self.sb_buf.clear();
                        self.state = ParseState::Data;
                    }
                    _ => {
                        // Unexpected command while inside subnegotiation; reset cleanly.
                        self.sb_buf.clear();
                        self.state = ParseState::Data;
                    }
                },
            }
        }

        out
    }

    fn handle_negotiation(&mut self, cmd: u8, opt: u8, replies: &mut Vec<u8>) {
        let idx = opt as usize;
        match cmd {
            TELNET_WILL => {
                if matches!(opt, OPT_ECHO | OPT_SGA) {
                    if !self.remote_enabled[idx] {
                        self.remote_enabled[idx] = true;
                        replies.extend_from_slice(&[TELNET_IAC, TELNET_DO, opt]);
                    }
                } else {
                    replies.extend_from_slice(&[TELNET_IAC, TELNET_DONT, opt]);
                }
            }
            TELNET_WONT if self.remote_enabled[idx] => {
                self.remote_enabled[idx] = false;
                replies.extend_from_slice(&[TELNET_IAC, TELNET_DONT, opt]);
            }
            TELNET_DO => {
                if matches!(opt, OPT_SGA | OPT_TTYPE | OPT_NAWS) {
                    if !self.local_enabled[idx] {
                        self.local_enabled[idx] = true;
                        replies.extend_from_slice(&[TELNET_IAC, TELNET_WILL, opt]);
                        if opt == OPT_NAWS {
                            replies
                                .extend_from_slice(&encode_naws_subnegotiation(self.window_size));
                        }
                    }
                } else {
                    replies.extend_from_slice(&[TELNET_IAC, TELNET_WONT, opt]);
                }
            }
            TELNET_DONT if self.local_enabled[idx] => {
                self.local_enabled[idx] = false;
                replies.extend_from_slice(&[TELNET_IAC, TELNET_WONT, opt]);
            }
            _ => {}
        }
    }

    fn handle_subnegotiation(&self, replies: &mut Vec<u8>) {
        if self.sb_buf.as_slice() == [OPT_TTYPE, TTYPE_SEND] {
            replies.extend_from_slice(&[TELNET_IAC, TELNET_SB, OPT_TTYPE, TTYPE_IS]);
            replies.extend_from_slice(&escape_telnet_data(self.term_type.as_bytes()));
            replies.extend_from_slice(&[TELNET_IAC, TELNET_SE]);
        }
    }
}

/// Async Telnet session implementing [`SessionTransport`] over `tokio::net::TcpStream`.
pub struct TelnetTransport {
    write_tx: Mutex<Option<mpsc::Sender<Vec<u8>>>>,
    window_size: Arc<Mutex<TerminalSize>>,
    naws_enabled: Arc<AtomicBool>,
    closed: Arc<AtomicBool>,
    shutdown_notify: Arc<Notify>,
}

impl TelnetTransport {
    /// Connect to a Telnet server using [`DEFAULT_TELNET_CONNECT_TIMEOUT`].
    pub async fn connect(
        config: TelnetConfig,
        initial_size: TerminalSize,
    ) -> TransportResult<(Self, SessionEventReceiver)> {
        Self::connect_with_timeout(config, initial_size, DEFAULT_TELNET_CONNECT_TIMEOUT).await
    }

    /// Connect to a Telnet server with an explicit TCP handshake timeout.
    pub async fn connect_with_timeout(
        config: TelnetConfig,
        initial_size: TerminalSize,
        timeout: Duration,
    ) -> TransportResult<(Self, SessionEventReceiver)> {
        let host = config.host.trim();
        if host.is_empty() {
            return Err(TransportError::Connection(
                "telnet host cannot be empty".to_owned(),
            ));
        }
        if config.port == 0 {
            return Err(TransportError::Protocol(
                "telnet port must be between 1 and 65535".to_owned(),
            ));
        }

        let stream = tokio::time::timeout(timeout, TcpStream::connect((host, config.port)))
            .await
            .map_err(|_| TransportError::Timeout)?
            .map_err(|err| {
                TransportError::Connection(format!(
                    "failed to connect to telnet://{host}:{}: {err}",
                    config.port
                ))
            })?;
        let _ = stream.set_nodelay(true);

        let (mut read_half, mut write_half) = stream.into_split();
        let (event_tx, event_rx) = mpsc::channel::<SessionEvent>(EVENT_CHANNEL_CAPACITY);
        let (write_tx, mut write_rx) = mpsc::channel::<Vec<u8>>(WRITE_CHANNEL_CAPACITY);

        let closed = Arc::new(AtomicBool::new(false));
        let shutdown_notify = Arc::new(Notify::new());
        let window_size = Arc::new(Mutex::new(initial_size));
        let naws_enabled = Arc::new(AtomicBool::new(false));

        let writer_closed = Arc::clone(&closed);
        tokio::spawn(async move {
            while let Some(chunk) = write_rx.recv().await {
                if writer_closed.load(Ordering::Acquire) {
                    break;
                }
                if write_half.write_all(&chunk).await.is_err() || write_half.flush().await.is_err()
                {
                    break;
                }
            }
            let _ = write_half.shutdown().await;
        });

        let reader_closed = Arc::clone(&closed);
        let reader_shutdown = Arc::clone(&shutdown_notify);
        let reader_size = Arc::clone(&window_size);
        let reader_naws = Arc::clone(&naws_enabled);
        let reader_write_tx = write_tx.clone();
        let term_type = config.effective_term_type().to_owned();

        tokio::spawn(async move {
            if event_tx
                .send(SessionEvent::StateChanged(ConnectionState::Connected))
                .await
                .is_err()
            {
                return;
            }

            let mut parser = TelnetParser::new(term_type, initial_size);
            let mut buf = vec![0u8; READ_BUFFER_SIZE];
            let mut read_error = None;

            loop {
                if reader_closed.load(Ordering::Acquire) {
                    break;
                }
                tokio::select! {
                    _ = reader_shutdown.notified() => break,
                    read_res = read_half.read(&mut buf) => {
                        match read_res {
                            Ok(0) => break,
                            Ok(n) => {
                                let latest_size = *reader_size.lock().unwrap_or_else(|e| e.into_inner());
                                parser.set_window_size(latest_size);
                                let parsed = parser.feed(&buf[..n]);
                                reader_naws.store(parser.naws_enabled(), Ordering::Release);

                                if !parsed.replies.is_empty()
                                    && reader_write_tx.send(parsed.replies).await.is_err()
                                {
                                    break;
                                }
                                if !parsed.data.is_empty()
                                    && event_tx
                                        .send(SessionEvent::Output(Bytes::from(parsed.data)))
                                        .await
                                        .is_err()
                                {
                                    break;
                                }
                            }
                            Err(err) => {
                                read_error = Some(err);
                                break;
                            }
                        }
                    }
                }
            }

            let reason = if reader_closed.load(Ordering::Acquire) {
                "closed by client".to_owned()
            } else if let Some(err) = read_error {
                format!("telnet read error: {err}")
            } else {
                "remote host closed connection".to_owned()
            };

            let _ = event_tx
                .send(SessionEvent::StateChanged(ConnectionState::Disconnected {
                    reason,
                }))
                .await;
        });

        Ok((
            Self {
                write_tx: Mutex::new(Some(write_tx)),
                window_size,
                naws_enabled,
                closed,
                shutdown_notify,
            },
            SessionEventReceiver::new(event_rx),
        ))
    }

    fn shutdown_sync(&self) {
        if self.closed.swap(true, Ordering::AcqRel) {
            return;
        }
        if let Ok(mut tx) = self.write_tx.lock() {
            *tx = None;
        } else if let Err(poisoned) = self.write_tx.lock() {
            *poisoned.into_inner() = None;
        }
        self.shutdown_notify.notify_waiters();
    }
}

impl Drop for TelnetTransport {
    fn drop(&mut self) {
        self.shutdown_sync();
    }
}

#[async_trait]
impl SessionTransport for TelnetTransport {
    async fn send_input(&self, data: Bytes) -> TransportResult<()> {
        if self.closed.load(Ordering::Acquire) {
            return Err(TransportError::Closed);
        }
        if data.is_empty() {
            return Ok(());
        }

        let tx = self
            .write_tx
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            .ok_or(TransportError::Closed)?;

        tx.send(escape_telnet_data(&data))
            .await
            .map_err(|_| TransportError::Closed)
    }

    async fn resize(&self, size: TerminalSize) -> TransportResult<()> {
        if self.closed.load(Ordering::Acquire) {
            return Err(TransportError::Closed);
        }
        *self.window_size.lock().unwrap_or_else(|e| e.into_inner()) = size;
        if self.naws_enabled.load(Ordering::Acquire) {
            let tx = self
                .write_tx
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone()
                .ok_or(TransportError::Closed)?;
            tx.send(encode_naws_subnegotiation(size))
                .await
                .map_err(|_| TransportError::Closed)?;
        }
        Ok(())
    }

    async fn open_sftp(&self) -> TransportResult<Option<Box<dyn core_types::SftpClient>>> {
        Ok(None)
    }

    async fn exec_oneshot(&self, _cmd: &str) -> TransportResult<String> {
        Err(TransportError::Unsupported(
            "telnet transport does not support exec_oneshot",
        ))
    }

    async fn close(&self) -> TransportResult<()> {
        self.shutdown_sync();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use tokio::net::TcpListener;

    use super::*;

    #[test]
    fn telnet_parser_handles_split_iac_escaping_and_subnegotiation() {
        let mut parser = TelnetParser::new("xterm-256color", TerminalSize::new(80, 24));

        // Split IAC IAC across reads -> single literal 0xFF byte
        let first = parser.feed(&[b'A', TELNET_IAC]);
        assert_eq!(first.data, b"A");
        assert!(first.replies.is_empty());

        let second = parser.feed(&[TELNET_IAC, b'B']);
        assert_eq!(second.data, b"\xFFB");
        assert!(second.replies.is_empty());

        // Split TTYPE SEND subnegotiation byte-by-byte, including embedded IAC IAC before IAC SE
        let seq = [
            TELNET_IAC, TELNET_SB, OPT_TTYPE, TTYPE_SEND, TELNET_IAC, TELNET_SE,
        ];
        let mut replies = Vec::new();
        for chunk in seq.chunks(1) {
            let out = parser.feed(chunk);
            assert!(out.data.is_empty());
            replies.extend_from_slice(&out.replies);
        }
        let mut expected_ttype = vec![TELNET_IAC, TELNET_SB, OPT_TTYPE, TTYPE_IS];
        expected_ttype.extend_from_slice(b"xterm-256color");
        expected_ttype.extend_from_slice(&[TELNET_IAC, TELNET_SE]);
        assert_eq!(replies, expected_ttype);

        // Escaped IAC inside subnegotiation must not prematurely terminate SB
        let mut bad_sb = Vec::new();
        let mut combined = vec![
            TELNET_IAC, TELNET_SB, 99, TELNET_IAC, TELNET_IAC, 1, TELNET_IAC, TELNET_SE, b'Z',
        ];
        for byte in combined.drain(..) {
            let out = parser.feed(&[byte]);
            bad_sb.extend_from_slice(&out.data);
        }
        assert_eq!(bad_sb, b"Z");
    }

    #[test]
    fn telnet_parser_negotiates_supported_and_declines_unsupported_without_loops() {
        let mut parser = TelnetParser::new("vt220", TerminalSize::new(100, 35));

        let out = parser.feed(&[
            TELNET_IAC,
            TELNET_WILL,
            OPT_ECHO,
            TELNET_IAC,
            TELNET_WILL,
            OPT_SGA,
            TELNET_IAC,
            TELNET_DO,
            OPT_TTYPE,
            TELNET_IAC,
            TELNET_DO,
            OPT_NAWS,
            TELNET_IAC,
            TELNET_WILL,
            99,
            TELNET_IAC,
            TELNET_DO,
            34,
        ]);
        assert!(out.data.is_empty());
        assert!(parser.naws_enabled());

        let mut expected = vec![
            TELNET_IAC,
            TELNET_DO,
            OPT_ECHO,
            TELNET_IAC,
            TELNET_DO,
            OPT_SGA,
            TELNET_IAC,
            TELNET_WILL,
            OPT_TTYPE,
            TELNET_IAC,
            TELNET_WILL,
            OPT_NAWS,
        ];
        expected.extend_from_slice(&encode_naws_subnegotiation(TerminalSize::new(100, 35)));
        expected.extend_from_slice(&[TELNET_IAC, TELNET_DONT, 99, TELNET_IAC, TELNET_WONT, 34]);
        assert_eq!(out.replies, expected);

        // Re-receiving already negotiated WILL/DO must emit zero duplicate replies.
        let repeat = parser.feed(&[
            TELNET_IAC,
            TELNET_WILL,
            OPT_ECHO,
            TELNET_IAC,
            TELNET_DO,
            OPT_NAWS,
        ]);
        assert!(repeat.replies.is_empty());

        // WONT / DONT clears enabled state cleanly.
        let disable = parser.feed(&[
            TELNET_IAC,
            TELNET_WONT,
            OPT_ECHO,
            TELNET_IAC,
            TELNET_DONT,
            OPT_NAWS,
        ]);
        assert_eq!(
            disable.replies,
            vec![
                TELNET_IAC,
                TELNET_DONT,
                OPT_ECHO,
                TELNET_IAC,
                TELNET_WONT,
                OPT_NAWS
            ]
        );
        assert!(!parser.naws_enabled());
    }

    #[test]
    fn telnet_escaping_and_naws_255_encoding() {
        assert_eq!(
            escape_telnet_data(&[0x41, 0xFF, 0x42, 0xFF]),
            vec![0x41, 0xFF, 0xFF, 0x42, 0xFF, 0xFF]
        );
        assert_eq!(
            encode_naws_subnegotiation(TerminalSize::new(255, 255)),
            vec![
                TELNET_IAC, TELNET_SB, OPT_NAWS, 0x00, 0xFF, 0xFF, 0x00, 0xFF, 0xFF, TELNET_IAC,
                TELNET_SE,
            ]
        );
    }

    #[tokio::test]
    async fn telnet_transport_validates_config_and_negotiates_with_mock_server() {
        assert!(matches!(
            TelnetTransport::connect(TelnetConfig::default(), TerminalSize::default()).await,
            Err(TransportError::Connection(_))
        ));
        assert!(matches!(
            TelnetTransport::connect(
                TelnetConfig::new("127.0.0.1").with_port(0),
                TerminalSize::default()
            )
            .await,
            Err(TransportError::Protocol(_))
        ));

        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind loopback telnet mock");
        let addr = listener.local_addr().expect("local addr");

        let server_task = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.expect("accept client");

            // Send initial negotiations + TTYPE SEND + greeting containing escaped 0xFF.
            let mut handshake = vec![
                TELNET_IAC,
                TELNET_WILL,
                OPT_ECHO,
                TELNET_IAC,
                TELNET_WILL,
                OPT_SGA,
                TELNET_IAC,
                TELNET_DO,
                OPT_SGA,
                TELNET_IAC,
                TELNET_DO,
                OPT_TTYPE,
                TELNET_IAC,
                TELNET_DO,
                OPT_NAWS,
                TELNET_IAC,
                TELNET_DO,
                34,
                TELNET_IAC,
                TELNET_SB,
                OPT_TTYPE,
                TTYPE_SEND,
                TELNET_IAC,
                TELNET_SE,
            ];
            handshake.extend_from_slice(b"HELLO");
            handshake.extend_from_slice(&[TELNET_IAC, TELNET_IAC]);
            handshake.extend_from_slice(b"\r\n");
            socket.write_all(&handshake).await.expect("write handshake");
            socket.flush().await.expect("flush handshake");

            // Read negotiation replies + initial NAWS + TTYPE IS + resized NAWS + client payload
            let mut received = Vec::new();
            let mut buf = [0u8; 256];
            let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
            while tokio::time::Instant::now() < deadline {
                if let Ok(Ok(n)) =
                    tokio::time::timeout(Duration::from_millis(200), socket.read(&mut buf)).await
                {
                    if n == 0 {
                        break;
                    }
                    received.extend_from_slice(&buf[..n]);
                    if received
                        .windows(4)
                        .any(|w| w == [b'p', b'i', TELNET_IAC, TELNET_IAC])
                    {
                        socket.write_all(b"PONG\r\n").await.expect("echo PONG");
                        socket.flush().await.expect("flush PONG");
                        break;
                    }
                }
            }
            // Keep the server socket open until the client closes its end.
            let _ = tokio::time::timeout(Duration::from_secs(2), async {
                loop {
                    match socket.read(&mut buf).await {
                        Ok(0) | Err(_) => break,
                        Ok(_) => {}
                    }
                }
            })
            .await;
            received
        });

        let cfg = TelnetConfig::new(addr.ip().to_string())
            .with_port(addr.port())
            .with_term_type("vt100-color");
        let (transport, mut events) = TelnetTransport::connect(cfg, TerminalSize::new(80, 24))
            .await
            .expect("connect telnet mock");

        let first = tokio::time::timeout(Duration::from_secs(2), events.recv())
            .await
            .expect("connected timeout");
        assert!(matches!(
            first,
            Some(SessionEvent::StateChanged(ConnectionState::Connected))
        ));

        assert!(transport.open_sftp().await.expect("open_sftp").is_none());
        assert!(matches!(
            transport.exec_oneshot("id").await,
            Err(TransportError::Unsupported(_))
        ));

        // Wait for greeting output (proving handshake was read and NAWS is enabled)
        let mut output = Vec::new();
        tokio::time::timeout(Duration::from_secs(2), async {
            while let Some(evt) = events.recv().await {
                if let SessionEvent::Output(bytes) = evt {
                    output.extend_from_slice(&bytes);
                    if output.windows(2).any(|w| w == b"\r\n") {
                        break;
                    }
                }
            }
        })
        .await
        .expect("greeting timeout");
        assert_eq!(output, b"HELLO\xFF\r\n");

        // Trigger NAWS resize and send payload containing literal 0xFF
        transport
            .resize(TerminalSize::new(132, 43))
            .await
            .expect("resize NAWS");
        transport
            .send_input(Bytes::from_static(b"pi\xFFng\r\n"))
            .await
            .expect("send escaped input");

        // Receive server PONG
        tokio::time::timeout(Duration::from_secs(2), async {
            while let Some(evt) = events.recv().await {
                if let SessionEvent::Output(bytes) = evt {
                    output.extend_from_slice(&bytes);
                    if output.windows(4).any(|w| w == b"PONG") {
                        break;
                    }
                }
            }
        })
        .await
        .expect("pong timeout");
        assert!(String::from_utf8_lossy(&output).contains("PONG"));

        transport.close().await.expect("first close");
        transport.close().await.expect("second idempotent close");
        assert!(matches!(
            transport.send_input(Bytes::from_static(b"x")).await,
            Err(TransportError::Closed)
        ));

        let disconnected = tokio::time::timeout(Duration::from_secs(2), async {
            while let Some(evt) = events.recv().await {
                if let SessionEvent::StateChanged(ConnectionState::Disconnected { reason }) = evt {
                    return Some(reason);
                }
            }
            None
        })
        .await
        .expect("disconnected timeout");
        assert_eq!(disconnected.as_deref(), Some("closed by client"));

        let server_bytes = server_task.await.expect("server task");
        assert!(
            server_bytes
                .windows(3)
                .any(|w| w == [TELNET_IAC, TELNET_DO, OPT_ECHO])
        );
        assert!(
            server_bytes
                .windows(3)
                .any(|w| w == [TELNET_IAC, TELNET_WILL, OPT_TTYPE])
        );
        assert!(
            server_bytes
                .windows(3)
                .any(|w| w == [TELNET_IAC, TELNET_WONT, 34])
        );
        let expected_ttype = [
            TELNET_IAC, TELNET_SB, OPT_TTYPE, TTYPE_IS, b'v', b't', b'1', b'0', b'0', b'-', b'c',
            b'o', b'l', b'o', b'r', TELNET_IAC, TELNET_SE,
        ];
        assert!(
            server_bytes
                .windows(expected_ttype.len())
                .any(|w| w == expected_ttype)
        );
        let initial_naws = encode_naws_subnegotiation(TerminalSize::new(80, 24));
        assert!(
            server_bytes
                .windows(initial_naws.len())
                .any(|w| w == initial_naws.as_slice())
        );
        let resized_naws = encode_naws_subnegotiation(TerminalSize::new(132, 43));
        assert!(
            server_bytes
                .windows(resized_naws.len())
                .any(|w| w == resized_naws.as_slice())
        );
    }
}
