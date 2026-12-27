//! Fast viewport-row Regex keyword highlighting engine (`ERROR`, `WARN`, `INFO`, IPv4, UUID, custom rules).

use std::fmt;

use regex::{Regex, RegexBuilder};

use crate::snapshot::{CellFlags, SnapshotCell};

const MAX_MATCHES_PER_RULE_PER_ROW: usize = 128;
const REGEX_SIZE_LIMIT_BYTES: usize = 1 << 20;

/// UI-agnostic 24-bit RGB foreground override produced by [`HighlightEngine`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct HighlightRgb {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

impl HighlightRgb {
    pub const fn new(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b }
    }
}

/// UI-agnostic 32-bit RGBA background tint override produced by [`HighlightEngine`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct HighlightRgba {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl HighlightRgba {
    pub const fn new(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self { r, g, b, a }
    }
}

/// Visual highlight attributes applied onto matching visible terminal cells.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HighlightStyle {
    pub fg: Option<HighlightRgb>,
    pub bg: Option<HighlightRgba>,
    pub bold: bool,
}

/// User or built-in Regex keyword highlight rule configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HighlightRuleConfig {
    pub id: String,
    pub name: String,
    pub pattern: String,
    pub style: HighlightStyle,
    pub enabled: bool,
}

/// Structured error returned when compiling or registering an invalid custom Regex rule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HighlightError {
    pub rule_id: String,
    pub pattern: String,
    pub message: String,
}

impl fmt::Display for HighlightError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "invalid highlight regex `{}` for rule `{}`: {}",
            self.pattern, self.rule_id, self.message
        )
    }
}

impl std::error::Error for HighlightError {}

/// Highlighted half-open cell column span `[start_col, end_col)` within one viewport row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CellHighlightSpan {
    pub start_col: usize,
    pub end_col: usize,
    pub style: HighlightStyle,
}

#[derive(Debug, Clone)]
struct CompiledRule {
    config: HighlightRuleConfig,
    regex: Regex,
}

/// Pure-Rust Regex keyword highlighter evaluated strictly against visible viewport rows.
#[derive(Debug, Clone)]
pub struct HighlightEngine {
    enabled: bool,
    rules: Vec<CompiledRule>,
}

impl Default for HighlightEngine {
    fn default() -> Self {
        Self::with_defaults()
    }
}

impl HighlightEngine {
    /// Construct an empty [`HighlightEngine`] with global highlighting enabled.
    pub fn empty() -> Self {
        Self {
            enabled: true,
            rules: Vec::new(),
        }
    }

