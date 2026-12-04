//! M4 Definition-of-Done full-stack integration test:
//! Single-connection SSH + SFTP multiplexing (`auth_count == 1`),
//! live SSH PTY `OSC 7` directory decoding -> `CwdFollowTracker` -> SFTP `list_dir`,
//! concurrent `TransferManager` download/resume/cancel alongside interactive PTY,
//! and `RemoteEditManager` atomic-save auto-upload + session temp cleanup.

use std::collections::{HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{Read as _, Seek as _, SeekFrom, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use core_types::{
    Bytes, SecretString, SessionId, SessionTransport, SftpClient, TerminalSize,
    TransferOverwritePolicy, new_session_id,
};
use protocol::{
    HostKeyPolicy, SshAuthCredentials, SshByteStream, SshConfig, SshTransport, StreamFactory,
};
use russh::keys::PrivateKey;
use russh::keys::ssh_key::private::Ed25519Keypair;
use russh::server::{self, Auth, ChannelOpenHandle, Msg, Session};
use russh::{Channel, ChannelId, Pty};
use russh_sftp::protocol::{
    Attrs, Data, File as WireFile, FileAttributes, FileMode, Handle, Name, OpenFlags, Status,
    StatusCode, Version,
};
use russh_sftp::server::{Handler as SftpServerHandler, StatusReply};
use tempfile::tempdir;
use term_engine::{TerminalConfig, TerminalEngine};
use ui::{
    CwdFollowTracker, LocalFileOpener, RemoteEditManager, RemoteEditStatus, TransferJobStatus,
    TransferManager, spawn_session_pump,
};

fn deterministic_host_key() -> PrivateKey {
    PrivateKey::from(Ed25519Keypair::from_seed(&[47u8; 32]))
}

struct OpenDirState {
    entries: Vec<(String, FileAttributes)>,
    sent: bool,
}

struct TempDirSftpServer {
    root: PathBuf,
    next_handle: u64,
    open_files: HashMap<Vec<u8>, PathBuf>,
    open_dirs: HashMap<Vec<u8>, OpenDirState>,
}

impl TempDirSftpServer {
    fn new(root: PathBuf) -> Self {
        Self {
            root,
            next_handle: 1,
            open_files: HashMap::new(),
            open_dirs: HashMap::new(),
        }
    }

    fn alloc_handle(&mut self) -> Vec<u8> {
        let id = self.next_handle;
        self.next_handle += 1;
        id.to_le_bytes().to_vec()
    }

    fn resolve(&self, raw: &str) -> PathBuf {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed == "." || trimmed == "/" {
            return self.root.clone();
        }
        let rel = trimmed.trim_start_matches('/');
        let mut out = self.root.clone();
        for comp in rel.split('/').filter(|s| !s.is_empty() && *s != ".") {
            if comp == ".." {
                out.pop();
            } else {
                out.push(comp);
            }
        }
        out
    }

    fn to_posix_virtual(&self, path: &Path) -> String {
        let Ok(rel) = path.strip_prefix(&self.root) else {
            return "/".to_owned();
        };
        let joined = rel
            .components()
            .filter_map(|c| c.as_os_str().to_str())
            .collect::<Vec<_>>()
            .join("/");
        if joined.is_empty() {
            "/".to_owned()
        } else {
            format!("/{joined}")
        }
    }

    fn attrs_for(meta: &fs::Metadata) -> FileAttributes {
        let mut attrs = FileAttributes::from(meta);
        if meta.is_dir() {
            attrs.set_type(FileMode::DIR);
        } else if meta.is_file() {
            attrs.set_type(FileMode::REG);
        }
        if attrs.mtime.is_none() {
            attrs.mtime = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_secs() as u32);
        }
        attrs
    }

    fn ok_status(id: u32) -> Status {
        Status {
            id,
            status_code: StatusCode::Ok,
            error_message: "Ok".to_owned(),
            language_tag: "en-US".to_owned(),
        }
    }
}

impl SftpServerHandler for TempDirSftpServer {
    type Error = StatusReply;

    fn unimplemented(&self) -> Self::Error {
        StatusReply::new(StatusCode::OpUnsupported)
    }

    async fn init(
        &mut self,
        _version: u32,
        _extensions: HashMap<String, String>,
    ) -> Result<Version, Self::Error> {
        Ok(Version::new())
    }

    async fn open(
        &mut self,
        id: u32,
        filename: String,
        pflags: OpenFlags,
        _attrs: FileAttributes,
    ) -> Result<Handle, Self::Error> {
        let path = self.resolve(&filename);
        let mut opts = OpenOptions::new();
        let wants_write = pflags.contains(OpenFlags::WRITE)
            || pflags.contains(OpenFlags::CREATE)
            || pflags.contains(OpenFlags::TRUNCATE)
            || pflags.contains(OpenFlags::APPEND);
        opts.read(pflags.contains(OpenFlags::READ) || !wants_write);
        opts.write(wants_write);
        opts.create(pflags.contains(OpenFlags::CREATE));
        opts.truncate(pflags.contains(OpenFlags::TRUNCATE));
        opts.append(pflags.contains(OpenFlags::APPEND));

        let _file = opts.open(&path).map_err(|err| {
            if err.kind() == std::io::ErrorKind::NotFound {
                StatusReply::new(StatusCode::NoSuchFile).with_message(err.to_string())
            } else {
                StatusReply::new(StatusCode::Failure).with_message(err.to_string())
            }
        })?;

        let handle_bytes = self.alloc_handle();
        self.open_files.insert(handle_bytes.clone(), path);
        Ok(Handle {
            id,
            handle: handle_bytes.into(),
        })
    }

    async fn close(
        &mut self,
        id: u32,
        handle: russh_sftp::protocol::SftpHandle,
    ) -> Result<Status, Self::Error> {
        let bytes = handle.into_bytes();
        self.open_files.remove(&bytes);
        self.open_dirs.remove(&bytes);
        Ok(Self::ok_status(id))
    }

    async fn read(
        &mut self,
        id: u32,
        handle: russh_sftp::protocol::SftpHandle,
        offset: u64,
        len: u32,
    ) -> Result<Data, Self::Error> {
        let path = self
            .open_files
            .get(handle.as_bytes())
            .cloned()
            .ok_or_else(|| StatusReply::new(StatusCode::Failure))?;
        let mut file = OpenOptions::new()
            .read(true)
            .open(&path)
            .map_err(|_| StatusReply::new(StatusCode::NoSuchFile))?;
        let file_len = file
            .metadata()
            .map_err(|_| StatusReply::new(StatusCode::Failure))?
            .len();
        if offset >= file_len {
            return Err(StatusReply::new(StatusCode::Eof));
        }
        file.seek(SeekFrom::Start(offset))
            .map_err(|_| StatusReply::new(StatusCode::Failure))?;
        let mut buf = vec![0u8; (len as usize).min((file_len - offset) as usize)];
        file.read_exact(&mut buf)
            .map_err(|_| StatusReply::new(StatusCode::Failure))?;
        Ok(Data { id, data: buf })
    }

    async fn write(
        &mut self,
        id: u32,
        handle: russh_sftp::protocol::SftpHandle,
        offset: u64,
        data: Vec<u8>,
    ) -> Result<Status, Self::Error> {
        let path = self
            .open_files
            .get(handle.as_bytes())
            .cloned()
            .ok_or_else(|| StatusReply::new(StatusCode::Failure))?;
        let mut file = OpenOptions::new()
            .write(true)
            .open(&path)
            .map_err(|_| StatusReply::new(StatusCode::Failure))?;
        file.seek(SeekFrom::Start(offset))
            .map_err(|_| StatusReply::new(StatusCode::Failure))?;
        file.write_all(&data)
            .map_err(|_| StatusReply::new(StatusCode::Failure))?;
        Ok(Self::ok_status(id))
    }

    async fn lstat(&mut self, id: u32, path: String) -> Result<Attrs, Self::Error> {
        self.stat(id, path).await
    }

    async fn stat(&mut self, id: u32, path: String) -> Result<Attrs, Self::Error> {
        let resolved = self.resolve(&path);
        let meta = fs::metadata(&resolved).map_err(|err| {
            if err.kind() == std::io::ErrorKind::NotFound {
                StatusReply::new(StatusCode::NoSuchFile)
            } else {
                StatusReply::new(StatusCode::Failure).with_message(err.to_string())
            }
        })?;
        Ok(Attrs {
            id,
            attrs: Self::attrs_for(&meta),
        })
    }

    async fn setstat(
        &mut self,
        id: u32,
        path: String,
        attrs: FileAttributes,
    ) -> Result<Status, Self::Error> {
        let resolved = self.resolve(&path);
        #[cfg(unix)]
        if let Some(mode) = attrs.permissions {
            use std::os::unix::fs::PermissionsExt;
            let perms = fs::Permissions::from_mode(mode & 0o7777);
            fs::set_permissions(&resolved, perms).map_err(|err| {
                StatusReply::new(StatusCode::Failure).with_message(err.to_string())
            })?;
        }
        let _ = (&resolved, &attrs, UNIX_EPOCH, SystemTime::now());
        Ok(Self::ok_status(id))
    }

    async fn opendir(&mut self, id: u32, path: String) -> Result<Handle, Self::Error> {
        let resolved = self.resolve(&path);
        let read_dir =
            fs::read_dir(&resolved).map_err(|_| StatusReply::new(StatusCode::NoSuchFile))?;
        let mut list = vec![
            (
                ".".to_owned(),
                Self::attrs_for(&fs::metadata(&resolved).unwrap()),
            ),
            ("..".to_owned(), FileAttributes::dummy()),
        ];
        for item in read_dir.flatten() {
            if let Ok(meta) = item.metadata() {
                list.push((
                    item.file_name().to_string_lossy().into_owned(),
                    Self::attrs_for(&meta),
                ));
            }
        }
        let handle_bytes = self.alloc_handle();
        self.open_dirs.insert(
            handle_bytes.clone(),
            OpenDirState {
                entries: list,
                sent: false,
            },
        );
        Ok(Handle {
            id,
            handle: handle_bytes.into(),
        })
    }

    async fn readdir(
        &mut self,
        id: u32,
        handle: russh_sftp::protocol::SftpHandle,
    ) -> Result<Name, Self::Error> {
        let entry = self
            .open_dirs
            .get_mut(handle.as_bytes())
            .ok_or_else(|| StatusReply::new(StatusCode::Failure))?;
        if entry.sent {
            return Err(StatusReply::new(StatusCode::Eof));
        }
        entry.sent = true;
        let files = entry
            .entries
            .iter()
            .map(|(name, attrs)| WireFile::new(name.clone(), attrs.clone()))
            .collect();
        Ok(Name { id, files })
    }

    async fn remove(&mut self, id: u32, filename: String) -> Result<Status, Self::Error> {
        let resolved = self.resolve(&filename);
        fs::remove_file(&resolved).map_err(|_| StatusReply::new(StatusCode::NoSuchFile))?;
        Ok(Self::ok_status(id))
    }

    async fn mkdir(
        &mut self,
        id: u32,
        path: String,
        _attrs: FileAttributes,
    ) -> Result<Status, Self::Error> {
        let resolved = self.resolve(&path);
        fs::create_dir(&resolved)
            .map_err(|err| StatusReply::new(StatusCode::Failure).with_message(err.to_string()))?;
        Ok(Self::ok_status(id))
    }

    async fn rmdir(&mut self, id: u32, path: String) -> Result<Status, Self::Error> {
        let resolved = self.resolve(&path);
        fs::remove_dir(&resolved)
            .map_err(|err| StatusReply::new(StatusCode::Failure).with_message(err.to_string()))?;
        Ok(Self::ok_status(id))
    }

    async fn realpath(&mut self, id: u32, path: String) -> Result<Name, Self::Error> {
        let resolved = self.resolve(&path);
        let posix = self.to_posix_virtual(&resolved);
        Ok(Name {
            id,
            files: vec![WireFile::dummy(posix)],
        })
    }

    async fn rename(
        &mut self,
        id: u32,
        oldpath: String,
        newpath: String,
    ) -> Result<Status, Self::Error> {
        let from = self.resolve(&oldpath);
        let to = self.resolve(&newpath);
        fs::rename(&from, &to)
            .map_err(|err| StatusReply::new(StatusCode::Failure).with_message(err.to_string()))?;
        Ok(Self::ok_status(id))
    }
}

struct MockM4ServerHandler {
    sftp_root: PathBuf,
    auth_count: Arc<AtomicUsize>,
    channels: Arc<Mutex<HashMap<ChannelId, Channel<Msg>>>>,
    shell_channels: HashSet<ChannelId>,
}

impl server::Handler for MockM4ServerHandler {
    type Error = russh::Error;

    async fn auth_password(&mut self, user: &str, password: &str) -> Result<Auth, Self::Error> {
        if user == "tester" && password == "m4-secret" {
            self.auth_count.fetch_add(1, Ordering::SeqCst);
            Ok(Auth::Accept)
        } else {
            Ok(Auth::reject())
        }
    }

    async fn channel_open_session(
        &mut self,
        channel: Channel<Msg>,
        reply: ChannelOpenHandle,
        _session: &mut Session,
    ) -> Result<(), Self::Error> {
        self.channels
            .lock()
            .expect("channels lock")
            .insert(channel.id(), channel);
        reply.accept().await;
        Ok(())
    }

    async fn pty_request(
        &mut self,
        channel: ChannelId,
        _term: &str,
        _col_width: u32,
        _row_height: u32,
        _pix_width: u32,
        _pix_height: u32,
        _modes: &[(Pty, u32)],
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        session.channel_success(channel)?;
        Ok(())
    }

    async fn shell_request(
        &mut self,
        channel: ChannelId,
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        self.shell_channels.insert(channel);
        session.channel_success(channel)?;
        session.data(channel, Bytes::from_static(b"ssh-shell-ready\r\n"))?;
        Ok(())
    }

    async fn subsystem_request(
        &mut self,
        channel_id: ChannelId,
        name: &str,
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        if name == "sftp"
            && let Some(channel) = self
                .channels
                .lock()
                .expect("channels lock")
                .remove(&channel_id)
        {
            session.channel_success(channel_id)?;
            let handler = TempDirSftpServer::new(self.sftp_root.clone());
            tokio::spawn(async move {
                let _ = russh_sftp::server::run(channel.into_stream(), handler).await;
            });
            return Ok(());
        }
        session.channel_failure(channel_id)?;
        Ok(())
    }

    async fn data(
        &mut self,
        channel: ChannelId,
        data: &[u8],
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        if !self.shell_channels.contains(&channel) {
            return Ok(());
        }
        let line = String::from_utf8_lossy(data);
        let trimmed = line.trim();
        if let Some(target) = trimmed.strip_prefix("CD ") {
            let reply = format!("\x1b]7;file://mock-host{target}\x07OK:{target}\r\n");
            session.data(channel, Bytes::from(reply))?;
        } else if trimmed == "PING" {
            session.data(channel, Bytes::from_static(b"PONG\r\n"))?;
        } else {
            let mut echoed = b"ECHO:".to_vec();
            echoed.extend_from_slice(data);
            session.data(channel, Bytes::from(echoed))?;
        }
        Ok(())
    }
}

fn spawn_mock_factory(sftp_root: PathBuf, auth_count: Arc<AtomicUsize>) -> StreamFactory {
    Arc::new(move |_host, _port| {
        let sftp_root = sftp_root.clone();
        let auth_count = Arc::clone(&auth_count);
        Box::pin(async move {
            let (client_stream, server_stream) = tokio::io::duplex(256 * 1024);
            let cfg = Arc::new(server::Config {
                inactivity_timeout: None,
                auth_rejection_time: Duration::from_millis(5),
                auth_rejection_time_initial: Some(Duration::from_millis(5)),
                keys: vec![deterministic_host_key()],
                ..Default::default()
            });
            let handler = MockM4ServerHandler {
                sftp_root,
                auth_count,
                channels: Arc::new(Mutex::new(HashMap::new())),
                shell_channels: HashSet::new(),
            };
            tokio::spawn(async move {
                if let Ok(session) = russh::server::run_stream(cfg, server_stream, handler).await {
                    let _ = session.await;
                }
            });
            Ok(Box::new(client_stream) as Box<dyn SshByteStream>)
        })
    })
}

struct RecordingOpener {
    opened: Mutex<Vec<PathBuf>>,
}

impl RecordingOpener {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            opened: Mutex::new(Vec::new()),
        })
    }

    fn calls(&self) -> Vec<PathBuf> {
        self.opened.lock().expect("opener lock").clone()
    }
}

