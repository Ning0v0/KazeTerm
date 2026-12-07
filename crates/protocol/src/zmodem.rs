//! Pure-Rust Zmodem (`rz`/`sz`) auto-start detector, codec (CRC-16/CRC-32, ZDLE, ZHEX/ZBIN/ZBIN32),
//! and async send/receive transfer state machines.

use std::{
    collections::VecDeque,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use core_types::{
    Bytes, ConnectionState, SessionEvent, SessionTransport, TransportError, TransportResult,
    ZmodemDirection, ZmodemProgress, ZmodemState, async_trait,
};
use tokio::{
    fs::File,
    io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt},
    sync::mpsc,
};

use crate::local_pty::SessionEventReceiver;

pub const ZPAD: u8 = b'*';
pub const ZDLE: u8 = 0x18;
pub const ZBIN: u8 = b'A';
pub const ZHEX: u8 = b'B';
pub const ZBIN32: u8 = b'C';
pub const XON: u8 = 0x11;
pub const XOFF: u8 = 0x13;

// Zmodem header frame types
pub const ZRQINIT: u8 = 0;
pub const ZRINIT: u8 = 1;
pub const ZSINIT: u8 = 2;
pub const ZACK: u8 = 3;
pub const ZFILE: u8 = 4;
pub const ZSKIP: u8 = 5;
pub const ZNAK: u8 = 6;
pub const ZABORT: u8 = 7;
pub const ZFIN: u8 = 8;
pub const ZRPOS: u8 = 9;
pub const ZDATA: u8 = 10;
pub const ZEOF: u8 = 11;
pub const ZFERR: u8 = 12;
pub const ZCAN: u8 = 16;

// ZDLE subpacket frame-end markers
pub const ZCRCE: u8 = b'h';
pub const ZCRCG: u8 = b'i';
pub const ZCRCQ: u8 = b'j';
pub const ZCRCW: u8 = b'k';
const ZRUB0: u8 = b'l';
const ZRUB1: u8 = b'm';

// ZRINIT capability flags (stored in flags[3] = ZF0)
pub const CANFDX: u8 = 0x01;
pub const CANOVIO: u8 = 0x02;
pub const CANFC32: u8 = 0x20;

/// Standard Zmodem abort sequence (`CAN * 5` + `BS * 5`).
pub const ZMODEM_CANCEL_SEQ: &[u8] = &[0x18, 0x18, 0x18, 0x18, 0x18, 0x08, 0x08, 0x08, 0x08, 0x08];

const SEND_SUBPACKET_CHUNK: usize = 4096;
const MAX_SUBPACKET_BYTES: usize = 64 * 1024;
const MAX_RETRIES: usize = 8;

/// Compute Zmodem CRC-16 (CCITT polynomial `0x1021`, initial `0x0000`).
pub fn crc16_zmodem(data: &[u8]) -> u16 {
    let mut crc: u16 = 0;
    for &byte in data {
        crc ^= (byte as u16) << 8;
        for _ in 0..8 {
            if crc & 0x8000 != 0 {
                crc = (crc << 1) ^ 0x1021;
            } else {
                crc <<= 1;
            }
        }
    }
    crc
}

/// Compute Zmodem CRC-32 (IEEE 802.3 polynomial `0xEDB88320`).
pub fn crc32_zmodem(data: &[u8]) -> u32 {
    let mut crc: u32 = 0xFFFF_FFFF;
    for &byte in data {
        crc ^= byte as u32;
        for _ in 0..8 {
            if crc & 1 != 0 {
                crc = (crc >> 1) ^ 0xEDB8_8320;
            } else {
                crc >>= 1;
            }
        }
    }
    !crc
}

/// ZDLE-encode outbound payload bytes per Zmodem specification.
pub fn zdle_encode(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len() + data.len() / 8 + 4);
    let mut prev_raw = 0u8;
    for &byte in data {
        let needs_escape = match byte {
            ZDLE | 0x10 | 0x90 | XON | 0x91 | XOFF | 0x93 => true,
            0x40 | 0xC0 if (prev_raw & 0x7F) == b'\r' => true,
            _ => false,
        };
        if needs_escape {
            out.push(ZDLE);
            out.push(byte ^ 0x40);
        } else {
            out.push(byte);
        }
        prev_raw = byte;
    }
    out
}

/// Decode a ZDLE-escaped byte slice (useful for unit tests and frame inspection).
pub fn zdle_decode(encoded: &[u8]) -> TransportResult<Vec<u8>> {
    let mut out = Vec::with_capacity(encoded.len());
    let mut idx = 0;
    while idx < encoded.len() {
        let byte = encoded[idx];
        if byte == ZDLE {
            idx += 1;
            if idx >= encoded.len() {
                return Err(TransportError::Protocol(
                    "truncated ZDLE escape sequence".to_owned(),
                ));
            }
            let next = encoded[idx];
            match next {
                ZRUB0 => out.push(0x7F),
                ZRUB1 => out.push(0xFF),
                _ => out.push(next ^ 0x40),
            }
        } else {
            out.push(byte);
        }
        idx += 1;
    }
    Ok(out)
}

/// Decoded Zmodem control header (`ZRQINIT`, `ZRINIT`, `ZFILE`, `ZDATA`, `ZRPOS`, `ZEOF`, `ZFIN`, etc.).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ZmodemHeader {
    pub frame_type: u8,
    pub flags: [u8; 4],
    pub crc32: bool,
}

impl ZmodemHeader {
    pub fn new(frame_type: u8, flags: [u8; 4], crc32: bool) -> Self {
        Self {
            frame_type,
            flags,
            crc32,
        }
    }

    pub fn from_position(frame_type: u8, pos: u32, crc32: bool) -> Self {
        Self {
            frame_type,
            flags: pos.to_le_bytes(),
            crc32,
        }
    }

    pub fn position(&self) -> u32 {
        u32::from_le_bytes(self.flags)
    }

    fn raw_five(&self) -> [u8; 5] {
        [
            self.frame_type,
            self.flags[0],
            self.flags[1],
            self.flags[2],
            self.flags[3],
        ]
    }

