//! [Layer 1] Depends on core-types: redb + argon2 + aes-gcm encrypted vault, session tree CRUD, external importers.

pub mod crypto;
pub mod openssh_import;
pub mod putty_import;
pub mod sessions;
pub mod store;
pub mod xshell_import;

pub use crypto::KdfParams;
pub use openssh_import::{ImportReport, OpenSshParseResult, parse_openssh_config};
pub use putty_import::{PuttyParseResult, parse_putty_reg};
pub use sessions::{FolderNode, SessionTree, format_folder_path, parse_folder_path};
pub use store::{VaultStatus, VaultStore};
pub use xshell_import::{XshellParseResult, parse_xshell_xsh};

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
