//! Events emitted by sessions toward the UI / intelligence layers.

use std::path::PathBuf;

use bytes::Bytes;
use serde::{Deserialize, Serialize};

use crate::session::ConnectionState;

/// OSC 133 semantic prompt mark kinds for command block tracking.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum PromptMarkKind {
    /// Prompt start (`OSC 133;A`).
    PromptStart,
    /// Command input start (`OSC 133;B`).
    CommandStart,
    /// Command output start (`OSC 133;C`).
    OutputStart,
    /// Command execution finished (`OSC 133;D`).
    CommandFinished,
}

impl PromptMarkKind {
    /// Parse an OSC 133 marker character (`'A'`..=`'D'`).
    pub const fn from_osc133(code: char) -> Option<Self> {
        match code {
            'A' => Some(Self::PromptStart),
            'B' => Some(Self::CommandStart),
            'C' => Some(Self::OutputStart),
            'D' => Some(Self::CommandFinished),
            _ => None,
        }
    }

    /// Return the single-character OSC 133 code (`'A'`..=`'D'`).
    pub const fn osc133_code(self) -> char {
        match self {
            Self::PromptStart => 'A',
            Self::CommandStart => 'B',
            Self::OutputStart => 'C',
            Self::CommandFinished => 'D',
        }
    }
}

/// Live remote system resource metrics polled for status-bar sparklines.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct RemoteMetrics {
    pub cpu_percent: f32,
    pub mem_used_bytes: u64,
    pub mem_total_bytes: u64,
    pub net_rx_bps: u64,
    pub net_tx_bps: u64,
}

/// Runtime events pushed from a session transport to consumers.
#[derive(Debug, Clone)]
pub enum SessionEvent {
    /// Raw terminal byte stream.
    Output(Bytes),
    /// Remote working directory detected via OSC 7 or heuristic fallback.
    CwdChanged(PathBuf),
    /// Command block boundary detected via OSC 133 (for output folding and Outline navigation).
    PromptMark {
        kind: PromptMarkKind,
        line: i32,
        exit_code: Option<i32>,
    },
    /// Live remote system resource metrics.
    SysMetrics(RemoteMetrics),
    /// Connection lifecycle state change (reconnecting, authenticated, etc.).
    StateChanged(ConnectionState),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_metrics_round_trip() {
        let metrics = RemoteMetrics {
            cpu_percent: 12.5,
            mem_used_bytes: 1 << 30,
            mem_total_bytes: 4 << 30,
            net_rx_bps: 1_000,
            net_tx_bps: 2_000,
        };
        let json = serde_json::to_string(&metrics).expect("serialize metrics");
        let decoded: RemoteMetrics = serde_json::from_str(&json).expect("deserialize metrics");
        assert_eq!(decoded, metrics);
    }

    #[test]
    fn prompt_mark_osc133_round_trip() {
        for kind in [
            PromptMarkKind::PromptStart,
            PromptMarkKind::CommandStart,
            PromptMarkKind::OutputStart,
            PromptMarkKind::CommandFinished,
        ] {
            assert_eq!(PromptMarkKind::from_osc133(kind.osc133_code()), Some(kind));
        }
        assert_eq!(PromptMarkKind::from_osc133('Z'), None);
    }

    #[test]
    fn session_event_output_payload() {
        let event = SessionEvent::Output(Bytes::from_static(b"hi"));
        match event {
            SessionEvent::Output(bytes) => assert_eq!(bytes.as_ref(), b"hi"),
            other => panic!("unexpected event variant: {other:?}"),
        }
    }
}