    /// Encode header as ASCII `ZHEX` (`**\x18B...`).
    pub fn encode_hex(&self) -> Vec<u8> {
        let raw = self.raw_five();
        let crc = crc16_zmodem(&raw);
        let mut out = Vec::with_capacity(24);
        out.extend_from_slice(&[ZPAD, ZPAD, ZDLE, ZHEX]);
        for b in raw {
            push_hex_byte(&mut out, b);
        }
        push_hex_byte(&mut out, (crc >> 8) as u8);
        push_hex_byte(&mut out, (crc & 0xFF) as u8);
        out.extend_from_slice(b"\r\n");
        if !matches!(self.frame_type, ZFIN | ZACK) {
            out.push(XON);
        }
        out
    }

    /// Encode header as binary `ZBIN` (CRC-16) or `ZBIN32` (CRC-32) when `self.crc32` is true.
    pub fn encode_bin(&self) -> Vec<u8> {
        let raw = self.raw_five();
        let mut out = Vec::with_capacity(24);
        if self.crc32 {
            let crc = crc32_zmodem(&raw).to_le_bytes();
            out.extend_from_slice(&[ZPAD, ZDLE, ZBIN32]);
            out.extend_from_slice(&zdle_encode(&raw));
            out.extend_from_slice(&zdle_encode(&crc));
        } else {
            let crc = crc16_zmodem(&raw).to_be_bytes();
            out.extend_from_slice(&[ZPAD, ZDLE, ZBIN]);
            out.extend_from_slice(&zdle_encode(&raw));
            out.extend_from_slice(&zdle_encode(&crc));
        }
        out
    }
}

fn push_hex_byte(out: &mut Vec<u8>, byte: u8) {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    out.push(HEX[(byte >> 4) as usize]);
    out.push(HEX[(byte & 0x0F) as usize]);
}

/// Encode a Zmodem data subpacket (`zdle_encode(data) + ZDLE + frame_end + zdle_encode(crc)`).
pub fn encode_subpacket(data: &[u8], frame_end: u8, crc32: bool) -> Vec<u8> {
    let mut out = zdle_encode(data);
    out.push(ZDLE);
    out.push(frame_end);
    if crc32 {
        let mut crc_input = Vec::with_capacity(data.len() + 1);
        crc_input.extend_from_slice(data);
        crc_input.push(frame_end);
        let crc = crc32_zmodem(&crc_input).to_le_bytes();
        out.extend_from_slice(&zdle_encode(&crc));
    } else {
        let mut crc_input = Vec::with_capacity(data.len() + 1);
        crc_input.extend_from_slice(data);
        crc_input.push(frame_end);
        let crc = crc16_zmodem(&crc_input).to_be_bytes();
        out.extend_from_slice(&zdle_encode(&crc));
    }
    out
}

/// Trigger detected by [`ZmodemDetector`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ZmodemDetected {
    pub direction: ZmodemDirection,
    /// Matched trigger bytes plus any trailing bytes from the same input chunk.
    pub trigger_bytes: Vec<u8>,
}

/// Result returned by [`ZmodemDetector::feed`].
#[derive(Debug, Default, PartialEq, Eq)]
pub struct ZmodemDetectOutcome {
    /// Normal terminal bytes before the trigger (never corrupted on false prefixes).
    pub passthrough: Vec<u8>,
    pub detected: Option<ZmodemDetected>,
}

const TRIGGER_LEN: usize = 6;
const TRIGGER_PREFIX_SZ: [u8; TRIGGER_LEN] = [ZPAD, ZPAD, ZDLE, ZHEX, b'0', b'0'];
const TRIGGER_PREFIX_RZ: [u8; TRIGGER_LEN] = [ZPAD, ZPAD, ZDLE, ZHEX, b'0', b'1'];

/// Streaming detector for Zmodem auto-start sequences (`ZRQINIT` = `sz`, `ZRINIT` = `rz`).
#[derive(Debug, Default, Clone)]
pub struct ZmodemDetector {
    pending: Vec<u8>,
}

impl ZmodemDetector {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn reset(&mut self) {
        self.pending.clear();
    }

    /// Inspect `chunk` for Zmodem auto-start triggers without corrupting normal terminal traffic.
    pub fn feed(&mut self, chunk: &[u8]) -> ZmodemDetectOutcome {
        let mut outcome = ZmodemDetectOutcome::default();

        for (idx, &byte) in chunk.iter().enumerate() {
            self.pending.push(byte);

            if self.pending.len() == TRIGGER_LEN {
                let direction = if self.pending.as_slice() == TRIGGER_PREFIX_SZ {
                    Some(ZmodemDirection::Receive)
                } else if self.pending.as_slice() == TRIGGER_PREFIX_RZ {
                    Some(ZmodemDirection::Send)
                } else {
                    None
                };

                if let Some(dir) = direction {
                    let mut trigger_bytes = std::mem::take(&mut self.pending);
                    trigger_bytes.extend_from_slice(&chunk[idx + 1..]);
                    outcome.detected = Some(ZmodemDetected {
                        direction: dir,
                        trigger_bytes,
                    });
                    return outcome;
                }
            }

            // Shift oldest bytes into passthrough until `pending` is a valid prefix of either trigger.
            while !self.pending.is_empty() && !is_valid_trigger_prefix(&self.pending) {
                let dropped = self.pending.remove(0);
                outcome.passthrough.push(dropped);
            }
        }

        outcome
    }
}

fn is_valid_trigger_prefix(buf: &[u8]) -> bool {
    let n = buf.len();
    n <= TRIGGER_LEN && (TRIGGER_PREFIX_SZ[..n] == *buf || TRIGGER_PREFIX_RZ[..n] == *buf)
}

/// Async byte stream abstraction for Zmodem transfers (testable in memory & over [`SessionTransport`]).
#[async_trait]
pub trait ZmodemChannel: Send {
    async fn recv_chunk(&mut self) -> TransportResult<Option<Bytes>>;
    async fn send_bytes(&mut self, data: Bytes) -> TransportResult<()>;
}

