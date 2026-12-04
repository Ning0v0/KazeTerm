//! Cross-platform local pseudo-terminal transport backed by `portable-pty`.

#[cfg(unix)]
use std::path::Path;
use std::{
    io::{ErrorKind, Read, Write},
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
};

use core_types::{
    Bytes, ConnectionState, SessionEvent, SessionTransport, TerminalSize, TransportError,
    TransportResult, async_trait,
};
use portable_pty::{ChildKiller, CommandBuilder, MasterPty, PtySize, native_pty_system};
use tokio::sync::mpsc;

const EVENT_CHANNEL_CAPACITY: usize = 256;
const INPUT_CHANNEL_CAPACITY: usize = 256;
const READ_BUFFER_SIZE: usize = 16 * 1024;

/// Bounded receiver for runtime [`SessionEvent`]s emitted by a local PTY session.
pub struct SessionEventReceiver {
    rx: mpsc::Receiver<SessionEvent>,
}

impl SessionEventReceiver {
    /// Wrap a bounded session event receiver channel.
    pub(crate) fn new(rx: mpsc::Receiver<SessionEvent>) -> Self {
        Self { rx }
    }

    /// Receive the next event, or `None` once the session has terminated and drained.
    pub async fn recv(&mut self) -> Option<SessionEvent> {
        self.rx.recv().await
    }

    /// Attempt a non-blocking event read.
    pub fn try_recv(&mut self) -> Result<SessionEvent, mpsc::error::TryRecvError> {
        self.rx.try_recv()
    }

    /// Close the receiving half of the event channel.
    pub fn close(&mut self) {
        self.rx.close();
    }
}

/// Configuration for spawning a [`LocalPtyTransport`] session.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LocalPtyConfig {
    /// Explicit shell or command executable. When `None`, auto-detects the OS default shell.
    pub program: Option<String>,
    /// Command-line arguments passed to the spawned program.
    pub args: Vec<String>,
    /// Optional initial working directory.
    pub cwd: Option<PathBuf>,
    /// Extra environment variables (applied after default `TERM` and `COLORTERM`).
    pub env: Vec<(String, String)>,
    /// Initial terminal dimensions.
    pub size: TerminalSize,
}

impl LocalPtyConfig {
    /// Create a default configuration (`80x24`, auto-detected OS shell).
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_program(mut self, program: impl Into<String>) -> Self {
        self.program = Some(program.into());
        self
    }

    pub fn with_args<I, S>(mut self, args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.args = args.into_iter().map(Into::into).collect();
        self
    }

    pub fn with_cwd(mut self, cwd: impl Into<PathBuf>) -> Self {
        self.cwd = Some(cwd.into());
        self
    }

    pub fn with_env(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.env.push((key.into(), value.into()));
        self
    }

    pub fn with_size(mut self, size: TerminalSize) -> Self {
        self.size = size;
        self
    }

    /// Resolve the executable path/name, falling back to the OS default shell when `program` is unset.
    pub fn resolve_shell(&self) -> String {
        if let Some(program) = self.program.as_deref().filter(|p| !p.is_empty()) {
            return program.to_owned();
        }
        default_shell()
    }
}

#[cfg(unix)]
fn default_shell() -> String {
    if let Ok(shell) = std::env::var("SHELL")
        && !shell.is_empty()
    {
        return shell;
    }

    let preferred = if cfg!(target_os = "macos") {
        "/bin/zsh"
    } else {
        "/bin/bash"
    };
    if Path::new(preferred).exists() {
        preferred.to_owned()
    } else {
        "/bin/sh".to_owned()
    }
}

#[cfg(windows)]
fn default_shell() -> String {
    for candidate in ["pwsh.exe", "powershell.exe"] {
        if let Some(found) = find_in_path(candidate) {
            return found;
        }
    }
    if let Ok(comspec) = std::env::var("COMSPEC")
        && !comspec.is_empty()
    {
        return comspec;
    }
    "cmd.exe".to_owned()
}

