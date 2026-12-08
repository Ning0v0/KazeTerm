//! Expect-style automated login & prompt matching engine.

use std::fmt;

use core_types::{ExpectResponse, ExpectRule, SessionId};
use regex::Regex;
use term_engine::AnsiStripper;
use thiserror::Error;
use zeroize::Zeroizing;

/// Maximum rolling ANSI-stripped prompt buffer retained by [`ExpectEngine`].
pub const MAX_EXPECT_BUFFER_BYTES: usize = 4096;

/// Errors raised while compiling [`ExpectRule`] patterns.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum ExpectError {
    #[error("invalid expect regex `{pattern}`: {message}")]
    InvalidRegex { pattern: String, message: String },
}

/// Outbound keystroke payload emitted when an [`ExpectRule`] matches incoming output.
///
/// The payload buffer is zeroized on drop and prints `[REDACTED]` in `Debug` output.
#[derive(Clone, PartialEq, Eq)]
pub struct ExpectAction {
    pub rule_id: SessionId,
    pub delay_ms: u64,
    payload: Zeroizing<Vec<u8>>,
}

impl ExpectAction {
    /// Borrow the outbound bytes to send to `SessionTransport::send_input`.
    pub fn expose_bytes(&self) -> &[u8] {
        &self.payload
    }
}

impl fmt::Debug for ExpectAction {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ExpectAction")
            .field("rule_id", &self.rule_id)
            .field("delay_ms", &self.delay_ms)
            .field("payload", &"[REDACTED]")
            .finish()
    }
}

enum CompiledMatcher {
    Literal(String),
    Regex(Regex),
}

struct CompiledRule {
    id: SessionId,
    pattern: String,
    is_regex: bool,
    matcher: CompiledMatcher,
    response: ExpectResponse,
    send_newline: bool,
    once: bool,
    delay_ms: u64,
    enabled: bool,
    fired: bool,
}

impl fmt::Debug for CompiledRule {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CompiledRule")
            .field("id", &self.id)
            .field("pattern", &self.pattern)
            .field("is_regex", &self.is_regex)
            .field("response", &"[REDACTED]")
            .field("send_newline", &self.send_newline)
            .field("once", &self.once)
            .field("delay_ms", &self.delay_ms)
            .field("enabled", &self.enabled)
            .field("fired", &self.fired)
            .finish()
    }
}

/// Streaming Expect engine stripping ANSI sequences and evaluating literal/regex prompt rules.
pub struct ExpectEngine {
    stripper: AnsiStripper,
    buffer: String,
    rules: Vec<CompiledRule>,
}

impl fmt::Debug for ExpectEngine {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ExpectEngine")
            .field("buffer_len", &self.buffer.len())
            .field("rules", &self.rules)
            .finish()
    }
}

impl ExpectEngine {
    /// Compile all enabled rules, returning an [`ExpectError`] if any regex pattern is invalid.
    pub fn new(rules: Vec<ExpectRule>) -> Result<Self, ExpectError> {
        let mut compiled = Vec::with_capacity(rules.len());
        for rule in rules {
            if !rule.enabled || rule.pattern.is_empty() {
                continue;
            }
            let matcher = compile_matcher(&rule)?;
            compiled.push(CompiledRule {
                id: rule.id,
                pattern: rule.pattern,
                is_regex: rule.is_regex,
                matcher,
                response: rule.response,
                send_newline: rule.send_newline,
                once: rule.once,
                delay_ms: rule.delay_ms,
                enabled: rule.enabled,
                fired: false,
            });
        }
        Ok(Self {
            stripper: AnsiStripper::new(),
            buffer: String::new(),
            rules: compiled,
        })
    }

    /// Compile rules lossily at runtime, skipping any rule whose regex fails to compile.
    pub fn new_lossy(rules: Vec<ExpectRule>) -> Self {
        let mut compiled = Vec::with_capacity(rules.len());
        for rule in rules {
            if !rule.enabled || rule.pattern.is_empty() {
                continue;
            }
            if let Ok(matcher) = compile_matcher(&rule) {
                compiled.push(CompiledRule {
                    id: rule.id,
                    pattern: rule.pattern,
                    is_regex: rule.is_regex,
                    matcher,
                    response: rule.response,
                    send_newline: rule.send_newline,
                    once: rule.once,
                    delay_ms: rule.delay_ms,
                    enabled: rule.enabled,
                    fired: false,
                });
            }
        }
        Self {
            stripper: AnsiStripper::new(),
            buffer: String::new(),
            rules: compiled,
        }
    }

    /// Return `true` while at least one enabled rule can still trigger on incoming output.
    pub fn is_active(&self) -> bool {
        self.rules
            .iter()
            .any(|rule| rule.enabled && (!rule.once || !rule.fired))
    }

    /// Current length in bytes of the bounded ANSI-stripped rolling prompt buffer.
    pub fn buffer_len(&self) -> usize {
        self.buffer.len()
    }