/// Production [`ZmodemChannel`] bridging [`SessionEventReceiver`] and [`SessionTransport`].
pub struct TransportZmodemChannel<'a> {
    pub events: &'a mut SessionEventReceiver,
    pub transport: &'a Arc<dyn SessionTransport>,
    pub on_state_change: Option<&'a (dyn Fn(&ConnectionState) + Send + Sync)>,
}

#[async_trait]
impl ZmodemChannel for TransportZmodemChannel<'_> {
    async fn recv_chunk(&mut self) -> TransportResult<Option<Bytes>> {
        while let Some(evt) = self.events.recv().await {
            match evt {
                SessionEvent::Output(bytes) if !bytes.is_empty() => return Ok(Some(bytes)),
                SessionEvent::StateChanged(state) => {
                    if let Some(hook) = self.on_state_change {
                        hook(&state);
                    }
                    if matches!(state, ConnectionState::Disconnected { .. }) {
                        return Ok(None);
                    }
                }
                _ => {}
            }
        }
        Ok(None)
    }

    async fn send_bytes(&mut self, data: Bytes) -> TransportResult<()> {
        self.transport.send_input(data).await
    }
}

/// Progress callback invoked by [`receive_zmodem`] and [`send_zmodem`].
pub type ZmodemProgressCallback = Arc<dyn Fn(ZmodemProgress) + Send + Sync>;

/// Metadata for one file received via [`receive_zmodem`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ZmodemReceivedFile {
    pub file_name: String,
    pub saved_path: PathBuf,
    pub bytes: u64,
}

/// Metadata for one file sent via [`send_zmodem`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ZmodemSentFile {
    pub file_name: String,
    pub bytes: u64,
}

struct ZmodemStreamReader<'a, C: ZmodemChannel> {
    channel: &'a mut C,
    buf: VecDeque<u8>,
    cancel: &'a AtomicBool,
    consecutive_cans: usize,
}

impl<'a, C: ZmodemChannel> ZmodemStreamReader<'a, C> {
    fn new(channel: &'a mut C, initial: &[u8], cancel: &'a AtomicBool) -> Self {
        let mut buf = VecDeque::with_capacity(initial.len() + 256);
        buf.extend(initial);
        Self {
            channel,
            buf,
            cancel,
            consecutive_cans: 0,
        }
    }

    fn check_cancel(&self) -> TransportResult<()> {
        if self.cancel.load(Ordering::Acquire) {
            Err(TransportError::Cancelled)
        } else {
            Ok(())
        }
    }

    async fn read_raw_byte(&mut self) -> TransportResult<u8> {
        self.check_cancel()?;
        while self.buf.is_empty() {
            let Some(chunk) = self.channel.recv_chunk().await? else {
                return Err(TransportError::Closed);
            };
            self.check_cancel()?;
            self.buf.extend(chunk.iter().copied());
        }
        let byte = self.buf.pop_front().expect("checked non-empty");
        if byte == ZDLE {
            self.consecutive_cans += 1;
            if self.consecutive_cans >= 5 {
                return Err(TransportError::Cancelled);
            }
        } else {
            self.consecutive_cans = 0;
        }
        Ok(byte)
    }

    async fn read_hex_nibble(&mut self) -> TransportResult<u8> {
        let b = self.read_raw_byte().await?;
        match b {
            b'0'..=b'9' => Ok(b - b'0'),
            b'a'..=b'f' => Ok(b - b'a' + 10),
            b'A'..=b'F' => Ok(b - b'A' + 10),
            _ => Err(TransportError::Protocol(format!(
                "invalid hex digit in ZHEX header: 0x{b:02X}"
            ))),
        }
    }

    async fn read_hex_byte(&mut self) -> TransportResult<u8> {
        let hi = self.read_hex_nibble().await?;
        let lo = self.read_hex_nibble().await?;
        Ok((hi << 4) | lo)
    }

    async fn read_zdle_byte(&mut self) -> TransportResult<ZdleRead> {
        loop {
            let b = self.read_raw_byte().await?;
            match b {
                XON | XOFF => continue,
                ZDLE => {
                    let next = self.read_raw_byte().await?;
                    return match next {
                        ZCRCE | ZCRCG | ZCRCQ | ZCRCW => Ok(ZdleRead::FrameEnd(next)),
                        ZRUB0 => Ok(ZdleRead::Byte(0x7F)),
                        ZRUB1 => Ok(ZdleRead::Byte(0xFF)),
                        _ => Ok(ZdleRead::Byte(next ^ 0x40)),
                    };
                }
                _ => return Ok(ZdleRead::Byte(b)),
            }
        }
    }

    async fn read_zdle_data_byte(&mut self) -> TransportResult<u8> {
        match self.read_zdle_byte().await? {
            ZdleRead::Byte(b) => Ok(b),
            ZdleRead::FrameEnd(end) => Err(TransportError::Protocol(format!(
                "unexpected frame-end marker 0x{end:02X} inside header/CRC"
            ))),
        }
    }

