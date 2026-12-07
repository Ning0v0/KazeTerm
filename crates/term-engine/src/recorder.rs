//! Terminal session recording (`PlainText` and `AsciinemaV2`) and stateful ANSI stripping.

use std::{
    fs::{self, File},
    io::{BufWriter, Write},
    path::{Path, PathBuf},
    time::{Instant, SystemTime, UNIX_EPOCH},
};

use core_types::{RecordingFormat, RecordingMetadata, RecordingStatus};
use parking_lot::Mutex;
use serde::Serialize;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AnsiState {
    Normal,
    Esc,
    EscConsumeOne,
    Csi,
    Osc,
    OscEsc,
    StringSeq,
    StringEsc,
}

/// Stateful streaming stripper removing ANSI/CSI/OSC/DCS escape sequences and control bytes
/// while preserving split multi-byte UTF-8 sequences across chunk boundaries.
#[derive(Debug, Clone)]
pub struct AnsiStripper {
    state: AnsiState,
    utf8_buf: Vec<u8>,
}

impl Default for AnsiStripper {
    fn default() -> Self {
        Self::new()
    }
}

impl AnsiStripper {
    pub fn new() -> Self {
        Self {
            state: AnsiState::Normal,
            utf8_buf: Vec::with_capacity(8),
        }
    }

    /// Feed a raw byte chunk and return clean decoded UTF-8 text.
    pub fn feed(&mut self, bytes: &[u8]) -> String {
        let mut out = String::new();

        for &b in bytes {
            match self.state {
                AnsiState::Normal => match b {
                    0x1B => {
                        self.flush_invalid_utf8(&mut out);
                        self.state = AnsiState::Esc;
                    }
                    b'\n' => {
                        self.flush_invalid_utf8(&mut out);
                        out.push('\n');
                    }
                    b'\t' => {
                        self.flush_invalid_utf8(&mut out);
                        out.push('\t');
                    }
                    b'\r' => {
                        self.flush_invalid_utf8(&mut out);
                    }
                    0x00..=0x1F | 0x7F => {
                        self.flush_invalid_utf8(&mut out);
                    }
                    _ => self.push_utf8_byte(b, &mut out),
                },
                AnsiState::Esc => {
                    self.state = match b {
                        b'[' => AnsiState::Csi,
                        b']' => AnsiState::Osc,
                        b'P' | b'X' | b'^' | b'_' => AnsiState::StringSeq,
                        b'(' | b')' | b'*' | b'+' | b'-' | b'.' | b'/' | b'#' | b' ' => {
                            AnsiState::EscConsumeOne
                        }
                        0x1B => AnsiState::Esc,
                        _ => AnsiState::Normal,
                    };
                }
                AnsiState::EscConsumeOne => {
                    self.state = if b == 0x1B {
                        AnsiState::Esc
                    } else {
                        AnsiState::Normal
                    };
                }
                AnsiState::Csi => {
                    if (0x40..=0x7E).contains(&b) {
                        self.state = AnsiState::Normal;
                    } else if b == 0x1B {
                        self.state = AnsiState::Esc;
                    }
                }
                AnsiState::Osc => match b {
                    0x07 => self.state = AnsiState::Normal,
                    0x1B => self.state = AnsiState::OscEsc,
                    _ => {}
                },
                AnsiState::OscEsc => {
                    self.state = match b {
                        b'\\' | 0x07 => AnsiState::Normal,
                        0x1B => AnsiState::OscEsc,
                        _ => AnsiState::Osc,
                    };
                }
                AnsiState::StringSeq => {
                    if b == 0x1B {
                        self.state = AnsiState::StringEsc;
                    }
                }
                AnsiState::StringEsc => {
                    self.state = match b {
                        b'\\' => AnsiState::Normal,
                        0x1B => AnsiState::StringEsc,
                        _ => AnsiState::StringSeq,
                    };
                }
            }
        }

        out
    }