#[cfg(windows)]
fn find_in_path(exe: &str) -> Option<String> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(exe);
        if candidate.is_file() {
            return Some(candidate.to_string_lossy().into_owned());
        }
    }
    None
}

fn to_pty_size(size: TerminalSize) -> PtySize {
    let cols = size.cols.max(1);
    let rows = size.rows.max(1);
    PtySize {
        rows,
        cols,
        pixel_width: size.cell_width.saturating_mul(cols),
        pixel_height: size.cell_height.saturating_mul(rows),
    }
}

/// Local PTY session implementing [`SessionTransport`] over `portable-pty`.
pub struct LocalPtyTransport {
    master: Arc<Mutex<Option<Box<dyn MasterPty + Send>>>>,
    input_tx: Mutex<Option<mpsc::Sender<Bytes>>>,
    killer: Mutex<Option<Box<dyn ChildKiller + Send + Sync>>>,
    closed: Arc<AtomicBool>,
}

impl LocalPtyTransport {
    /// Spawn a local pseudo-terminal process and return the transport plus its event receiver.
    pub fn spawn(config: LocalPtyConfig) -> TransportResult<(Self, SessionEventReceiver)> {
        let pty_system = native_pty_system();
        let pair = pty_system
            .openpty(to_pty_size(config.size))
            .map_err(|err| {
                TransportError::Connection(format!("failed to open local PTY: {err}"))
            })?;

        let shell = config.resolve_shell();
        let mut cmd = CommandBuilder::new(&shell);
        if !config.args.is_empty() {
            cmd.args(&config.args);
        }
        if let Some(cwd) = &config.cwd {
            cmd.cwd(cwd);
        }
        cmd.env("TERM", "xterm-256color");
        cmd.env("COLORTERM", "truecolor");
        for (key, value) in &config.env {
            cmd.env(key, value);
        }

        let mut child = pair.slave.spawn_command(cmd).map_err(|err| {
            TransportError::Connection(format!("failed to spawn `{shell}` in PTY: {err}"))
        })?;

        // Drop the slave handle immediately after spawning so Unix PTYs observe EOF on child exit.
        drop(pair.slave);

        let killer = child.clone_killer();
        let mut writer_spawn_killer = child.clone_killer();
        let mut reader_spawn_killer = child.clone_killer();
        let mut reader = pair.master.try_clone_reader().map_err(|err| {
            let _ = child.kill();
            let _ = child.wait();
            TransportError::Connection(format!("failed to clone PTY reader: {err}"))
        })?;
        let mut writer = pair.master.take_writer().map_err(|err| {
            let _ = child.kill();
            let _ = child.wait();
            TransportError::Connection(format!("failed to take PTY writer: {err}"))
        })?;

        // Keep the pseudoconsole alive in a shared slot so the Windows waiter can
        // drop it once the child exits and unblock the reader with EOF.
        let master_slot = Arc::new(Mutex::new(Some(pair.master)));
        #[cfg(unix)]
        let reader_child = Some(child);
        #[cfg(windows)]
        let mut reader_child = Some(child);
        #[cfg(windows)]
        let exit_reason = Arc::new(Mutex::new(None::<String>));
        #[cfg(windows)]
        let waiter_child = reader_child.take();

        let (event_tx, event_rx) = mpsc::channel::<SessionEvent>(EVENT_CHANNEL_CAPACITY);
        let (input_tx, mut input_rx) = mpsc::channel::<Bytes>(INPUT_CHANNEL_CAPACITY);
        let closed = Arc::new(AtomicBool::new(false));
        let reader_closed = Arc::clone(&closed);

        thread::Builder::new()
            .name("kazeterm-pty-writer".to_owned())
            .spawn(move || {
                while let Some(chunk) = input_rx.blocking_recv() {
                    if writer.write_all(&chunk).is_err() || writer.flush().is_err() {
                        break;
                    }
                }
            })
            .map_err(|err| {
                let _ = writer_spawn_killer.kill();
                TransportError::Io(err)
            })?;

        #[cfg(windows)]
        {
            let waiter_master = Arc::clone(&master_slot);
            let waiter_reason = Arc::clone(&exit_reason);
            let waiter_closed = Arc::clone(&closed);
            let mut waiter_child = waiter_child.expect("Windows waiter requires a child process");
            let mut waiter_spawn_killer = waiter_child.clone_killer();
            thread::Builder::new()
                .name("kazeterm-pty-waiter".to_owned())
                .spawn(move || {
                    let reason = match waiter_child.wait() {
                        Ok(status) => {
                            if waiter_closed.load(Ordering::Acquire) {
                                "closed by client".to_owned()
                            } else if status.success() {
                                "process exited normally".to_owned()
                            } else if let Some(signal) = status.signal() {
                                format!("process terminated by signal {signal}")
                            } else {
                                format!("process exited with status {}", status.exit_code())
                            }
                        }
                        Err(err) => format!("failed to wait on child process: {err}"),
                    };
                    *waiter_reason.lock().unwrap_or_else(|e| e.into_inner()) = Some(reason);

                    // ConPTY keeps the output pipe open after the child exits. Dropping
                    // the pseudoconsole closes it so the reader observes EOF and emits
                    // `Disconnected` instead of blocking forever.
                    let master = waiter_master
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .take();
                    drop(master);
                })
                .map_err(|err| {
                    let _ = waiter_spawn_killer.kill();
                    TransportError::Io(err)
                })?;
        }

        thread::Builder::new()
            .name("kazeterm-pty-reader".to_owned())
            .spawn(move || {
                if event_tx
                    .blocking_send(SessionEvent::StateChanged(ConnectionState::Connected))
                    .is_err()
                {
                    if let Some(mut child) = reader_child {
                        let _ = child.kill();
                        let _ = child.wait();
                    }
                    return;
                }

                let mut buf = vec![0u8; READ_BUFFER_SIZE];
                let mut read_error = None;
                loop {
                    match reader.read(&mut buf) {
                        Ok(0) => break,
                        Ok(n) => {
                            let chunk = Bytes::copy_from_slice(&buf[..n]);
                            if event_tx.blocking_send(SessionEvent::Output(chunk)).is_err() {
                                break;
                            }
                        }
                        Err(err) if err.kind() == ErrorKind::Interrupted => continue,
                        Err(err) => {
                            read_error = Some(err);
                            break;
                        }
                    }
                }

                #[cfg(unix)]
                let reason = {
                    let Some(mut child) = reader_child else {
                        return;
                    };
                    if reader_closed.load(Ordering::Acquire) {
                        let _ = child.kill();
                    }

                    match child.wait() {
                        Ok(status) => {
                            if reader_closed.load(Ordering::Acquire) {
                                "closed by client".to_owned()
                            } else if status.success() {
                                "process exited normally".to_owned()
                            } else if let Some(signal) = status.signal() {
                                format!("process terminated by signal {signal}")
                            } else {
                                format!("process exited with status {}", status.exit_code())
                            }
                        }
                        Err(wait_err) => {
                            if reader_closed.load(Ordering::Acquire) {
                                "closed by client".to_owned()
                            } else if let Some(err) = read_error {
                                format!("PTY read error: {err}")
                            } else {
                                format!("failed to wait on child process: {wait_err}")
                            }
                        }
                    }
                };

                #[cfg(windows)]
                let reason = {
                    // The Windows waiter owns the child; the reader only drains output
                    // until the pseudoconsole closes and then reports the recorded reason.
                    let _ = &reader_child;
                    exit_reason
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .clone()
                        .unwrap_or_else(|| {
                            if reader_closed.load(Ordering::Acquire) {
                                "closed by client".to_owned()
                            } else if let Some(err) = read_error {
                                format!("PTY read error: {err}")
                            } else {
                                "local PTY process exited".to_owned()
                            }
                        })
                };

                let _ = event_tx.blocking_send(SessionEvent::StateChanged(
                    ConnectionState::Disconnected { reason },
                ));
            })
            .map_err(|err| {
                let _ = reader_spawn_killer.kill();
                TransportError::Io(err)
            })?;

        Ok((
            Self {
                master: master_slot,
                input_tx: Mutex::new(Some(input_tx)),
                killer: Mutex::new(Some(killer)),
                closed,
            },
            SessionEventReceiver { rx: event_rx },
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

        let killer = self.killer.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(mut killer) = killer {
            let _ = killer.kill();
        }

        let master = self.master.lock().unwrap_or_else(|e| e.into_inner()).take();
        drop(master);
    }
}

impl Drop for LocalPtyTransport {
    fn drop(&mut self) {
        self.shutdown_sync();
    }
}

#[async_trait]
impl SessionTransport for LocalPtyTransport {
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

    async fn resize(&self, size: TerminalSize) -> TransportResult<()> {
        if self.closed.load(Ordering::Acquire) {
            return Err(TransportError::Closed);
        }

        let guard = self.master.lock().unwrap_or_else(|e| e.into_inner());
        let master = guard.as_ref().ok_or(TransportError::Closed)?;
        master
            .resize(to_pty_size(size))
            .map_err(|err| TransportError::Protocol(format!("failed to resize PTY: {err}")))
    }

    async fn open_sftp(&self) -> TransportResult<Option<Box<dyn core_types::SftpClient>>> {
        Ok(None)
    }

    async fn exec_oneshot(&self, _cmd: &str) -> TransportResult<String> {
        Err(TransportError::Unsupported(
            "local PTY transport does not support exec_oneshot",
        ))
    }

    async fn close(&self) -> TransportResult<()> {
        self.shutdown_sync();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    /// ConPTY emits a cursor-position query (`ESC[6n`) during startup and blocks the
    /// child until it receives a reply. A real terminal engine answers this; these
    /// transport-level tests have no engine attached, so simulate the terminal on Windows.
    #[cfg(windows)]
    fn contains_dsr(bytes: &[u8]) -> bool {
        bytes.windows(4).any(|window| window == b"\x1b[6n")
    }

    /// Windows ConPTY startup is slower on hosted runners; allow extra headroom.
    fn pty_test_timeout() -> Duration {
        Duration::from_secs(if cfg!(windows) { 15 } else { 5 })
    }

    #[test]
    fn default_shell_resolution_and_override() {
        let default_cfg = LocalPtyConfig::default();
        assert!(!default_cfg.resolve_shell().is_empty());

        let custom_cfg = LocalPtyConfig::new().with_program("/custom/sh");
        assert_eq!(custom_cfg.resolve_shell(), "/custom/sh");
    }

    #[tokio::test]
    async fn real_pty_command_output_and_disconnect() {
        #[cfg(unix)]
        let config = LocalPtyConfig::new()
            .with_program("/bin/sh")
            .with_args(["-c", "printf 'KAZETERM_PTY_OK\\n'"]);
        #[cfg(windows)]
        let config = LocalPtyConfig::new()
            .with_program("cmd.exe")
            .with_args(["/C", "echo KAZETERM_PTY_OK"]);

        let (transport, mut events) =
            LocalPtyTransport::spawn(config).expect("spawn short-lived PTY");

        let result = tokio::time::timeout(pty_test_timeout(), async {
            let mut saw_connected = false;
            let mut saw_disconnected = false;
            let mut output = Vec::new();
            #[cfg(windows)]
            let mut replied_dsr = false;

            while let Some(event) = events.recv().await {
                match event {
                    SessionEvent::StateChanged(ConnectionState::Connected) => {
                        saw_connected = true;
                    }
                    SessionEvent::Output(bytes) => {
                        output.extend_from_slice(&bytes);
                        #[cfg(windows)]
                        if !replied_dsr && contains_dsr(&output) {
                            let _ = transport.send_input(Bytes::from_static(b"\x1b[1;1R")).await;
                            replied_dsr = true;
                        }
                    }
                    SessionEvent::StateChanged(ConnectionState::Disconnected { .. }) => {
                        saw_disconnected = true;
                        break;
                    }
                    _ => {}
                }
            }

            (
                saw_connected,
                saw_disconnected,
                String::from_utf8_lossy(&output).into_owned(),
            )
        })
        .await
        .expect("PTY output test timed out");

        transport.close().await.expect("close short-lived PTY");

        assert!(result.0, "expected Connected event");
        assert!(result.1, "expected Disconnected event");
        assert!(
            result.2.contains("KAZETERM_PTY_OK"),
            "unexpected PTY output: {:?}",
            result.2
        );
    }

    #[tokio::test]
    async fn interactive_input_resize_and_idempotent_close() {
        #[cfg(unix)]
        let config = LocalPtyConfig::new().with_program("/bin/sh");
        #[cfg(windows)]
        let config = LocalPtyConfig::new().with_program("cmd.exe");

        let (pty, mut events) = LocalPtyTransport::spawn(config).expect("spawn interactive PTY");
        let transport: Arc<dyn SessionTransport> = Arc::new(pty);

        // ConPTY blocks the child until the terminal answers its startup cursor query.
        // Drain and answer it before sending input so `cmd.exe` has actually started.
        #[cfg(windows)]
        {
            let startup = tokio::time::timeout(pty_test_timeout(), async {
                let mut seen = Vec::new();
                while let Some(event) = events.recv().await {
                    if let SessionEvent::Output(bytes) = event {
                        seen.extend_from_slice(&bytes);
                        if contains_dsr(&seen) {
                            let _ = transport.send_input(Bytes::from_static(b"\x1b[1;1R")).await;
                            return;
                        }
                    }
                }
            })
            .await;
            assert!(startup.is_ok(), "ConPTY startup DSR timed out");
        }

        assert!(transport.open_sftp().await.expect("open_sftp").is_none());
        assert!(matches!(
            transport.exec_oneshot("id").await,
            Err(TransportError::Unsupported(_))
        ));

        transport
            .resize(TerminalSize::new(100, 30))
            .await
            .expect("resize PTY");

        #[cfg(unix)]
        let cmd = Bytes::from_static(b"echo KAZETERM_INPUT_OK\n");
        #[cfg(windows)]
        let cmd = Bytes::from_static(b"echo KAZETERM_INPUT_OK\r\n");
        transport.send_input(cmd).await.expect("send input");

        let output = tokio::time::timeout(pty_test_timeout(), async {
            let mut acc = Vec::new();
            #[cfg(windows)]
            let mut replied_dsr = false;
            while let Some(event) = events.recv().await {
                if let SessionEvent::Output(bytes) = event {
                    acc.extend_from_slice(&bytes);
                    #[cfg(windows)]
                    if !replied_dsr && contains_dsr(&acc) {
                        let _ = transport.send_input(Bytes::from_static(b"\x1b[1;1R")).await;
                        replied_dsr = true;
                    }
                    if String::from_utf8_lossy(&acc).contains("KAZETERM_INPUT_OK") {
                        break;
                    }
                }
            }
            String::from_utf8_lossy(&acc).into_owned()
        })
        .await
        .expect("interactive PTY input timed out");

        assert!(
            output.contains("KAZETERM_INPUT_OK"),
            "expected command output, got: {output:?}"
        );

        transport.close().await.expect("first close");
        transport.close().await.expect("second idempotent close");

        assert!(matches!(
            transport.send_input(Bytes::from_static(b"ls\n")).await,
            Err(TransportError::Closed)
        ));

        let disconnected = tokio::time::timeout(pty_test_timeout(), async {
            while let Some(event) = events.recv().await {
                if let SessionEvent::StateChanged(ConnectionState::Disconnected { .. }) = event {
                    return true;
                }
            }
            false
        })
        .await
        .expect("waiting for Disconnected after close timed out");

        assert!(disconnected, "expected Disconnected event after close");
    }
}