    async fn read_header(&mut self) -> TransportResult<ZmodemHeader> {
        loop {
            let mut b = self.read_raw_byte().await?;
            while b != ZPAD {
                b = self.read_raw_byte().await?;
            }
            // Accept 1 or 2 ZPAD bytes before ZDLE
            let mut next = self.read_raw_byte().await?;
            if next == ZPAD {
                next = self.read_raw_byte().await?;
            }
            if next != ZDLE {
                continue;
            }

            let kind = self.read_raw_byte().await?;
            match kind {
                ZHEX => {
                    let mut raw = [0u8; 5];
                    for slot in &mut raw {
                        *slot = self.read_hex_byte().await?;
                    }
                    let crc_hi = self.read_hex_byte().await?;
                    let crc_lo = self.read_hex_byte().await?;
                    let got_crc = u16::from_be_bytes([crc_hi, crc_lo]);
                    let expected_crc = crc16_zmodem(&raw);
                    if got_crc != expected_crc {
                        return Err(TransportError::Protocol(
                            "ZHEX header CRC-16 mismatch".to_owned(),
                        ));
                    }
                    // Consume trailing CR/LF/XON if already buffered
                    while let Some(&peek) = self.buf.front() {
                        if matches!(peek, b'\r' | b'\n' | XON | XOFF) {
                            self.buf.pop_front();
                        } else {
                            break;
                        }
                    }
                    return Ok(ZmodemHeader::new(
                        raw[0],
                        [raw[1], raw[2], raw[3], raw[4]],
                        false,
                    ));
                }
                ZBIN => {
                    let mut raw = [0u8; 5];
                    for slot in &mut raw {
                        *slot = self.read_zdle_data_byte().await?;
                    }
                    let crc_hi = self.read_zdle_data_byte().await?;
                    let crc_lo = self.read_zdle_data_byte().await?;
                    let got_crc = u16::from_be_bytes([crc_hi, crc_lo]);
                    if got_crc != crc16_zmodem(&raw) {
                        return Err(TransportError::Protocol(
                            "ZBIN header CRC-16 mismatch".to_owned(),
                        ));
                    }
                    return Ok(ZmodemHeader::new(
                        raw[0],
                        [raw[1], raw[2], raw[3], raw[4]],
                        false,
                    ));
                }
                ZBIN32 => {
                    let mut raw = [0u8; 5];
                    for slot in &mut raw {
                        *slot = self.read_zdle_data_byte().await?;
                    }
                    let mut crc_bytes = [0u8; 4];
                    for slot in &mut crc_bytes {
                        *slot = self.read_zdle_data_byte().await?;
                    }
                    let got_crc = u32::from_le_bytes(crc_bytes);
                    if got_crc != crc32_zmodem(&raw) {
                        return Err(TransportError::Protocol(
                            "ZBIN32 header CRC-32 mismatch".to_owned(),
                        ));
                    }
                    return Ok(ZmodemHeader::new(
                        raw[0],
                        [raw[1], raw[2], raw[3], raw[4]],
                        true,
                    ));
                }
                _ => continue,
            }
        }
    }

    async fn read_subpacket(&mut self, crc32: bool) -> TransportResult<(Vec<u8>, u8)> {
        let mut data = Vec::new();
        let frame_end = loop {
            match self.read_zdle_byte().await? {
                ZdleRead::Byte(b) => {
                    if data.len() >= MAX_SUBPACKET_BYTES {
                        return Err(TransportError::Protocol(
                            "Zmodem subpacket exceeded maximum size".to_owned(),
                        ));
                    }
                    data.push(b);
                }
                ZdleRead::FrameEnd(end) => break end,
            }
        };

        let mut crc_input = Vec::with_capacity(data.len() + 1);
        crc_input.extend_from_slice(&data);
        crc_input.push(frame_end);

        if crc32 {
            let mut crc_bytes = [0u8; 4];
            for slot in &mut crc_bytes {
                *slot = self.read_zdle_data_byte().await?;
            }
            if u32::from_le_bytes(crc_bytes) != crc32_zmodem(&crc_input) {
                return Err(TransportError::Protocol(
                    "Zmodem subpacket CRC-32 mismatch".to_owned(),
                ));
            }
        } else {
            let hi = self.read_zdle_data_byte().await?;
            let lo = self.read_zdle_data_byte().await?;
            if u16::from_be_bytes([hi, lo]) != crc16_zmodem(&crc_input) {
                return Err(TransportError::Protocol(
                    "Zmodem subpacket CRC-16 mismatch".to_owned(),
                ));
            }
        }

        Ok((data, frame_end))
    }

    fn drain_oo(&mut self) {
        while matches!(self.buf.front(), Some(&b'O' | &b'\r' | &b'\n')) {
            self.buf.pop_front();
        }
    }
}

enum ZdleRead {
    Byte(u8),
    FrameEnd(u8),
}

async fn send_cancel<C: ZmodemChannel>(channel: &mut C) {
    let _ = channel
        .send_bytes(Bytes::from_static(ZMODEM_CANCEL_SEQ))
        .await;
}

fn emit_progress(
    cb: Option<&ZmodemProgressCallback>,
    direction: ZmodemDirection,
    file_name: &str,
    bytes_transferred: u64,
    total_bytes: Option<u64>,
    state: ZmodemState,
) {
    if let Some(cb) = cb {
        cb(ZmodemProgress {
            direction,
            file_name: file_name.to_owned(),
            bytes_transferred,
            total_bytes,
            state,
        });
    }
}

fn parse_zfile_info(payload: &[u8]) -> (String, Option<u64>) {
    let mut parts = payload.split(|&b| b == 0);
    let raw_name = parts
        .next()
        .map(|s| String::from_utf8_lossy(s).into_owned())
        .unwrap_or_default();
    let sanitized_name = sanitize_zmodem_filename(&raw_name);

    let total_bytes = parts.next().and_then(|meta| {
        let meta_str = std::str::from_utf8(meta).ok()?;
        meta_str
            .split_whitespace()
            .next()
            .and_then(|tok| tok.parse::<u64>().ok())
    });

    (sanitized_name, total_bytes)
}

fn sanitize_zmodem_filename(raw: &str) -> String {
    let normalized = raw.replace('\\', "/");
    let candidate = Path::new(&normalized)
        .file_name()
        .and_then(|n| n.to_str())
        .map(str::trim)
        .filter(|n| !n.is_empty() && *n != "." && *n != "..");
    candidate.unwrap_or("zmodem_download.bin").to_owned()
}

fn unique_download_path(dir: &Path, file_name: &str) -> PathBuf {
    let candidate = dir.join(file_name);
    if !candidate.exists() {
        return candidate;
    }
    let path = Path::new(file_name);
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("download");
    let ext = path.extension().and_then(|e| e.to_str());
    for n in 1..10_000 {
        let alt_name = match ext {
            Some(ext) if !ext.is_empty() => format!("{stem} ({n}).{ext}"),
            _ => format!("{stem} ({n})"),
        };
        let alt = dir.join(alt_name);
        if !alt.exists() {
            return alt;
        }
    }
    dir.join(format!("{stem}.part"))
}