    /// Flush any trailing incomplete UTF-8 sequence at end of stream.
    pub fn finish(&mut self) -> String {
        let mut out = String::new();
        self.flush_invalid_utf8(&mut out);
        self.state = AnsiState::Normal;
        out
    }

    fn push_utf8_byte(&mut self, byte: u8, out: &mut String) {
        if self.utf8_buf.is_empty() && byte < 0x80 {
            out.push(byte as char);
            return;
        }
        self.utf8_buf.push(byte);
        match std::str::from_utf8(&self.utf8_buf) {
            Ok(valid) => {
                out.push_str(valid);
                self.utf8_buf.clear();
            }
            Err(err) => {
                if err.error_len().is_some() {
                    let valid_up_to = err.valid_up_to();
                    if valid_up_to > 0 {
                        out.push_str(&String::from_utf8_lossy(&self.utf8_buf[..valid_up_to]));
                    }
                    let tail = self.utf8_buf.split_off(valid_up_to);
                    self.utf8_buf = tail;
                    // Drop the invalid leading byte(s) cleanly and continue.
                    if let Some(len) = err.error_len() {
                        let rest = self.utf8_buf.split_off(len.min(self.utf8_buf.len()));
                        out.push(char::REPLACEMENT_CHARACTER);
                        self.utf8_buf.clear();
                        for b in rest {
                            self.push_utf8_byte(b, out);
                        }
                    }
                }
            }
        }
    }

    fn flush_invalid_utf8(&mut self, out: &mut String) {
        if !self.utf8_buf.is_empty() {
            out.push_str(&String::from_utf8_lossy(&self.utf8_buf));
            self.utf8_buf.clear();
        }
    }
}

/// One-shot helper stripping ANSI/VT escape sequences from `bytes`.
pub fn strip_ansi_bytes(bytes: &[u8]) -> String {
    let mut stripper = AnsiStripper::new();
    let mut out = stripper.feed(bytes);
    out.push_str(&stripper.finish());
    out
}

/// Summary returned by [`SessionRecorder::finish`].
#[derive(Debug, Clone, PartialEq)]
pub struct RecordingSummary {
    pub format: RecordingFormat,
    pub path: PathBuf,
    pub bytes_written: u64,
    pub events_written: u64,
    pub duration_secs: f64,
}

#[derive(Serialize)]
struct AsciinemaHeader<'a> {
    version: u8,
    width: u16,
    height: u16,
    timestamp: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    title: Option<&'a str>,
}

struct RecorderInner {
    writer: BufWriter<File>,
    started_at: Instant,
    last_elapsed_secs: f64,
    bytes_written: u64,
    events_written: u64,
    stripper: AnsiStripper,
    raw_utf8_pending: Vec<u8>,
    finished: bool,
    last_error: Option<String>,
}

impl RecorderInner {
    fn next_elapsed(&mut self) -> f64 {
        let elapsed = self.started_at.elapsed().as_secs_f64();
        if elapsed > self.last_elapsed_secs {
            self.last_elapsed_secs = elapsed;
        }
        self.last_elapsed_secs
    }

    fn write_cast_event(&mut self, elapsed: f64, kind: &str, payload: &str) -> std::io::Result<()> {
        let line =
            serde_json::to_string(&(elapsed, kind, payload)).map_err(std::io::Error::other)?;
        self.writer.write_all(line.as_bytes())?;
        self.writer.write_all(b"\n")?;
        self.bytes_written = self.bytes_written.saturating_add(line.len() as u64 + 1);
        self.events_written = self.events_written.saturating_add(1);
        Ok(())
    }

