//! Stream-safe `OSC 7` working-directory tracker and RFC 8089 `file://` URI parser.

/// Maximum buffered `OSC 7` payload bytes retained per sequence (`8 KiB`).
pub const MAX_OSC7_PAYLOAD_BYTES: usize = 8 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum ParserState {
    #[default]
    Ground,
    SawEsc,
    SawOsc,
    SawCode7,
    InPayload,
    InPayloadEsc,
    Overflow,
    OverflowEsc,
}

/// Streaming zero-allocation-hot-path tracker for terminal `OSC 7` working-directory sequences.
///
/// Supports both `BEL` (`\x1b]7;<uri>\x07`) and `ST` (`\x1b]7;<uri>\x1b\\`) terminators across
/// arbitrary byte chunk splits without unbounded buffering.
#[derive(Debug)]
pub struct Osc7Tracker {
    state: ParserState,
    payload: Vec<u8>,
    current_dir: Option<String>,
    generation: u64,
}

impl Default for Osc7Tracker {
    fn default() -> Self {
        Self::new()
    }
}

impl Osc7Tracker {
    /// Construct an empty [`Osc7Tracker`] in `Ground` state.
    pub fn new() -> Self {
        Self {
            state: ParserState::Ground,
            payload: Vec::new(),
            current_dir: None,
            generation: 0,
        }
    }

    /// Return the latest valid decoded POSIX working directory, if any `OSC 7` has been seen.
    pub fn current_dir(&self) -> Option<&str> {
        self.current_dir.as_deref()
    }

    /// Monotonically increasing counter incremented whenever [`Self::current_dir`] changes value.
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// Scan `bytes` for `OSC 7` sequences, returning the last valid parsed POSIX directory in this chunk.
    pub fn feed_bytes(&mut self, bytes: &[u8]) -> Option<String> {
        let mut last_parsed: Option<String> = None;

        for &b in bytes {
            match self.state {
                ParserState::Ground => {
                    if b == 0x1b {
                        self.state = ParserState::SawEsc;
                    }
                }
                ParserState::SawEsc => {
                    if b == b']' {
                        self.state = ParserState::SawOsc;
                    } else if b == 0x1b {
                        self.state = ParserState::SawEsc;
                    } else {
                        self.state = ParserState::Ground;
                    }
                }
                ParserState::SawOsc => {
                    if b == b'7' {
                        self.state = ParserState::SawCode7;
                    } else if b == 0x1b {
                        self.state = ParserState::SawEsc;
                    } else {
                        self.state = ParserState::Ground;
                    }
                }
                ParserState::SawCode7 => {
                    if b == b';' {
                        self.payload.clear();
                        self.state = ParserState::InPayload;
                    } else if b == 0x1b {
                        self.state = ParserState::SawEsc;
                    } else {
                        self.state = ParserState::Ground;
                    }
                }
                ParserState::InPayload => match b {
                    0x07 => {
                        if let Some(dir) = self.commit_payload() {
                            last_parsed = Some(dir);
                        }
                        self.state = ParserState::Ground;
                    }
                    0x1b => {
                        self.state = ParserState::InPayloadEsc;
                    }
                    0x18 | 0x1a => {
                        self.payload.clear();
                        self.state = ParserState::Ground;
                    }
                    _ => {
                        if self.payload.len() < MAX_OSC7_PAYLOAD_BYTES {
                            self.payload.push(b);
                        } else {
                            self.payload.clear();
                            self.state = ParserState::Overflow;
                        }
                    }
                },
                ParserState::InPayloadEsc => match b {
                    b'\\' => {
                        if let Some(dir) = self.commit_payload() {
                            last_parsed = Some(dir);
                        }
                        self.state = ParserState::Ground;
                    }
                    b']' => {
                        self.payload.clear();
                        self.state = ParserState::SawOsc;
                    }
                    0x1b => {
                        self.payload.clear();
                        self.state = ParserState::SawEsc;
                    }
                    _ => {
                        self.payload.clear();
                        self.state = ParserState::Ground;
                    }
                },
                ParserState::Overflow => match b {
                    0x07 | 0x18 | 0x1a => {
                        self.state = ParserState::Ground;
                    }
                    0x1b => {
                        self.state = ParserState::OverflowEsc;
                    }
                    _ => {}
                },
                ParserState::OverflowEsc => match b {
                    b'\\' => {
                        self.state = ParserState::Ground;
                    }
                    b']' => {
                        self.state = ParserState::SawOsc;
                    }
                    0x1b => {
                        self.state = ParserState::SawEsc;
                    }
                    _ => {
                        self.state = ParserState::Ground;
                    }
                },
            }
        }

        last_parsed
    }

    fn commit_payload(&mut self) -> Option<String> {
        let dir = std::str::from_utf8(&self.payload)
            .ok()
            .and_then(parse_osc7_uri);
        self.payload.clear();

        if let Some(ref parsed) = dir
            && self.current_dir.as_deref() != Some(parsed.as_str())
        {
            self.current_dir = Some(parsed.clone());
            self.generation = self.generation.saturating_add(1);
        }
        dir
    }
}

