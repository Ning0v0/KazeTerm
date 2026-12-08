//! Cross-platform pure-Rust serial port transport backed by `serialport` (`default-features = false`).

use std::{
    io::{ErrorKind, Read, Write},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::Duration,
};

use core_types::{
    Bytes, ConnectionState, SerialConfig, SerialDataBits, SerialFlowControl, SerialParity,
    SerialStopBits, SessionEvent, SessionTransport, TerminalSize, TransportError, TransportResult,
    async_trait,
};
use serialport::{DataBits, FlowControl, Parity, SerialPortType, StopBits};
use tokio::sync::mpsc;

use crate::local_pty::SessionEventReceiver;

const EVENT_CHANNEL_CAPACITY: usize = 256;
const INPUT_CHANNEL_CAPACITY: usize = 256;
const READ_BUFFER_SIZE: usize = 16 * 1024;
const SERIAL_IO_TIMEOUT: Duration = Duration::from_millis(50);

/// Metadata for a discovered host serial device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SerialPortDescriptor {
    pub port_name: String,
    pub description: Option<String>,
}

impl SerialPortDescriptor {
    /// Human-readable label for session selectors (e.g. `"/dev/ttyUSB0 — CP2102 USB UART"`).
    pub fn display_label(&self) -> String {
        match self
            .description
            .as_deref()
            .map(str::trim)
            .filter(|d| !d.is_empty())
        {
            Some(desc) => format!("{} — {desc}", self.port_name),
            None => self.port_name.clone(),
        }
    }
}

/// Enumerate available host serial ports without pulling in `libudev` on Linux.
pub fn list_serial_ports() -> TransportResult<Vec<SerialPortDescriptor>> {
    let ports = serialport::available_ports().map_err(|err| {
        TransportError::Connection(format!("failed to enumerate serial ports: {err}"))
    })?;

    let mut descriptors: Vec<SerialPortDescriptor> = ports
        .into_iter()
        .filter(|p| !p.port_name.trim().is_empty())
        .map(|p| {
            let description = match p.port_type {
                SerialPortType::UsbPort(info) => {
                    let mut parts = Vec::new();
                    if let Some(mfg) = info
                        .manufacturer
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        parts.push(mfg.to_owned());
                    }
                    if let Some(prod) = info
                        .product
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        parts.push(prod.to_owned());
                    }
                    if parts.is_empty() {
                        Some(format!("USB {:04x}:{:04x}", info.vid, info.pid))
                    } else {
                        Some(parts.join(" "))
                    }
                }
                SerialPortType::BluetoothPort => Some("Bluetooth".to_owned()),
                SerialPortType::PciPort => Some("PCI".to_owned()),
                SerialPortType::Unknown => None,
            };
            SerialPortDescriptor {
                port_name: p.port_name,
                description,
            }
        })
        .collect();

    descriptors.sort_by(|a, b| a.port_name.cmp(&b.port_name));
    Ok(descriptors)
}

/// Validate a [`SerialConfig`] before opening hardware I/O.
pub fn validate_serial_config(config: &SerialConfig) -> TransportResult<()> {
    if config.port_name.trim().is_empty() {
        return Err(TransportError::Connection(
            "serial port path/name cannot be empty".to_owned(),
        ));
    }
    if config.baud_rate == 0 {
        return Err(TransportError::Protocol(
            "serial baud rate must be greater than zero".to_owned(),
        ));
    }
    Ok(())
}

fn map_data_bits(bits: SerialDataBits) -> DataBits {
    match bits {
        SerialDataBits::Five => DataBits::Five,
        SerialDataBits::Six => DataBits::Six,
        SerialDataBits::Seven => DataBits::Seven,
        SerialDataBits::Eight => DataBits::Eight,
    }
}

fn map_stop_bits(bits: SerialStopBits) -> StopBits {
    match bits {
        SerialStopBits::One => StopBits::One,
        SerialStopBits::Two => StopBits::Two,
    }
}

fn map_parity(parity: SerialParity) -> Parity {
    match parity {
        SerialParity::None => Parity::None,
        SerialParity::Odd => Parity::Odd,
        SerialParity::Even => Parity::Even,
    }
}

