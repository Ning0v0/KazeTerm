//! [Layer 1] Depends on core-types: SSH/SFTP/LocalPTY/Serial/Telnet, ProxyJump, port forwarding, remote metrics.

pub mod local_pty;

pub use local_pty::{LocalPtyConfig, LocalPtyTransport, SessionEventReceiver};

/// Architectural layer in the workspace DAG (see AGENTS.md §3).
pub const LAYER: u8 = 1;

const _: () = assert!(LAYER > core_types::LAYER);

#[cfg(test)]
mod tests {
    use std::hint::black_box;

    #[test]
    fn layer_sits_above_dependencies() {
        assert!(black_box(super::LAYER) > black_box(core_types::LAYER));
    }
}