/// Receive one or more files over Zmodem (`sz` on remote -> local `download_dir`).
pub async fn receive_zmodem<C: ZmodemChannel>(
    channel: &mut C,
    initial_bytes: &[u8],
    download_dir: &Path,
    cancel: &Arc<AtomicBool>,
    progress: Option<&ZmodemProgressCallback>,
) -> TransportResult<Vec<ZmodemReceivedFile>> {
    tokio::fs::create_dir_all(download_dir).await?;
    let zrinit = ZmodemHeader::new(ZRINIT, [0, 0, 0, CANFDX | CANOVIO | CANFC32], false);

    let mut received = Vec::new();
    let mut reader = ZmodemStreamReader::new(channel, initial_bytes, cancel);
    let mut sent_initial_zrinit = false;

    loop {
        let header = match reader.read_header().await {
            Ok(h) => h,
            Err(TransportError::Cancelled) => {
                send_cancel(reader.channel).await;
                emit_progress(
                    progress,
                    ZmodemDirection::Receive,
                    "",
                    0,
                    None,
                    ZmodemState::Cancelled,
                );
                return Err(TransportError::Cancelled);
            }
            Err(err) => {
                emit_progress(
                    progress,
                    ZmodemDirection::Receive,
                    "",
                    0,
                    None,
                    ZmodemState::Failed {
                        message: err.to_string(),
                    },
                );
                return Err(err);
            }
        };

        match header.frame_type {
            ZRQINIT => {
                if !sent_initial_zrinit {
                    emit_progress(
                        progress,
                        ZmodemDirection::Receive,
                        "negotiating",
                        0,
                        None,
                        ZmodemState::Negotiating,
                    );
                }
                sent_initial_zrinit = true;
                reader
                    .channel
                    .send_bytes(Bytes::from(zrinit.encode_hex()))
                    .await?;
            }
            ZSINIT => {
                let _ = reader.read_subpacket(header.crc32).await?;
                let zack = ZmodemHeader::from_position(ZACK, 0, false);
                reader
                    .channel
                    .send_bytes(Bytes::from(zack.encode_hex()))
                    .await?;
            }
            ZFILE => {
                let (info_bytes, _) = reader.read_subpacket(header.crc32).await?;
                let (file_name, total_bytes) = parse_zfile_info(&info_bytes);
                let save_path = unique_download_path(download_dir, &file_name);
                let mut file = File::create(&save_path).await?;
                let mut bytes_written = 0u64;

                emit_progress(
                    progress,
                    ZmodemDirection::Receive,
                    &file_name,
                    0,
                    total_bytes,
                    ZmodemState::Transferring,
                );

                let zrpos = ZmodemHeader::from_position(ZRPOS, 0, false);
                reader
                    .channel
                    .send_bytes(Bytes::from(zrpos.encode_hex()))
                    .await?;

                let mut retries = 0usize;
                loop {
                    let data_hdr = match reader.read_header().await {
                        Ok(h) => h,
                        Err(TransportError::Cancelled) => {
                            drop(file);
                            let _ = tokio::fs::remove_file(&save_path).await;
                            send_cancel(reader.channel).await;
                            emit_progress(
                                progress,
                                ZmodemDirection::Receive,
                                &file_name,
                                bytes_written,
                                total_bytes,
                                ZmodemState::Cancelled,
                            );
                            return Err(TransportError::Cancelled);
                        }
                        Err(err) => {
                            retries += 1;
                            if retries > MAX_RETRIES {
                                drop(file);
                                let _ = tokio::fs::remove_file(&save_path).await;
                                emit_progress(
                                    progress,
                                    ZmodemDirection::Receive,
                                    &file_name,
                                    bytes_written,
                                    total_bytes,
                                    ZmodemState::Failed {
                                        message: err.to_string(),
                                    },
                                );
                                return Err(err);
                            }
                            let retry_pos =
                                ZmodemHeader::from_position(ZRPOS, bytes_written as u32, false);
                            reader
                                .channel
                                .send_bytes(Bytes::from(retry_pos.encode_hex()))
                                .await?;
                            continue;
                        }
                    };

                    match data_hdr.frame_type {
                        ZDATA => {
                            let offset = data_hdr.position() as u64;
                            if offset != bytes_written {
                                let retry_pos =
                                    ZmodemHeader::from_position(ZRPOS, bytes_written as u32, false);
                                reader
                                    .channel
                                    .send_bytes(Bytes::from(retry_pos.encode_hex()))
                                    .await?;
                                continue;
                            }
                            loop {
                                match reader.read_subpacket(data_hdr.crc32).await {
                                    Ok((chunk, end)) => {
                                        retries = 0;
                                        if !chunk.is_empty() {
                                            file.write_all(&chunk).await?;
                                            bytes_written =
                                                bytes_written.saturating_add(chunk.len() as u64);
                                        }
                                        emit_progress(
                                            progress,
                                            ZmodemDirection::Receive,
                                            &file_name,
                                            bytes_written,
                                            total_bytes,
                                            ZmodemState::Transferring,
                                        );
                                        match end {
                                            ZCRCG => continue,
                                            ZCRCQ => {
                                                let ack = ZmodemHeader::from_position(
                                                    ZACK,
                                                    bytes_written as u32,
                                                    false,
                                                );
                                                reader
                                                    .channel
                                                    .send_bytes(Bytes::from(ack.encode_hex()))
                                                    .await?;
                                                continue;
                                            }
                                            ZCRCW => {
                                                let ack = ZmodemHeader::from_position(
                                                    ZACK,
                                                    bytes_written as u32,
                                                    false,
                                                );
                                                reader
                                                    .channel
                                                    .send_bytes(Bytes::from(ack.encode_hex()))
                                                    .await?;
                                                break;
                                            }
                                            _ => break,
                                        }
                                    }
                                    Err(TransportError::Cancelled) => {
                                        drop(file);
                                        let _ = tokio::fs::remove_file(&save_path).await;
                                        send_cancel(reader.channel).await;
                                        emit_progress(
                                            progress,
                                            ZmodemDirection::Receive,
                                            &file_name,
                                            bytes_written,
                                            total_bytes,
                                            ZmodemState::Cancelled,
                                        );
                                        return Err(TransportError::Cancelled);
                                    }
                                    Err(err) => {
                                        retries += 1;
                                        if retries > MAX_RETRIES {
                                            drop(file);
                                            let _ = tokio::fs::remove_file(&save_path).await;
                                            emit_progress(
                                                progress,
                                                ZmodemDirection::Receive,
                                                &file_name,
                                                bytes_written,
                                                total_bytes,
                                                ZmodemState::Failed {
                                                    message: err.to_string(),
                                                },
                                            );
                                            return Err(err);
                                        }
                                        let retry_pos = ZmodemHeader::from_position(
                                            ZRPOS,
                                            bytes_written as u32,
                                            false,
                                        );
                                        reader
                                            .channel
                                            .send_bytes(Bytes::from(retry_pos.encode_hex()))
                                            .await?;
                                        break;
                                    }
                                }
                            }
                        }
                        ZEOF => {
                            let eof_pos = data_hdr.position() as u64;
                            if eof_pos != bytes_written {
                                let retry_pos =
                                    ZmodemHeader::from_position(ZRPOS, bytes_written as u32, false);
                                reader
                                    .channel
                                    .send_bytes(Bytes::from(retry_pos.encode_hex()))
                                    .await?;
                                continue;
                            }
                            file.flush().await?;
                            emit_progress(
                                progress,
                                ZmodemDirection::Receive,
                                &file_name,
                                bytes_written,
                                total_bytes.or(Some(bytes_written)),
                                ZmodemState::Completed,
                            );
                            received.push(ZmodemReceivedFile {
                                file_name,
                                saved_path: save_path,
                                bytes: bytes_written,
                            });
                            reader
                                .channel
                                .send_bytes(Bytes::from(zrinit.encode_hex()))
                                .await?;
                            break;
                        }
                        ZCAN | ZABORT => {
                            drop(file);
                            let _ = tokio::fs::remove_file(&save_path).await;
                            send_cancel(reader.channel).await;
                            emit_progress(
                                progress,
                                ZmodemDirection::Receive,
                                &file_name,
                                bytes_written,
                                total_bytes,
                                ZmodemState::Cancelled,
                            );
                            return Err(TransportError::Cancelled);
                        }
                        _ => {}
                    }
                }
            }
            ZFIN => {
                let zfin = ZmodemHeader::from_position(ZFIN, 0, false);
                reader
                    .channel
                    .send_bytes(Bytes::from(zfin.encode_hex()))
                    .await?;
                reader.drain_oo();
                return Ok(received);
            }
            ZCAN | ZABORT => {
                send_cancel(reader.channel).await;
                emit_progress(
                    progress,
                    ZmodemDirection::Receive,
                    "",
                    0,
                    None,
                    ZmodemState::Cancelled,
                );
                return Err(TransportError::Cancelled);
            }
            _ => {}
        }
    }
}