    fn decode_raw_utf8(&mut self, bytes: &[u8]) -> String {
        if self.raw_utf8_pending.is_empty() && bytes.is_ascii() {
            return String::from_utf8_lossy(bytes).into_owned();
        }
        self.raw_utf8_pending.extend_from_slice(bytes);
        let mut out = String::new();
        loop {
            match std::str::from_utf8(&self.raw_utf8_pending) {
                Ok(valid) => {
                    out.push_str(valid);
                    self.raw_utf8_pending.clear();
                    break;
                }
                Err(err) => {
                    let valid_up_to = err.valid_up_to();
                    if valid_up_to > 0 {
                        out.push_str(
                            std::str::from_utf8(&self.raw_utf8_pending[..valid_up_to])
                                .unwrap_or_default(),
                        );
                    }
                    if let Some(err_len) = err.error_len() {
                        out.push(char::REPLACEMENT_CHARACTER);
                        let drop_len = valid_up_to.saturating_add(err_len);
                        let rest = self.raw_utf8_pending.split_off(drop_len);
                        self.raw_utf8_pending = rest;
                    } else {
                        let rest = self.raw_utf8_pending.split_off(valid_up_to);
                        self.raw_utf8_pending = rest;
                        break;
                    }
                }
            }
        }
        out
    }
}

/// Thread-safe terminal session recorder writing `PlainText` logs or `AsciinemaV2` `.cast` files.
pub struct SessionRecorder {
    metadata: RecordingMetadata,
    inner: Mutex<RecorderInner>,
}

impl SessionRecorder {
    /// Create a new recording file at `path`, writing the asciinema v2 header when applicable.
    pub fn start(
        path: impl Into<PathBuf>,
        format: RecordingFormat,
        width: u16,
        height: u16,
        title: Option<String>,
    ) -> std::io::Result<Self> {
        let path = path.into();
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)?;
        }

        let file = File::create(&path)?;
        let mut writer = BufWriter::new(file);
        let started_at_unix_secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let width = width.max(1);
        let height = height.max(1);
        let clean_title = title.filter(|t| !t.trim().is_empty());

        let mut initial_bytes = 0u64;
        if format == RecordingFormat::AsciinemaV2 {
            let header = AsciinemaHeader {
                version: 2,
                width,
                height,
                timestamp: started_at_unix_secs,
                title: clean_title.as_deref(),
            };
            let header_line = serde_json::to_string(&header).map_err(std::io::Error::other)?;
            writer.write_all(header_line.as_bytes())?;
            writer.write_all(b"\n")?;
            writer.flush()?;
            initial_bytes = header_line.len() as u64 + 1;
        }

        let metadata = RecordingMetadata {
            format,
            path,
            title: clean_title,
            width,
            height,
            started_at_unix_secs,
        };

        Ok(Self {
            metadata,
            inner: Mutex::new(RecorderInner {
                writer,
                started_at: Instant::now(),
                last_elapsed_secs: 0.0,
                bytes_written: initial_bytes,
                events_written: 0,
                stripper: AnsiStripper::new(),
                raw_utf8_pending: Vec::new(),
                finished: false,
                last_error: None,
            }),
        })
    }

    pub fn metadata(&self) -> &RecordingMetadata {
        &self.metadata
    }

    pub fn is_active(&self) -> bool {
        !self.inner.lock().finished
    }

    pub fn status(&self) -> RecordingStatus {
        let guard = self.inner.lock();
        if let Some(err) = &guard.last_error {
            return RecordingStatus::Failed(err.clone());
        }
        if guard.finished {
            RecordingStatus::Idle
        } else {
            RecordingStatus::Active {
                format: self.metadata.format,
                path: self.metadata.path.clone(),
                bytes_written: guard.bytes_written,
                events_written: guard.events_written,
            }
        }
    }

    /// Record an output byte chunk emitted by the session transport.
    pub fn record_output(&self, bytes: &[u8]) -> std::io::Result<()> {
        if bytes.is_empty() {
            return Ok(());
        }
        let mut guard = self.inner.lock();
        if guard.finished {
            return Ok(());
        }

        let res = match self.metadata.format {
            RecordingFormat::PlainText => {
                let text = guard.stripper.feed(bytes);
                if text.is_empty() {
                    Ok(())
                } else {
                    guard.next_elapsed();
                    guard.writer.write_all(text.as_bytes()).map(|()| {
                        guard.bytes_written = guard.bytes_written.saturating_add(text.len() as u64);
                        guard.events_written = guard.events_written.saturating_add(1);
                    })
                }
            }
            RecordingFormat::AsciinemaV2 => {
                let text = guard.decode_raw_utf8(bytes);
                if text.is_empty() {
                    Ok(())
                } else {
                    let elapsed = guard.next_elapsed();
                    guard.write_cast_event(elapsed, "o", &text)
                }
            }
        };

        if let Err(err) = &res {
            guard.last_error = Some(err.to_string());
        }
        res
    }

    /// Record a terminal grid resize event (`"r"` event for `AsciinemaV2`; no-op for `PlainText`).
    pub fn record_resize(&self, cols: u16, rows: u16) -> std::io::Result<()> {
        if self.metadata.format != RecordingFormat::AsciinemaV2 {
            return Ok(());
        }
        let mut guard = self.inner.lock();
        if guard.finished {
            return Ok(());
        }
        let elapsed = guard.next_elapsed();
        let payload = format!("{}x{}", cols.max(1), rows.max(1));
        let res = guard.write_cast_event(elapsed, "r", &payload);
        if let Err(err) = &res {
            guard.last_error = Some(err.to_string());
        }
        res
    }

    /// Flush buffered recording data to disk.
    pub fn flush(&self) -> std::io::Result<()> {
        let mut guard = self.inner.lock();
        guard.writer.flush()
    }

    /// Finish recording (idempotent), flushing any trailing UTF-8 fragments and closing the buffer.
    pub fn finish(&self) -> std::io::Result<RecordingSummary> {
        let mut guard = self.inner.lock();
        if !guard.finished {
            match self.metadata.format {
                RecordingFormat::PlainText => {
                    let tail = guard.stripper.finish();
                    if !tail.is_empty() {
                        guard.writer.write_all(tail.as_bytes())?;
                        guard.bytes_written = guard.bytes_written.saturating_add(tail.len() as u64);
                    }
                }
                RecordingFormat::AsciinemaV2 => {
                    if !guard.raw_utf8_pending.is_empty() {
                        let tail = String::from_utf8_lossy(&guard.raw_utf8_pending).into_owned();
                        guard.raw_utf8_pending.clear();
                        let elapsed = guard.next_elapsed();
                        guard.write_cast_event(elapsed, "o", &tail)?;
                    }
                }
            }
            guard.writer.flush()?;
            guard.finished = true;
        }

        Ok(RecordingSummary {
            format: self.metadata.format,
            path: self.metadata.path.clone(),
            bytes_written: guard.bytes_written,
            events_written: guard.events_written,
            duration_secs: guard.last_elapsed_secs,
        })
    }
}