impl LocalFileOpener for RecordingOpener {
    fn open_file(&self, path: &Path) -> Result<(), String> {
        self.opened
            .lock()
            .expect("opener lock")
            .push(path.to_path_buf());
        Ok(())
    }
}

async fn wait_for_terminal_text(engine: &TerminalEngine, needle: &str, timeout: Duration) {
    let deadline = Instant::now() + timeout;
    loop {
        let snap = engine.snapshot();
        if (0..snap.rows).any(|row| {
            snap.line_text(row)
                .is_some_and(|line| line.contains(needle))
        }) {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for '{needle}' in terminal"
        );
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
}

async fn wait_for_working_dir(engine: &TerminalEngine, expected: &str, timeout: Duration) {
    let deadline = Instant::now() + timeout;
    loop {
        if engine.working_dir().as_deref() == Some(expected) {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for OSC 7 working_dir '{expected}', got {:?}",
            engine.working_dir()
        );
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
}

async fn wait_for_edit_state<F>(
    mgr: &RemoteEditManager,
    sid: SessionId,
    edit_id: uuid::Uuid,
    timeout: Duration,
    predicate: F,
) -> ui::RemoteEditSnapshot
where
    F: Fn(&ui::RemoteEditSnapshot) -> bool,
{
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(snap) = mgr
            .snapshot_edits(Some(sid))
            .into_iter()
            .find(|e| e.id == edit_id)
        {
            if predicate(&snap) {
                return snap;
            }
            if let RemoteEditStatus::Error(err) = &snap.status {
                panic!("live remote edit errored: {err}");
            }
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for edit {edit_id}; state={:?}",
            mgr.snapshot_edits(Some(sid))
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn m4_full_stack_sftp_osc7_transfer_and_live_edit_dod() {
    tokio::time::timeout(Duration::from_secs(25), async {
        let server_dir = tempdir().expect("server tempdir");
        let work_dir = server_dir.path().join("workspace/release notes");
        fs::create_dir_all(&work_dir).expect("create remote work dir");
        fs::write(work_dir.join("README.md"), b"Release v4 notes\n").expect("seed README");
        fs::write(work_dir.join("app.conf"), b"listen = 8080\nmode = prod\n")
            .expect("seed app.conf");

        let blob_payload: Vec<u8> = (0usize..(512 * 1024))
            .map(|i| (i.wrapping_mul(31) ^ 0xA5) as u8)
            .collect();
        fs::write(server_dir.path().join("blob.bin"), &blob_payload).expect("seed blob");

        let upload_payload: Vec<u8> = (0usize..(512 * 1024))
            .map(|i| (i.wrapping_mul(17) ^ 0x5C) as u8)
            .collect();
        fs::write(
            server_dir.path().join("resumable.bin"),
            &upload_payload[..(128 * 1024)],
        )
        .expect("seed resumable prefix");

        let auth_count = Arc::new(AtomicUsize::new(0));
        let mut cfg = SshConfig::new("m4.mock.internal", "tester");
        cfg.auth = SshAuthCredentials::Password(SecretString::new("m4-secret"));
        cfg.host_key_policy = HostKeyPolicy::InsecureAcceptAll;
        cfg.keepalive_interval = None;

        let (transport, events) = SshTransport::connect_with_stream_factory(
            cfg,
            spawn_mock_factory(server_dir.path().to_path_buf(), Arc::clone(&auth_count)),
        )
        .await
        .expect("connect SSH transport");
        let transport: Arc<dyn SessionTransport> = Arc::new(transport);
        let sid = new_session_id();

        let engine = Arc::new(TerminalEngine::new(TerminalConfig::new(TerminalSize::new(
            100, 24,
        ))));
        let pump_task = spawn_session_pump(Arc::clone(&engine), Arc::clone(&transport), events);

        wait_for_terminal_text(&engine, "ssh-shell-ready", Duration::from_secs(5)).await;
        assert_eq!(auth_count.load(Ordering::SeqCst), 1);

        // 1. Multiplexed open_sftp() reuses the single authenticated SSH connection.
        let sftp: Arc<dyn SftpClient> = Arc::from(
            transport
                .open_sftp()
                .await
                .expect("open_sftp call")
                .expect("sftp subsystem supported"),
        );
        assert_eq!(auth_count.load(Ordering::SeqCst), 1);

        // 2. Live SSH PTY OSC 7 emission -> TerminalEngine working_dir -> CwdFollowTracker -> SFTP list_dir.
        transport
            .send_input(Bytes::from_static(b"CD /workspace/release%20notes\n"))
            .await
            .expect("send CD command");
        wait_for_working_dir(&engine, "/workspace/release notes", Duration::from_secs(5)).await;
        assert_eq!(
            engine.snapshot().working_dir.as_deref(),
            Some("/workspace/release notes")
        );

        let mut cwd_tracker = CwdFollowTracker::new();
        let observed = engine.working_dir().expect("osc7 working_dir");
        let followed_path = cwd_tracker
            .evaluate(sid, &observed, true)
            .expect("first OSC 7 change must trigger follow");
        assert_eq!(followed_path, "/workspace/release notes");
        assert_eq!(cwd_tracker.evaluate(sid, &observed, true), None);

        let entries = sftp
            .list_dir(&followed_path)
            .await
            .expect("list decoded OSC 7 directory over SFTP");
        let names: Vec<&str> = entries.iter().map(|e| e.name.as_str()).collect();
        assert!(names.contains(&"README.md"));
        assert!(names.contains(&"app.conf"));

        // 3. Concurrent TransferManager download + Resume upload + Cancel while interactive PTY stays responsive.
        let local_client_dir = tempdir().expect("local transfer tempdir");
        let runtime_handle = tokio::runtime::Handle::current();
        let transfer_mgr = TransferManager::new(runtime_handle.clone(), 3);

        let local_upload_src = local_client_dir.path().join("upload_source.bin");
        fs::write(&local_upload_src, &upload_payload).expect("write upload source");
        let local_dl_dst = local_client_dir.path().join("blob_dl.bin");
        let cancelled_dl_dst = local_client_dir.path().join("cancelled.bin");

        let dl_id = transfer_mgr.enqueue_download(
            sid,
            Arc::clone(&sftp),
            "/blob.bin".to_owned(),
            local_dl_dst.clone(),
            TransferOverwritePolicy::Overwrite,
        );
        let up_id = transfer_mgr.enqueue_upload(
            sid,
            Arc::clone(&sftp),
            local_upload_src,
            "/resumable.bin".to_owned(),
            TransferOverwritePolicy::Resume,
        );
        let cancel_id = transfer_mgr.enqueue_download(
            sid,
            Arc::clone(&sftp),
            "/blob.bin".to_owned(),
            cancelled_dl_dst,
            TransferOverwritePolicy::Overwrite,
        );
        assert!(transfer_mgr.cancel_job(cancel_id));

        // Interactive PTY echo stays live concurrently with transfers.
        transport
            .send_input(Bytes::from_static(b"PING\n"))
            .await
            .expect("send PING");
        wait_for_terminal_text(&engine, "PONG", Duration::from_secs(5)).await;

        assert_eq!(
            transfer_mgr.wait_for_job(dl_id).await,
            Some(TransferJobStatus::Completed)
        );
        assert_eq!(
            transfer_mgr.wait_for_job(up_id).await,
            Some(TransferJobStatus::Completed)
        );
        assert_eq!(
            transfer_mgr.wait_for_job(cancel_id).await,
            Some(TransferJobStatus::Cancelled)
        );

        assert_eq!(
            fs::read(&local_dl_dst).expect("read downloaded blob"),
            blob_payload
        );
        assert_eq!(
            fs::read(server_dir.path().join("resumable.bin")).expect("read resumed upload"),
            upload_payload
        );

        // 4. Live Remote Edit workflow over live RusshSftpClient + atomic save -> server upload + cleanup.
        let staging_dir = tempdir().expect("staging tempdir");
        let staging_root = staging_dir.path().join("remote-edit");
        let opener = RecordingOpener::new();
        let edit_mgr = RemoteEditManager::with_root_and_debounce(
            staging_root.clone(),
            runtime_handle,
            Arc::clone(&opener) as Arc<dyn LocalFileOpener>,
            Duration::from_millis(120),
        );

        let remote_conf_path = "/workspace/release notes/app.conf".to_owned();
        let edit_id = edit_mgr.open_remote_file(
            sid,
            Arc::clone(&sftp),
            Arc::clone(&transfer_mgr),
            remote_conf_path,
        );

        let snap = wait_for_edit_state(&edit_mgr, sid, edit_id, Duration::from_secs(6), |s| {
            matches!(s.status, RemoteEditStatus::Watching)
        })
        .await;
        assert_eq!(opener.calls(), vec![snap.local_path.clone()]);
        assert_eq!(
            fs::read(&snap.local_path).expect("read staged app.conf"),
            b"listen = 8080\nmode = prod\n"
        );

        tokio::time::sleep(Duration::from_millis(150)).await;

        let updated_conf = b"listen = 9090\nmode = canary\n";
        let atomic_tmp = snap
            .local_path
            .parent()
            .expect("parent dir")
            .join(".app.conf.tmp");
        {
            let mut f = File::create(&atomic_tmp).expect("create atomic tmp");
            f.write_all(updated_conf).expect("write atomic tmp");
            f.sync_all().expect("sync atomic tmp");
        }
        fs::rename(&atomic_tmp, &snap.local_path).expect("atomic rename over staged conf");

        let synced = wait_for_edit_state(&edit_mgr, sid, edit_id, Duration::from_secs(6), |s| {
            s.upload_count >= 1 && s.status == RemoteEditStatus::Synced
        })
        .await;
        assert_eq!(synced.upload_count, 1);
        assert_eq!(
            fs::read(work_dir.join("app.conf")).expect("read uploaded app.conf on server"),
            updated_conf
        );

        assert_eq!(edit_mgr.close_session(sid), 1);
        assert!(edit_mgr.snapshot_edits(Some(sid)).is_empty());
        assert!(!snap.local_path.exists());
        assert!(!staging_root.join(sid.to_string()).exists());

        // Single connection & single auth verified end-to-end.
        assert_eq!(auth_count.load(Ordering::SeqCst), 1);

        pump_task.abort();
        transport.close().await.expect("close transport");
    })
    .await
    .expect("M4 DoD suite exceeded 25s timeout");
}