fn map_flow_control(flow: SerialFlowControl) -> FlowControl {
    match flow {
        SerialFlowControl::None => FlowControl::None,
        SerialFlowControl::Software => FlowControl::Software,
        SerialFlowControl::Hardware => FlowControl::Hardware,
    }
}

/// Serial port session implementing [`SessionTransport`].
pub struct SerialTransport {
    input_tx: Mutex<Option<mpsc::Sender<Bytes>>>,
    closed: Arc<AtomicBool>,
}

impl SerialTransport {
    /// Open a configured host serial port and start background reader/writer threads.
    pub fn open(config: SerialConfig) -> TransportResult<(Self, SessionEventReceiver)> {
        validate_serial_config(&config)?;
        let port_name = config.port_name.trim();

        let port = serialport::new(port_name, config.baud_rate)
            .data_bits(map_data_bits(config.data_bits))
            .stop_bits(map_stop_bits(config.stop_bits))
            .parity(map_parity(config.parity))
            .flow_control(map_flow_control(config.flow_control))
            .timeout(SERIAL_IO_TIMEOUT)
            .open()
            .map_err(|err| {
                TransportError::Connection(format!(
                    "failed to open serial port `{port_name}`: {err}"
                ))
            })?;

        let reader = port.try_clone().map_err(|err| {
            TransportError::Connection(format!(
                "failed to clone serial port `{port_name}` for reader: {err}"
            ))
        })?;

        Self::spawn_io_loops(reader, port)
    }

    /// Wrap an arbitrary host `Read`/`Write` pair (for tests or virtual serial pipes).
    pub fn from_io<R, W>(reader: R, writer: W) -> TransportResult<(Self, SessionEventReceiver)>
    where
        R: Read + Send + 'static,
        W: Write + Send + 'static,
    {
        Self::spawn_io_loops(reader, writer)
    }

    fn spawn_io_loops<R, W>(
        mut reader: R,
        mut writer: W,
    ) -> TransportResult<(Self, SessionEventReceiver)>
    where
        R: Read + Send + 'static,
        W: Write + Send + 'static,
    {
        let (event_tx, event_rx) = mpsc::channel::<SessionEvent>(EVENT_CHANNEL_CAPACITY);
        let (input_tx, mut input_rx) = mpsc::channel::<Bytes>(INPUT_CHANNEL_CAPACITY);
        let closed = Arc::new(AtomicBool::new(false));
        let writer_closed = Arc::clone(&closed);
        let reader_closed = Arc::clone(&closed);

        thread::Builder::new()
            .name("kazeterm-serial-writer".to_owned())
            .spawn(move || {
                while let Some(chunk) = input_rx.blocking_recv() {
                    if writer_closed.load(Ordering::Acquire) {
                        break;
                    }
                    if !write_all_retry(&mut writer, &chunk, &writer_closed) {
                        break;
                    }
                }
            })
            .map_err(TransportError::Io)?;

        thread::Builder::new()
            .name("kazeterm-serial-reader".to_owned())
            .spawn(move || {
                if event_tx
                    .blocking_send(SessionEvent::StateChanged(ConnectionState::Connected))
                    .is_err()
                {
                    return;
                }

                let mut buf = vec![0u8; READ_BUFFER_SIZE];
                let mut read_error = None;
                while !reader_closed.load(Ordering::Acquire) {
                    match reader.read(&mut buf) {
                        Ok(0) => break,
                        Ok(n) => {
                            let chunk = Bytes::copy_from_slice(&buf[..n]);
                            if event_tx.blocking_send(SessionEvent::Output(chunk)).is_err() {
                                break;
                            }
                        }
                        Err(err)
                            if matches!(
                                err.kind(),
                                ErrorKind::TimedOut
                                    | ErrorKind::Interrupted
                                    | ErrorKind::WouldBlock
                            ) =>
                        {
                            continue;
                        }
                        Err(err) => {
                            read_error = Some(err);
                            break;
                        }
                    }
                }

                let reason = if reader_closed.load(Ordering::Acquire) {
                    "closed by client".to_owned()
                } else if let Some(err) = read_error {
                    format!("serial read error: {err}")
                } else {
                    "serial port closed".to_owned()
                };

                let _ = event_tx.blocking_send(SessionEvent::StateChanged(
                    ConnectionState::Disconnected { reason },
                ));
            })
            .map_err(TransportError::Io)?;

        Ok((
            Self {
                input_tx: Mutex::new(Some(input_tx)),
                closed,
            },
            SessionEventReceiver::new(event_rx),
        ))
    }

