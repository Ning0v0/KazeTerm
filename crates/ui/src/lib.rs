//! [Layer 3] Depends on all crates: GPUI canvas, 5-zone Dock layout, panels, themes, and keybinding dispatch.

/// Architectural layer in the workspace DAG (see AGENTS.md §3).
pub const LAYER: u8 = 3;

#[cfg(test)]
mod tests {
    use std::hint::black_box;

    #[test]
    fn layer_sits_above_dependencies() {
        assert!(black_box(super::LAYER) > black_box(core_types::LAYER));
        assert!(black_box(super::LAYER) > black_box(vault::LAYER));
        assert!(black_box(super::LAYER) > black_box(protocol::LAYER));
        assert!(black_box(super::LAYER) > black_box(term_engine::LAYER));
        assert!(black_box(super::LAYER) > black_box(intelligence::LAYER));
    }
}
