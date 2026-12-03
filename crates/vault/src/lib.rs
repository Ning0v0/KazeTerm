//! [Layer 1] Depends on core-types: redb + argon2 + aes-gcm encrypted vault, session tree CRUD, external importers.

pub mod crypto;
pub mod store;

pub use crypto::KdfParams;
pub use store::{VaultStatus, VaultStore};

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