    fn shutdown_sync(&self) {
        if self.closed.swap(true, Ordering::AcqRel) {
            return;
        }
        if let Ok(mut tx) = self.input_tx.lock() {
            *tx = None;
        } else if let Err(poisoned) = self.input_tx.lock() {
            *poisoned.into_inner() = None;
        }
    }
}

fn write_all_retry<W: Write>(writer: &mut W, mut data: &[u8], closed: &AtomicBool) -> bool {
    while !data.is_empty() {
        if closed.load(Ordering::Acquire) {
            return false;
        }
        match writer.write(data) {
            Ok(0) => return false,
            Ok(n) => data = &data[n..],
            Err(err)
                if matches!(
                    err.kind(),
                    ErrorKind::TimedOut | ErrorKind::Interrupted | ErrorKind::WouldBlock
                ) =>
            {
                continue;
            }
            Err(_) => return false,
        }
    }
    loop {
        if closed.load(Ordering::Acquire) {
            return false;
        }
        match writer.flush() {
            Ok(()) => return true,
            Err(err)
                if matches!(
                    err.kind(),
                    ErrorKind::TimedOut | ErrorKind::Interrupted | ErrorKind::WouldBlock
                ) =>
            {
                continue;
            }
            Err(_) => return false,
        }
    }
}

impl Drop for SerialTransport {
    fn drop(&mut self) {
        self.shutdown_sync();
    }
}

#[async_trait]
impl SessionTransport for SerialTransport {
    async fn send_input(&self, data: Bytes) -> TransportResult<()> {
        if self.closed.load(Ordering::Acquire) {
            return Err(TransportError::Closed);
        }
        if data.is_empty() {
            return Ok(());
        }

        let tx = self
            .input_tx
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            .ok_or(TransportError::Closed)?;

        tx.send(data).await.map_err(|_| TransportError::Closed)
    }

    async fn resize(&self, _size: TerminalSize) -> TransportResult<()> {
        if self.closed.load(Ordering::Acquire) {
            return Err(TransportError::Closed);
        }
        Ok(())
    }

    async fn open_sftp(&self) -> TransportResult<Option<Box<dyn core_types::SftpClient>>> {
        Ok(None)
    }

    async fn exec_oneshot(&self, _cmd: &str) -> TransportResult<String> {
        Err(TransportError::Unsupported(
            "serial transport does not support exec_oneshot",
        ))
    }

    async fn close(&self) -> TransportResult<()> {
        self.shutdown_sync();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::io;
    use std::sync::mpsc as std_mpsc;

    use super::*;

    struct PipeReader {
        rx: std_mpsc::Receiver<Vec<u8>>,
        buf: VecDeque<u8>,
    }

    impl Read for PipeReader {
        fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
            if self.buf.is_empty() {
                match self.rx.recv_timeout(Duration::from_millis(25)) {
                    Ok(chunk) if chunk.is_empty() => return Ok(0),
                    Ok(chunk) => self.buf.extend(chunk),
                    Err(std_mpsc::RecvTimeoutError::Timeout) => {
                        return Err(io::Error::new(ErrorKind::TimedOut, "timed out"));
                    }
                    Err(std_mpsc::RecvTimeoutError::Disconnected) => return Ok(0),
                }
            }
            let n = out.len().min(self.buf.len());
            for byte in out.iter_mut().take(n) {
                *byte = self.buf.pop_front().expect("checked length");
            }
            Ok(n)
        }
    }

    struct PipeWriter {
        tx: std_mpsc::Sender<Vec<u8>>,
    }