    /// Construct a [`HighlightEngine`] seeded with KazeTerm's 6 built-in log/telemetry rules.
    pub fn with_defaults() -> Self {
        let mut engine = Self::empty();
        let builtins = [
            HighlightRuleConfig {
                id: "builtin.error".to_owned(),
                name: "Error / Fatal".to_owned(),
                pattern: r"(?i)\b(?:ERROR|FATAL|PANIC|CRITICAL)\b".to_owned(),
                style: HighlightStyle {
                    fg: Some(HighlightRgb::new(248, 81, 73)),
                    bg: Some(HighlightRgba::new(248, 81, 73, 42)),
                    bold: true,
                },
                enabled: true,
            },
            HighlightRuleConfig {
                id: "builtin.warn".to_owned(),
                name: "Warning".to_owned(),
                pattern: r"(?i)\b(?:WARN|WARNING)\b".to_owned(),
                style: HighlightStyle {
                    fg: Some(HighlightRgb::new(229, 192, 123)),
                    bg: None,
                    bold: true,
                },
                enabled: true,
            },
            HighlightRuleConfig {
                id: "builtin.info".to_owned(),
                name: "Info / Success".to_owned(),
                pattern: r"(?i)\b(?:INFO|OK|SUCCESS)\b".to_owned(),
                style: HighlightStyle {
                    fg: Some(HighlightRgb::new(86, 211, 100)),
                    bg: None,
                    bold: false,
                },
                enabled: true,
            },
            HighlightRuleConfig {
                id: "builtin.url".to_owned(),
                name: "URL".to_owned(),
                pattern: r#"\bhttps?://[^\s<>"'\)\]\},;]+"#.to_owned(),
                style: HighlightStyle {
                    fg: Some(HighlightRgb::new(88, 166, 255)),
                    bg: None,
                    bold: false,
                },
                enabled: true,
            },
            HighlightRuleConfig {
                id: "builtin.ipv4".to_owned(),
                name: "IPv4 Address".to_owned(),
                pattern:
                    r"\b(?:(?:25[0-5]|2[0-4]\d|1?\d?\d)\.){3}(?:25[0-5]|2[0-4]\d|1?\d?\d)\b"
                        .to_owned(),
                style: HighlightStyle {
                    fg: Some(HighlightRgb::new(97, 175, 239)),
                    bg: None,
                    bold: false,
                },
                enabled: true,
            },
            HighlightRuleConfig {
                id: "builtin.uuid".to_owned(),
                name: "UUID".to_owned(),
                pattern: r"\b[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}\b"
                    .to_owned(),
                style: HighlightStyle {
                    fg: Some(HighlightRgb::new(198, 120, 221)),
                    bg: None,
                    bold: false,
                },
                enabled: true,
            },
        ];

        for rule in builtins {
            let _ = engine.add_rule(rule);
        }
        engine
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    pub fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
    }

    pub fn toggle_enabled(&mut self) -> bool {
        self.enabled = !self.enabled;
        self.enabled
    }

    pub fn rules(&self) -> Vec<HighlightRuleConfig> {
        self.rules.iter().map(|r| r.config.clone()).collect()
    }

    /// Return `true` when no highlight rules are currently registered.
    pub fn is_empty(&self) -> bool {
        self.rules.is_empty()
    }

    /// Return the number of registered highlight rules.
    pub fn rule_count(&self) -> usize {
        self.rules.len()
    }

    /// Remove all registered highlight rules.
    pub fn clear_rules(&mut self) {
        self.rules.clear();
    }

    /// Compile and register a literal keyword or regex rule with case-sensitivity control.
    pub fn add_keyword_rule(
        &mut self,
        id: impl Into<String>,
        query: &str,
        is_regex: bool,
        case_sensitive: bool,
        style: HighlightStyle,
    ) -> Result<(), HighlightError> {
        let id = id.into();
        if query.is_empty() {
            return Err(HighlightError {
                rule_id: id,
                pattern: String::new(),
                message: "highlight query cannot be empty".to_owned(),
            });
        }
        let body = if is_regex {
            query.to_owned()
        } else {
            regex::escape(query)
        };
        let pattern = if case_sensitive {
            body
        } else {
            format!("(?i){body}")
        };
        self.add_rule(HighlightRuleConfig {
            id,
            name: query.to_owned(),
            pattern,
            style,
            enabled: true,
        })
    }

    /// Compile and insert (or replace by `id`) a Regex highlight rule without panicking on bad syntax.
    pub fn add_rule(&mut self, config: HighlightRuleConfig) -> Result<(), HighlightError> {
        if config.id.trim().is_empty() {
            return Err(HighlightError {
                rule_id: config.id,
                pattern: config.pattern,
                message: "rule id cannot be empty".to_owned(),
            });
        }
        if config.pattern.is_empty() {
            return Err(HighlightError {
                rule_id: config.id,
                pattern: config.pattern,
                message: "regex pattern cannot be empty".to_owned(),
            });
        }

        let regex = RegexBuilder::new(&config.pattern)
            .size_limit(REGEX_SIZE_LIMIT_BYTES)
            .build()
            .map_err(|err| HighlightError {
                rule_id: config.id.clone(),
                pattern: config.pattern.clone(),
                message: err.to_string(),
            })?;

        let compiled = CompiledRule { config, regex };
        if let Some(existing) = self
            .rules
            .iter_mut()
            .find(|r| r.config.id == compiled.config.id)
        {
            *existing = compiled;
        } else {
            self.rules.push(compiled);
        }
        Ok(())
    }