    /// Feed raw terminal output bytes, returning any triggered [`ExpectAction`] payloads in rule order.
    pub fn feed_bytes(&mut self, chunk: &[u8]) -> Vec<ExpectAction> {
        if chunk.is_empty() || !self.is_active() {
            return Vec::new();
        }

        let clean = self.stripper.feed(chunk);
        if clean.is_empty() {
            return Vec::new();
        }
        self.buffer.push_str(&clean);

        let mut actions = Vec::new();
        let mut furthest_match_end = 0usize;

        for rule in &mut self.rules {
            if !rule.enabled || (rule.once && rule.fired) {
                continue;
            }
            let matched_end = match &rule.matcher {
                CompiledMatcher::Literal(pat) => {
                    self.buffer.find(pat).map(|start| start + pat.len())
                }
                CompiledMatcher::Regex(re) => re.find(&self.buffer).map(|m| m.end()),
            };

            if let Some(end) = matched_end {
                rule.fired = true;
                furthest_match_end = furthest_match_end.max(end);
                let secret = rule.response.expose_secret().as_bytes();
                let mut payload = Vec::with_capacity(secret.len() + usize::from(rule.send_newline));
                payload.extend_from_slice(secret);
                if rule.send_newline {
                    payload.push(b'\r');
                }
                actions.push(ExpectAction {
                    rule_id: rule.id,
                    delay_ms: rule.delay_ms,
                    payload: Zeroizing::new(payload),
                });
            }
        }

        if furthest_match_end > 0 {
            self.buffer.drain(..furthest_match_end);
        }

        if self.buffer.len() > MAX_EXPECT_BUFFER_BYTES {
            let excess = self.buffer.len() - MAX_EXPECT_BUFFER_BYTES;
            let mut cut = excess;
            while cut < self.buffer.len() && !self.buffer.is_char_boundary(cut) {
                cut += 1;
            }
            self.buffer.drain(..cut);
        }

        actions
    }
}

fn compile_matcher(rule: &ExpectRule) -> Result<CompiledMatcher, ExpectError> {
    if rule.is_regex {
        Regex::new(&rule.pattern)
            .map(CompiledMatcher::Regex)
            .map_err(|err| ExpectError::InvalidRegex {
                pattern: rule.pattern.clone(),
                message: err.to_string(),
            })
    } else {
        Ok(CompiledMatcher::Literal(rule.pattern.clone()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn literal_regex_ansi_stripping_and_split_chunks_match_reliably() {
        let login_secret = "ops-user";
        let pw_secret = "hunter2-expect-secret";

        let rules = vec![
            ExpectRule::new("login:", login_secret).with_delay_ms(10),
            ExpectRule::new(r"(?i)password:\s*$", pw_secret)
                .with_regex(true)
                .with_delay_ms(25),
            ExpectRule::new("continue?", "y").with_send_newline(false),
        ];

        let mut engine = ExpectEngine::new(rules).expect("compile expect rules");
        assert!(engine.is_active());

        // Debug output must never leak secret responses
        let engine_dbg = format!("{engine:?}");
        assert!(!engine_dbg.contains(login_secret));
        assert!(!engine_dbg.contains(pw_secret));
        assert!(engine_dbg.contains("[REDACTED]"));

        // Split ANSI colored "login:" prompt across chunks
        assert!(engine.feed_bytes(b"\x1b[1;34mlog").is_empty());
        let a1 = engine.feed_bytes(b"in\x1b[0m: ");
        assert_eq!(a1.len(), 1);
        assert_eq!(a1[0].delay_ms, 10);
        assert_eq!(a1[0].expose_bytes(), b"ops-user\r");
        assert!(!format!("{a1:?}").contains(login_secret));

        // Split regex password prompt with ANSI codes
        assert!(engine.feed_bytes(b"\x1b[33mPass").is_empty());
        let a2 = engine.feed_bytes(b"word:\x1b[0m ");
        assert_eq!(a2.len(), 1);
        assert_eq!(a2[0].delay_ms, 25);
        assert_eq!(a2[0].expose_bytes(), b"hunter2-expect-secret\r");
        assert!(!format!("{a2:?}").contains(pw_secret));

        // send_newline: false sends exact bytes without '\r'
        let a3 = engine.feed_bytes(b"Are you sure you want to continue?");
        assert_eq!(a3.len(), 1);
        assert_eq!(a3[0].expose_bytes(), b"y");

        // All once=true rules fired -> engine becomes inactive
        assert!(!engine.is_active());
    }

    #[test]
    fn once_prevents_loops_and_repeating_rule_triggers_only_on_new_prompts() {
        let rules = vec![
            ExpectRule::new("OTP:", "123456").with_once(true),
            ExpectRule::new("--More--", " ")
                .with_once(false)
                .with_send_newline(false),
        ];
        let mut engine = ExpectEngine::new(rules).expect("compile");

        let first = engine.feed_bytes(b"OTP: ");
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].expose_bytes(), b"123456\r");

        // Second "OTP:" must NOT re-trigger once=true rule
        assert!(engine.feed_bytes(b"OTP: ").is_empty());

        // Repeating rule triggers on first "--More--"
        let m1 = engine.feed_bytes(b"line1\n--More--");
        assert_eq!(m1.len(), 1);
        assert_eq!(m1[0].expose_bytes(), b" ");

        // Unrelated text after drain does NOT re-trigger
        assert!(engine.feed_bytes(b"\nline2\n").is_empty());

        // Fresh "--More--" triggers again
        let m2 = engine.feed_bytes(b"--More--");
        assert_eq!(m2.len(), 1);
        assert_eq!(m2[0].expose_bytes(), b" ");
    }

    #[test]
    fn invalid_regex_returns_error_and_disabled_rules_are_ignored() {
        let bad = vec![ExpectRule::new("[unclosed", "x").with_regex(true)];
        assert!(matches!(
            ExpectEngine::new(bad.clone()),
            Err(ExpectError::InvalidRegex { .. })
        ));

        let lossy = ExpectEngine::new_lossy(bad);
        assert!(!lossy.is_active());

        let disabled = vec![ExpectRule::new("Password:", "secret").with_enabled(false)];
        let mut eng = ExpectEngine::new(disabled).expect("compile disabled");
        assert!(!eng.is_active());
        assert!(eng.feed_bytes(b"Password: ").is_empty());
    }
}