impl Drop for SessionRecorder {
    fn drop(&mut self) {
        let _ = self.finish();
    }
}

/// Build a sanitized timestamped recording filename inside `dir`.
pub fn default_recording_path(dir: &Path, session_label: &str, format: RecordingFormat) -> PathBuf {
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let slug: String = session_label
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '-'
            }
        })
        .collect();
    let trimmed = slug.trim_matches('-');
    let base = if trimmed.is_empty() {
        "session"
    } else {
        trimmed
    };
    dir.join(format!("{base}-{ts}.{}", format.file_extension()))
}

#[cfg(test)]
mod tests {
    use serde_json::Value;
    use tempfile::tempdir;

    use super::*;

    #[test]
    fn ansi_stripper_handles_split_sequences_osc_and_split_cjk_utf8() {
        let mut stripper = AnsiStripper::new();
        let mut acc = String::new();

        // Split CSI color + OSC 7 + OSC 133 + split 3-byte CJK "中" (\xE4\xB8\xAD)
        let chunks: &[&[u8]] = &[
            b"\x1b[1;32mhel",
            b"lo\x1b[0m \x1b]7;file://host/var\x07",
            b"\x1b]133;A\x1b\\\xE4\xB8",
            b"\xAD\r\nworld\x1b(B!\n",
        ];
        for chunk in chunks {
            acc.push_str(&stripper.feed(chunk));
        }
        acc.push_str(&stripper.finish());

        assert_eq!(acc, "hello 中\nworld!\n");
        assert_eq!(strip_ansi_bytes(b"\x1b[31mERR\x1b[0m\r\n"), "ERR\n");
    }