    pub fn remove_rule(&mut self, id: &str) -> bool {
        let before = self.rules.len();
        self.rules.retain(|r| r.config.id != id);
        self.rules.len() != before
    }

    pub fn set_rule_enabled(&mut self, id: &str, enabled: bool) -> bool {
        let Some(rule) = self.rules.iter_mut().find(|r| r.config.id == id) else {
            return false;
        };
        rule.config.enabled = enabled;
        true
    }

    /// Scan one visible row of [`SnapshotCell`]s, returning cell-column highlight spans.
    pub fn match_row(&self, cells: &[SnapshotCell]) -> Vec<CellHighlightSpan> {
        if !self.enabled || cells.is_empty() || self.rules.iter().all(|r| !r.config.enabled) {
            return Vec::new();
        }

        let mut row_text = String::with_capacity(cells.len());
        let mut byte_cols: Vec<(usize, usize)> = Vec::with_capacity(cells.len());

        for (col_idx, cell) in cells.iter().enumerate() {
            if cell.flags.is_wide_spacer()
                || cell.flags.contains(CellFlags::LEADING_WIDE_CHAR_SPACER)
            {
                continue;
            }
            let end_col = if cell.flags.is_wide() {
                (col_idx + 2).min(cells.len())
            } else {
                col_idx + 1
            };

            let mut push_ch = |ch: char| {
                let mut utf8 = [0u8; 4];
                let s = ch.encode_utf8(&mut utf8);
                row_text.push_str(s);
                for _ in 0..s.len() {
                    byte_cols.push((col_idx, end_col));
                }
            };

            push_ch(cell.c);
            if let Some(zw) = &cell.zerowidth {
                for &ch in zw {
                    push_ch(ch);
                }
            }
        }

        let trimmed = row_text.trim_end_matches(' ');
        if trimmed.is_empty() {
            return Vec::new();
        }

        let mut spans = Vec::new();
        for rule in &self.rules {
            if !rule.config.enabled {
                continue;
            }
            for m in rule
                .regex
                .find_iter(trimmed)
                .take(MAX_MATCHES_PER_RULE_PER_ROW)
            {
                if m.start() >= m.end() || m.end() > byte_cols.len() {
                    continue;
                }
                let start_col = byte_cols[m.start()].0;
                let end_col = byte_cols[m.end() - 1].1;
                if start_col < end_col {
                    spans.push(CellHighlightSpan {
                        start_col,
                        end_col,
                        style: rule.config.style,
                    });
                }
            }
        }

        spans
    }

    /// Resolve per-column styles (`Vec::new()` fast path when no rules match on this row).
    pub fn resolve_row_styles(&self, cells: &[SnapshotCell]) -> Vec<Option<HighlightStyle>> {
        let spans = self.match_row(cells);
        if spans.is_empty() {
            return Vec::new();
        }
        let mut resolved = vec![None; cells.len()];
        for span in spans {
            let end = span.end_col.min(cells.len());
            for slot in &mut resolved[span.start_col..end] {
                if slot.is_none() {
                    *slot = Some(span.style);
                }
            }
        }
        resolved
    }
}

#[cfg(test)]
mod tests {
    use core_types::TerminalSize;

    use crate::{TerminalConfig, TerminalEngine};

    use super::*;

    fn snap_row_for(text: &str, cols: u16) -> Vec<SnapshotCell> {
        let engine = TerminalEngine::new(TerminalConfig::new(TerminalSize::new(cols, 4)));
        engine.feed_bytes(text.as_bytes());
        engine.snapshot().lines[0].clone()
    }