/// Parse an `OSC 7` RFC 8089 `file://` URI into a clean, normalized POSIX absolute path.
///
/// Accepts empty-host (`file:///var/log`) and named-host (`file://web-01/var/log/nginx`) forms,
/// strips query/fragment components before decoding `%XX` UTF-8 sequences, rejects invalid hex,
/// NUL bytes, non-`file://` schemes, or invalid UTF-8, and normalizes `.` / `..` / trailing slashes.
pub fn parse_osc7_uri(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let scheme = trimmed.get(..7)?;
    if !scheme.eq_ignore_ascii_case("file://") {
        return None;
    }

    let after_scheme = &trimmed[7..];
    let slash_idx = after_scheme.find('/')?;
    let host = &after_scheme[..slash_idx];
    if host
        .chars()
        .any(|c| c.is_whitespace() || c.is_control() || matches!(c, '?' | '#'))
    {
        return None;
    }

    let raw_path_with_qf = &after_scheme[slash_idx..];
    let raw_path = match raw_path_with_qf.find(['?', '#']) {
        Some(idx) => &raw_path_with_qf[..idx],
        None => raw_path_with_qf,
    };

    let decoded = percent_decode_utf8(raw_path)?;
    if !decoded.starts_with('/') {
        return None;
    }
    Some(normalize_posix_abs_path(&decoded))
}

fn percent_decode_utf8(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut idx = 0usize;

    while idx < bytes.len() {
        if bytes[idx] == b'%' {
            let hi = *bytes.get(idx + 1)?;
            let lo = *bytes.get(idx + 2)?;
            let byte = (hex_nibble(hi)? << 4) | hex_nibble(lo)?;
            if byte == 0 {
                return None;
            }
            out.push(byte);
            idx += 3;
        } else {
            if bytes[idx] == 0 {
                return None;
            }
            out.push(bytes[idx]);
            idx += 1;
        }
    }

    String::from_utf8(out).ok()
}

fn hex_nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn normalize_posix_abs_path(path: &str) -> String {
    let mut stack: Vec<&str> = Vec::new();
    for seg in path.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                stack.pop();
            }
            other => stack.push(other),
        }
    }
    if stack.is_empty() {
        "/".to_owned()
    } else {
        format!("/{}", stack.join("/"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_bel_and_st_hosts_percent_utf8_and_normalization() {
        assert_eq!(parse_osc7_uri("file:///"), Some("/".to_owned()));
        assert_eq!(
            parse_osc7_uri("file:///etc/nginx/"),
            Some("/etc/nginx".to_owned())
        );
        assert_eq!(
            parse_osc7_uri("file://prod-web-01/var//log/./nginx/../app/?foo=bar#frag"),
            Some("/var/log/app".to_owned())
        );
        assert_eq!(
            parse_osc7_uri("file://web-01/workspace/release%20notes/%231/%E4%B8%AD%E6%96%87/"),
            Some("/workspace/release notes/#1/中文".to_owned())
        );

        assert_eq!(parse_osc7_uri("http://example.com/tmp"), None);
        assert_eq!(parse_osc7_uri("file://host-without-path"), None);
        assert_eq!(parse_osc7_uri("file:///bad%ZZpath"), None);
        assert_eq!(parse_osc7_uri("file:///nul%00byte"), None);
        assert_eq!(parse_osc7_uri("file:///invalid%FFutf8"), None);

        let mut tracker = Osc7Tracker::new();
        assert_eq!(tracker.current_dir(), None);
        assert_eq!(tracker.generation(), 0);

        let first = tracker.feed_bytes(b"hello\x1b]7;file://host-a/srv/app/\x07prompt>");
        assert_eq!(first.as_deref(), Some("/srv/app"));
        assert_eq!(tracker.current_dir(), Some("/srv/app"));
        assert_eq!(tracker.generation(), 1);

        // Identical path does not bump generation.
        let repeat = tracker.feed_bytes(b"\x1b]7;file://host-a/srv/app\x1b\\");
        assert_eq!(repeat.as_deref(), Some("/srv/app"));
        assert_eq!(tracker.generation(), 1);

        // ST terminator with spaces & CJK.
        let second = tracker
            .feed_bytes(b"\x1b]7;file:///workspace/release%20notes/%E4%B8%AD%E6%96%87\x1b\\");
        assert_eq!(second.as_deref(), Some("/workspace/release notes/中文"));
        assert_eq!(tracker.generation(), 2);

        // Invalid URI leaves prior valid working directory intact.
        assert_eq!(tracker.feed_bytes(b"\x1b]7;not-a-uri\x07"), None);
        assert_eq!(tracker.current_dir(), Some("/workspace/release notes/中文"));
        assert_eq!(tracker.generation(), 2);
    }

    #[test]
    fn split_chunk_delivery_and_oversized_overflow_recovery() {
        let mut tracker = Osc7Tracker::new();
        let stream = b"abc\x1b]7;file://web-01/opt/release%20notes\x1b\\xyz";
        let mut observed = None;
        for byte in stream {
            if let Some(dir) = tracker.feed_bytes(std::slice::from_ref(byte)) {
                observed = Some(dir);
            }
        }
        assert_eq!(observed.as_deref(), Some("/opt/release notes"));
        assert_eq!(tracker.current_dir(), Some("/opt/release notes"));

        // Feed an oversized > 8 KiB OSC 7 payload and confirm buffer capacity stays bounded
        // and the tracker recovers cleanly to parse a subsequent valid OSC 7 sequence.
        let mut huge = Vec::from(&b"\x1b]7;file:///"[..]);
        huge.extend(std::iter::repeat_n(b'a', MAX_OSC7_PAYLOAD_BYTES + 512));
        huge.push(0x07);
        assert_eq!(tracker.feed_bytes(&huge), None);
        assert!(tracker.payload.capacity() <= MAX_OSC7_PAYLOAD_BYTES);

        // Unterminated sequence interrupted by a fresh ESC ] 7 recovers immediately.
        let recovered = tracker.feed_bytes(b"\x1b]7;file:///broken\x1b]7;file:///var/www\x07");
        assert_eq!(recovered.as_deref(), Some("/var/www"));
        assert_eq!(tracker.current_dir(), Some("/var/www"));
    }
}