/// Send a local file over Zmodem (`rz` waiting on remote <- `file_path`).
pub async fn send_zmodem<C: ZmodemChannel>(
    channel: &mut C,
    initial_bytes: &[u8],
    file_path: &Path,
    cancel: &Arc<AtomicBool>,
    progress: Option<&ZmodemProgressCallback>,
) -> TransportResult<ZmodemSentFile> {
    let file_name = file_path
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|n| !n.is_empty())
        .ok_or_else(|| {
            TransportError::Protocol(format!(
                "invalid local file path for Zmodem send: {}",
                file_path.display()
            ))
        })?
        .to_owned();

    let mut file = File::open(file_path).await?;
    let total_bytes = file.metadata().await?.len();

    emit_progress(
        progress,
        ZmodemDirection::Send,
        &file_name,
        0,
        Some(total_bytes),
        ZmodemState::Negotiating,
    );

    let mut reader = ZmodemStreamReader::new(channel, initial_bytes, cancel);
    let use_crc32 = loop {
        let hdr = match reader.read_header().await {
            Ok(h) => h,
            Err(TransportError::Cancelled) => {
                send_cancel(reader.channel).await;
                emit_progress(
                    progress,
                    ZmodemDirection::Send,
                    &file_name,
                    0,
                    Some(total_bytes),
                    ZmodemState::Cancelled,
                );
                return Err(TransportError::Cancelled);
            }
            Err(err) => {
                emit_progress(
                    progress,
                    ZmodemDirection::Send,
                    &file_name,
                    0,
                    Some(total_bytes),
                    ZmodemState::Failed {
                        message: err.to_string(),
                    },
                );
                return Err(err);
            }
        };

        match hdr.frame_type {
            ZRINIT => break (hdr.flags[3] & CANFC32) != 0,
            ZCHALLENGE_OR_ZRQINIT => {
                let zrq = ZmodemHeader::from_position(ZRQINIT, 0, false);
                reader
                    .channel
                    .send_bytes(Bytes::from(zrq.encode_hex()))
                    .await?;
            }
            ZCAN | ZABORT => {
                send_cancel(reader.channel).await;
                emit_progress(
                    progress,
                    ZmodemDirection::Send,
                    &file_name,
                    0,
                    Some(total_bytes),
                    ZmodemState::Cancelled,
                );
                return Err(TransportError::Cancelled);
            }
            _ => {}
        }
    };

    // Send ZFILE header + ZCRCW metadata subpacket
    let zfile_hdr = ZmodemHeader::new(ZFILE, [0, 0, 0, 0], use_crc32);
    let mut zfile_frame = zfile_hdr.encode_bin();
    let meta = format!("{file_name}\0{total_bytes} 0 0 0 1 {total_bytes}\0");
    zfile_frame.extend_from_slice(&encode_subpacket(meta.as_bytes(), ZCRCW, use_crc32));
    reader.channel.send_bytes(Bytes::from(zfile_frame)).await?;

    let mut offset: u64 = loop {
        let hdr = reader.read_header().await?;
        match hdr.frame_type {
            ZRPOS => break hdr.position() as u64,
            ZSKIP => {
                let zfin = ZmodemHeader::from_position(ZFIN, 0, false);
                reader
                    .channel
                    .send_bytes(Bytes::from(zfin.encode_hex()))
                    .await?;
                let _ = reader.read_header().await;
                reader.channel.send_bytes(Bytes::from_static(b"OO")).await?;
                emit_progress(
                    progress,
                    ZmodemDirection::Send,
                    &file_name,
                    0,
                    Some(total_bytes),
                    ZmodemState::Completed,
                );
                return Ok(ZmodemSentFile {
                    file_name,
                    bytes: 0,
                });
            }
            ZACK => continue,
            ZCAN | ZABORT => {
                send_cancel(reader.channel).await;
                emit_progress(
                    progress,
                    ZmodemDirection::Send,
                    &file_name,
                    0,
                    Some(total_bytes),
                    ZmodemState::Cancelled,
                );
                return Err(TransportError::Cancelled);
            }
            _ => continue,
        }
    };

    'send_file: loop {
        if cancel.load(Ordering::Acquire) {
            send_cancel(reader.channel).await;
            emit_progress(
                progress,
                ZmodemDirection::Send,
                &file_name,
                offset,
                Some(total_bytes),
                ZmodemState::Cancelled,
            );
            return Err(TransportError::Cancelled);
        }

        file.seek(std::io::SeekFrom::Start(offset)).await?;
        let zdata_hdr = ZmodemHeader::from_position(ZDATA, offset as u32, use_crc32);
        reader
            .channel
            .send_bytes(Bytes::from(zdata_hdr.encode_bin()))
            .await?;

        let mut chunk_buf = vec![0u8; SEND_SUBPACKET_CHUNK];
        let mut sent = offset;
        loop {
            if cancel.load(Ordering::Acquire) {
                send_cancel(reader.channel).await;
                emit_progress(
                    progress,
                    ZmodemDirection::Send,
                    &file_name,
                    sent,
                    Some(total_bytes),
                    ZmodemState::Cancelled,
                );
                return Err(TransportError::Cancelled);
            }

            let n = file.read(&mut chunk_buf).await?;
            if n == 0 {
                if sent == offset {
                    // Empty file or already at EOF: emit zero-byte ZCRCE subpacket before ZEOF.
                    let empty_pkt = encode_subpacket(&[], ZCRCE, use_crc32);
                    reader.channel.send_bytes(Bytes::from(empty_pkt)).await?;
                }
                break;
            }
            let next_pos = sent.saturating_add(n as u64);
            let frame_end = if next_pos >= total_bytes {
                ZCRCE
            } else {
                ZCRCG
            };
            let pkt = encode_subpacket(&chunk_buf[..n], frame_end, use_crc32);
            reader.channel.send_bytes(Bytes::from(pkt)).await?;
            sent = next_pos;

            emit_progress(
                progress,
                ZmodemDirection::Send,
                &file_name,
                sent,
                Some(total_bytes),
                ZmodemState::Transferring,
            );

            if frame_end == ZCRCE {
                break;
            }
        }

        let zeof = ZmodemHeader::from_position(ZEOF, sent as u32, false);
        reader
            .channel
            .send_bytes(Bytes::from(zeof.encode_hex()))
            .await?;

        loop {
            let hdr = reader.read_header().await?;
            match hdr.frame_type {
                ZRINIT => {
                    let zfin = ZmodemHeader::from_position(ZFIN, 0, false);
                    reader
                        .channel
                        .send_bytes(Bytes::from(zfin.encode_hex()))
                        .await?;
                    // Wait for remote ZFIN acknowledgment then send "OO"
                    while let Ok(ack) = reader.read_header().await {
                        if matches!(ack.frame_type, ZFIN | ZCAN) {
                            break;
                        }
                    }
                    reader.channel.send_bytes(Bytes::from_static(b"OO")).await?;
                    emit_progress(
                        progress,
                        ZmodemDirection::Send,
                        &file_name,
                        sent,
                        Some(total_bytes),
                        ZmodemState::Completed,
                    );
                    return Ok(ZmodemSentFile {
                        file_name,
                        bytes: sent,
                    });
                }
                ZRPOS => {
                    offset = hdr.position() as u64;
                    continue 'send_file;
                }
                ZACK => continue,
                ZCAN | ZABORT => {
                    send_cancel(reader.channel).await;
                    emit_progress(
                        progress,
                        ZmodemDirection::Send,
                        &file_name,
                        sent,
                        Some(total_bytes),
                        ZmodemState::Cancelled,
                    );
                    return Err(TransportError::Cancelled);
                }
                _ => continue,
            }
        }
    }
}