    #[test]
    fn plain_text_recorder_writes_clean_stripped_transcript() {
        let dir = tempdir().expect("tempdir");
        let path = dir.path().join("nested/session.log");
        let recorder = SessionRecorder::start(
            &path,
            RecordingFormat::PlainText,
            100,
            30,
            Some("test".to_owned()),
        )
        .expect("start plain recorder");

        assert!(recorder.is_active());
        assert!(matches!(recorder.status(), RecordingStatus::Active { .. }));

        recorder
            .record_output(b"\x1b[33mLogin:\x1b[0m ")
            .expect("record 1");
        recorder.record_resize(120, 40).expect("resize noop");
        recorder
            .record_output(b"admin\r\n\x1b]0;title\x07OK\r\n")
            .expect("record 2");

        let summary = recorder.finish().expect("finish");
        assert!(!recorder.is_active());
        assert_eq!(recorder.status(), RecordingStatus::Idle);
        assert_eq!(summary.format, RecordingFormat::PlainText);

        let idempotent = recorder.finish().expect("idempotent finish");
        assert_eq!(idempotent.bytes_written, summary.bytes_written);

        let contents = fs::read_to_string(&path).expect("read log");
        assert_eq!(contents, "Login: admin\nOK\n");
    }

    #[test]
    fn asciinema_v2_recorder_writes_valid_jsonl_with_monotonic_timestamps_and_resize() {
        let dir = tempdir().expect("tempdir");
        let path = default_recording_path(dir.path(), "prod/web 01", RecordingFormat::AsciinemaV2);
        let recorder = SessionRecorder::start(
            &path,
            RecordingFormat::AsciinemaV2,
            120,
            40,
            Some("prod-web".to_owned()),
        )
        .expect("start cast recorder");

        // Split UTF-8 CJK character across two output events
        recorder
            .record_output(b"\x1b[32mok \xE4\xB8")
            .expect("output 1");
        recorder
            .record_output(b"\xAD\x1b[0m\r\n")
            .expect("output 2");
        recorder.record_resize(140, 48).expect("record resize");
        recorder.flush().expect("flush");
        let summary = recorder.finish().expect("finish");
        assert_eq!(summary.events_written, 3);

        let raw = fs::read_to_string(&path).expect("read cast");
        let lines: Vec<&str> = raw.lines().collect();
        assert_eq!(lines.len(), 4);

        let header: Value = serde_json::from_str(lines[0]).expect("valid header json");
        assert_eq!(header["version"], 2);
        assert_eq!(header["width"], 120);
        assert_eq!(header["height"], 40);
        assert_eq!(header["title"], "prod-web");
        assert!(header["timestamp"].is_u64());

        let mut prev_ts = -1.0_f64;
        for line in &lines[1..] {
            let evt: Value = serde_json::from_str(line).expect("valid event json");
            let arr = evt.as_array().expect("event must be json array");
            assert_eq!(arr.len(), 3);
            let ts = arr[0].as_f64().expect("timestamp");
            assert!(ts >= prev_ts, "timestamps must be monotonic");
            prev_ts = ts;
        }

        let ev1: Value = serde_json::from_str(lines[1]).expect("ev1");
        let ev2: Value = serde_json::from_str(lines[2]).expect("ev2");
        let ev3: Value = serde_json::from_str(lines[3]).expect("ev3");
        assert_eq!(ev1[1], "o");
        assert_eq!(ev1[2], "\x1b[32mok ");
        assert_eq!(ev2[1], "o");
        assert_eq!(ev2[2], "中\x1b[0m\r\n");
        assert_eq!(ev3[1], "r");
        assert_eq!(ev3[2], "140x48");
    }
}