    impl Write for PipeWriter {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.tx
                .send(buf.to_vec())
                .map_err(|_| io::Error::new(ErrorKind::BrokenPipe, "pipe closed"))?;
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn serial_config_validation_and_descriptor_labels() {
        assert!(matches!(
            validate_serial_config(&SerialConfig::default()),
            Err(TransportError::Connection(_))
        ));
        assert!(matches!(
            validate_serial_config(&SerialConfig::new("   ")),
            Err(TransportError::Connection(_))
        ));
        assert!(matches!(
            validate_serial_config(&SerialConfig::new("/dev/ttyUSB0").with_baud_rate(0)),
            Err(TransportError::Protocol(_))
        ));
        assert!(validate_serial_config(&SerialConfig::new("COM3").with_baud_rate(115_200)).is_ok());

        let with_desc = SerialPortDescriptor {
            port_name: "/dev/ttyUSB0".to_owned(),
            description: Some("FTDI USB Serial".to_owned()),
        };
        assert_eq!(with_desc.display_label(), "/dev/ttyUSB0 — FTDI USB Serial");

        let bare = SerialPortDescriptor {
            port_name: "COM1".to_owned(),
            description: None,
        };
        assert_eq!(bare.display_label(), "COM1");
    }

    #[test]
    fn list_serial_ports_returns_sorted_non_empty_entries() {
        if let Ok(ports) = list_serial_ports() {
            assert!(ports.iter().all(|p| !p.port_name.trim().is_empty()));
            assert!(ports.windows(2).all(|w| w[0].port_name <= w[1].port_name));
        }
    }

    #[test]
    fn opening_nonexistent_serial_port_returns_connection_error() {
        let cfg = SerialConfig::new("/dev/kazeterm_nonexistent_serial_port_9999");
        let err = SerialTransport::open(cfg)
            .err()
            .expect("nonexistent port must fail");
        assert!(matches!(err, TransportError::Connection(_)));
    }

    #[tokio::test]
    async fn serial_transport_lifecycle_io_and_idempotent_close() {
        let (in_tx, in_rx) = std_mpsc::channel::<Vec<u8>>();
        let (out_tx, out_rx) = std_mpsc::channel::<Vec<u8>>();

        let (transport, mut events) = SerialTransport::spawn_io_loops(
            PipeReader {
                rx: in_rx,
                buf: VecDeque::new(),
            },
            PipeWriter { tx: out_tx },
        )
        .expect("spawn serial io loops");

        let first = tokio::time::timeout(Duration::from_secs(2), events.recv())
            .await
            .expect("connected timeout");
        assert!(matches!(
            first,
            Some(SessionEvent::StateChanged(ConnectionState::Connected))
        ));

        assert!(transport.open_sftp().await.expect("open_sftp").is_none());
        transport
            .resize(TerminalSize::new(120, 40))
            .await
            .expect("resize is a clean no-op");
        assert!(matches!(
            transport.exec_oneshot("uname").await,
            Err(TransportError::Unsupported(_))
        ));

        transport
            .send_input(Bytes::from_static(b"AT\r\n"))
            .await
            .expect("send serial input");
        let written =
            tokio::task::spawn_blocking(move || out_rx.recv_timeout(Duration::from_secs(2)))
                .await
                .expect("join")
                .expect("writer received bytes");
        assert_eq!(written, b"AT\r\n");

        in_tx.send(b"OK\r\n".to_vec()).expect("inject rx");
        let recv_evt = tokio::time::timeout(Duration::from_secs(2), events.recv())
            .await
            .expect("output timeout");
        match recv_evt {
            Some(SessionEvent::Output(bytes)) => assert_eq!(&bytes[..], b"OK\r\n"),
            other => panic!("expected Output, got {other:?}"),
        }

        transport.close().await.expect("first close");
        transport.close().await.expect("second idempotent close");

        assert!(matches!(
            transport.send_input(Bytes::from_static(b"x")).await,
            Err(TransportError::Closed)
        ));
        assert!(matches!(
            transport.resize(TerminalSize::new(80, 24)).await,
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
    }
}