const ZCHALLENGE_OR_ZRQINIT: u8 = ZRQINIT;

/// In-memory bidirectional [`ZmodemChannel`] useful for unit & integration tests.
pub struct ChannelZmodemIo {
    rx: mpsc::Receiver<Bytes>,
    tx: mpsc::Sender<Bytes>,
}

impl ChannelZmodemIo {
    pub fn pair(capacity: usize) -> (Self, Self) {
        let (a_tx, a_rx) = mpsc::channel(capacity);
        let (b_tx, b_rx) = mpsc::channel(capacity);
        (Self { rx: a_rx, tx: b_tx }, Self { rx: b_rx, tx: a_tx })
    }
}

#[async_trait]
impl ZmodemChannel for ChannelZmodemIo {
    async fn recv_chunk(&mut self) -> TransportResult<Option<Bytes>> {
        Ok(self.rx.recv().await)
    }

    async fn send_bytes(&mut self, data: Bytes) -> TransportResult<()> {
        self.tx.send(data).await.map_err(|_| TransportError::Closed)
    }
}

#[cfg(test)]
mod tests {
    use tempfile::tempdir;

    use super::*;

    #[test]
    fn crc16_crc32_and_zdle_round_trip_cover_control_and_cr_at_edge_cases() {
        assert_eq!(crc16_zmodem(b"123456789"), 0x31C3);
        assert_eq!(crc32_zmodem(b"123456789"), 0xCBF4_3926);

        let mut all_bytes: Vec<u8> = (0u8..=255u8).collect();
        all_bytes.extend_from_slice(b"\r@\r\xC0\x18\x11\x13\x10\x91\x93");
        let encoded = zdle_encode(&all_bytes);
        assert!(!encoded.contains(&XON));
        assert!(!encoded.contains(&XOFF));
        let decoded = zdle_decode(&encoded).expect("zdle decode");
        assert_eq!(decoded, all_bytes);

        let hdr = ZmodemHeader::from_position(ZRPOS, 0x1234_5678, true);
        assert_eq!(hdr.position(), 0x1234_5678);
        let hex = hdr.encode_hex();
        assert!(hex.starts_with(b"**\x18B09"));
    }