    #[test]
    fn builtin_rules_match_error_warn_info_ipv4_uuid_with_exact_utf8_columns() {
        let row = snap_row_for(
            "日志 ERROR 192.168.1.42 WARN 550e8400-e29b-41d4-a716-446655440000 INFO 999.999.999.999",
            100,
        );
        // Columns:
        // "日" -> [0..2), "志" -> [2..4), " " -> [4..5)
        // "ERROR" -> [5..10)
        // " " -> [10..11)
        // "192.168.1.42" -> [11..23)
        // " WARN " -> [24..28)
        // UUID (36 chars) -> [29..65)
        // " INFO " -> [66..70)
        let mut engine = HighlightEngine::with_defaults();
        let spans = engine.match_row(&row);
        assert_eq!(spans.len(), 5, "unexpected spans: {spans:?}");
        assert_eq!((spans[0].start_col, spans[0].end_col), (5, 10));
        assert!(spans[0].style.bold);
        assert_eq!(spans[0].style.fg, Some(HighlightRgb::new(248, 81, 73)));

        assert_eq!((spans[1].start_col, spans[1].end_col), (24, 28));
        assert_eq!(spans[1].style.fg, Some(HighlightRgb::new(229, 192, 123)));

        assert_eq!((spans[2].start_col, spans[2].end_col), (66, 70));
        assert_eq!(spans[2].style.fg, Some(HighlightRgb::new(86, 211, 100)));

        assert_eq!((spans[3].start_col, spans[3].end_col), (11, 23));
        assert_eq!(spans[3].style.fg, Some(HighlightRgb::new(97, 175, 239)));

        assert_eq!((spans[4].start_col, spans[4].end_col), (29, 65));
        assert_eq!(spans[4].style.fg, Some(HighlightRgb::new(198, 120, 221)));

        let styles = engine.resolve_row_styles(&row);
        assert!(styles[0].is_none());
        assert_eq!(
            styles[5].and_then(|s| s.fg),
            Some(HighlightRgb::new(248, 81, 73))
        );
        assert_eq!(
            styles[11].and_then(|s| s.fg),
            Some(HighlightRgb::new(97, 175, 239))
        );
        // Invalid IPv4 (`999.999.999.999`) starts at col 71 and must not match.
        assert!(styles[71].is_none());

        // Per-rule toggle & global toggle work cleanly without allocating on empty/disabled rows.
        assert!(engine.set_rule_enabled("builtin.warn", false));
        assert_eq!(engine.match_row(&row).len(), 4);
        assert!(!engine.toggle_enabled());
        assert!(engine.match_row(&row).is_empty());
        assert!(engine.resolve_row_styles(&row).is_empty());
    }

    #[test]
    fn custom_rules_compile_crud_and_reject_invalid_regex_safely() {
        let mut engine = HighlightEngine::empty();
        assert!(engine.rules().is_empty());

        let invalid = engine.add_rule(HighlightRuleConfig {
            id: "custom.bad".to_owned(),
            name: "Broken".to_owned(),
            pattern: "[unclosed".to_owned(),
            style: HighlightStyle {
                fg: Some(HighlightRgb::new(255, 0, 0)),
                bg: None,
                bold: true,
            },
            enabled: true,
        });
        assert!(invalid.is_err());
        assert!(engine.rules().is_empty());

        engine
            .add_rule(HighlightRuleConfig {
                id: "custom.trace".to_owned(),
                name: "Trace ID".to_owned(),
                pattern: r"trace-[0-9]{4}".to_owned(),
                style: HighlightStyle {
                    fg: Some(HighlightRgb::new(100, 200, 255)),
                    bg: None,
                    bold: false,
                },
                enabled: true,
            })
            .expect("valid custom regex compiles");

        let row = snap_row_for("req trace-1234 done", 40);
        let spans = engine.match_row(&row);
        assert_eq!(spans.len(), 1);
        assert_eq!((spans[0].start_col, spans[0].end_col), (4, 14));

        assert!(engine.remove_rule("custom.trace"));
        assert!(!engine.remove_rule("custom.trace"));
        assert!(engine.match_row(&row).is_empty());
    }

    #[test]
    fn builtin_url_rule_matches_http_and_https_with_utf8_columns() {
        let row = snap_row_for(
            "打开 https://kazeterm.dev/docs?v=1#top 或 http://10.0.0.1:8080/ok 完成",
            90,
        );
        // "打开 " -> [0..5)
        // "https://kazeterm.dev/docs?v=1#top" -> 33 cols [5..38)
        // " 或 " -> 4 cols [38..42)
        // "http://10.0.0.1:8080/ok" -> 23 cols [42..65)
        let engine = HighlightEngine::with_defaults();
        assert_eq!(engine.rules().len(), 6);
        let spans: Vec<_> = engine
            .match_row(&row)
            .into_iter()
            .filter(|s| s.style.fg == Some(HighlightRgb::new(88, 166, 255)))
            .collect();
        assert_eq!(spans.len(), 2, "expected 2 URL spans, got: {spans:?}");
        assert_eq!((spans[0].start_col, spans[0].end_col), (5, 38));
        assert_eq!((spans[1].start_col, spans[1].end_col), (42, 65));

        let styles = engine.resolve_row_styles(&row);
        assert_eq!(
            styles[5].and_then(|s| s.fg),
            Some(HighlightRgb::new(88, 166, 255))
        );
        // Embedded IP inside URL should retain URL highlight priority.
        assert_eq!(
            styles[49].and_then(|s| s.fg),
            Some(HighlightRgb::new(88, 166, 255))
        );
    }

    #[test]
    fn keyword_rule_supports_literal_escape_case_sensitivity_regex_and_clear() {
        let mut engine = HighlightEngine::empty();
        assert!(engine.is_empty());
        assert_eq!(engine.rule_count(), 0);

        let style = HighlightStyle {
            fg: Some(HighlightRgb::new(255, 220, 100)),
            bg: Some(HighlightRgba::new(255, 220, 100, 64)),
            bold: true,
        };

        // Literal mode must escape regex metacharacters (`10.0.0.1` must not match `10X0X0X1`).
        engine
            .add_keyword_rule("kw.ip", "10.0.0.1", false, false, style)
            .expect("literal ip rule");
        assert!(!engine.is_empty());
        assert_eq!(engine.rule_count(), 1);
        let row = snap_row_for("10X0X0X1 10.0.0.1 foo FOO", 40);
        let ip_spans = engine.match_row(&row);
        assert_eq!(ip_spans.len(), 1);
        assert_eq!((ip_spans[0].start_col, ip_spans[0].end_col), (9, 17));

        // Case-insensitive literal matches both `foo` and `FOO`.
        engine
            .add_keyword_rule("kw.foo.ci", "foo", false, false, style)
            .expect("ci foo rule");
        let ci_spans: Vec<_> = engine
            .match_row(&row)
            .into_iter()
            .filter(|s| s.start_col >= 18)
            .collect();
        assert_eq!(ci_spans.len(), 2);

        // Case-sensitive literal matches only exact case `FOO`.
        assert!(engine.remove_rule("kw.foo.ci"));
        engine
            .add_keyword_rule("kw.foo.cs", "FOO", false, true, style)
            .expect("cs FOO rule");
        let cs_spans: Vec<_> = engine
            .match_row(&row)
            .into_iter()
            .filter(|s| s.start_col >= 18)
            .collect();
        assert_eq!(cs_spans.len(), 1);
        assert_eq!((cs_spans[0].start_col, cs_spans[0].end_col), (22, 25));

        // Invalid regex returns Err safely without modifying existing rules.
        assert!(
            engine
                .add_keyword_rule("kw.bad", "[unclosed", true, false, style)
                .is_err()
        );
        assert_eq!(engine.rule_count(), 2);

        engine.clear_rules();
        assert!(engine.is_empty());
        assert!(engine.match_row(&row).is_empty());
    }
}