    #[test]
    fn zmodem_detector_handles_split_chunks_and_preserves_normal_text() {
        let mut detector = ZmodemDetector::new();

        // False prefix "**hello" must flush intact
        let o1 = detector.feed(b"**hello ");
        assert_eq!(o1.passthrough, b"**hello ");
        assert!(o1.detected.is_none());

        // Split sz trigger across 1-byte chunks with preceding '*' and trailing bytes
        let stream = b"prompt> ***\x18B00000000000000\r\n";
        let mut passthrough = Vec::new();
        let mut detected = None;
        for chunk in stream.chunks(1) {
            let out = detector.feed(chunk);
            passthrough.extend_from_slice(&out.passthrough);
            if let Some(d) = out.detected {
                detected = Some(d);
                break;
            }
        }
        assert_eq!(passthrough, b"prompt> *");
        let d = detected.expect("expected sz trigger");
        assert_eq!(d.direction, ZmodemDirection::Receive);
        assert_eq!(d.trigger_bytes, b"**\x18B00");

        // Reset and detect split rz trigger
        detector.reset();
        let p1 = detector.feed(b"rz\r\n**\x18");
        assert_eq!(p1.passthrough, b"rz\r\n");
        assert!(p1.detected.is_none());
        let p2 = detector.feed(b"B0100000023be50\r\n");
        assert!(p2.passthrough.is_empty());
        let d2 = p2.detected.expect("expected rz trigger");
        assert_eq!(d2.direction, ZmodemDirection::Send);
        assert!(d2.trigger_bytes.starts_with(b"**\x18B01"));
    }

    #[tokio::test]
    async fn loopback_zmodem_sz_receive_and_rz_send_transfer_byte_for_byte_and_cancel() {
        let dir = tempdir().expect("tempdir");
        let src_path = dir.path().join("firmware-blob.bin");
        let recv_dir = dir.path().join("downloads");

        // >20 KiB binary payload containing ZDLE, XON/XOFF, CR-@, NUL, and 0xFF bytes
        let mut payload = Vec::with_capacity(22 * 1024);
        for i in 0..(22 * 1024) {
            payload.push((i % 256) as u8);
        }
        payload.extend_from_slice(b"\r@\r\xC0\x18\x11\x13\x10\x00\xFF");
        tokio::fs::write(&src_path, &payload)
            .await
            .expect("write src");

        // 1) Simulate remote `sz`: sender sends ZRQINIT, detector on receiver catches it, both transfer.
        let (mut sender_io, mut receiver_io) = ChannelZmodemIo::pair(64);
        let zrqinit = ZmodemHeader::from_position(ZRQINIT, 0, false).encode_hex();

        let mut detector = ZmodemDetector::new();
        let det = detector.feed(&zrqinit);
        assert!(det.passthrough.is_empty());
        let detected = det.detected.expect("detect ZRQINIT");
        assert_eq!(detected.direction, ZmodemDirection::Receive);

        let send_cancel = Arc::new(AtomicBool::new(false));
        let recv_cancel = Arc::new(AtomicBool::new(false));
        let recv_events = Arc::new(std::sync::Mutex::new(Vec::<ZmodemProgress>::new()));
        let recv_cb: ZmodemProgressCallback = {
            let log = Arc::clone(&recv_events);
            Arc::new(move |p| log.lock().expect("lock").push(p))
        };

        // Prime sender with a ZRINIT-waiting state by sending ZRQINIT then running send_zmodem,
        // or directly connect receive_zmodem against send_zmodem.
        let src_clone = src_path.clone();
        let recv_dir_clone = recv_dir.clone();
        let send_cancel_c = Arc::clone(&send_cancel);
        let recv_cancel_c = Arc::clone(&recv_cancel);

        let (send_res, recv_res) = tokio::join!(
            send_zmodem(&mut sender_io, &[], &src_clone, &send_cancel_c, None),
            receive_zmodem(
                &mut receiver_io,
                &detected.trigger_bytes,
                &recv_dir_clone,
                &recv_cancel_c,
                Some(&recv_cb),
            )
        );

        let sent = send_res.expect("send_zmodem succeeds");
        let recvd = recv_res.expect("receive_zmodem succeeds");
        assert_eq!(sent.file_name, "firmware-blob.bin");
        assert_eq!(sent.bytes, payload.len() as u64);
        assert_eq!(recvd.len(), 1);
        assert_eq!(recvd[0].file_name, "firmware-blob.bin");
        assert_eq!(recvd[0].bytes, payload.len() as u64);

        let downloaded = tokio::fs::read(&recvd[0].saved_path)
            .await
            .expect("read received file");
        assert_eq!(downloaded, payload);
        assert!(
            recv_events
                .lock()
                .expect("lock")
                .iter()
                .any(|p| p.state == ZmodemState::Completed)
        );

        // 2) Simulate remote `rz` cancel (`CAN * 5`): receiver sends ZRINIT, client cancels immediately.
        let (mut rz_remote, mut rz_local) = ChannelZmodemIo::pair(16);
        let zrinit = ZmodemHeader::new(ZRINIT, [0, 0, 0, CANFDX | CANOVIO | CANFC32], false);
        let mut det2 = ZmodemDetector::new();
        let det_rz = det2.feed(&zrinit.encode_hex()).detected.expect("detect rz");
        assert_eq!(det_rz.direction, ZmodemDirection::Send);

        let cancel_flag = Arc::new(AtomicBool::new(true));
        let cancel_res = send_zmodem(
            &mut rz_local,
            &det_rz.trigger_bytes,
            &src_path,
            &cancel_flag,
            None,
        )
        .await;
        assert!(matches!(cancel_res, Err(TransportError::Cancelled)));

        let sent_cancel = rz_remote.recv_chunk().await.expect("recv cancel");
        assert_eq!(sent_cancel.as_deref(), Some(ZMODEM_CANCEL_SEQ));
    }
}
