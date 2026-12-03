//! [Layer 2] Depends on core-types, term-engine: completion engine, History Outline, Sender broadcast routing.

/// Architectural layer in the workspace DAG (see AGENTS.md §3).
pub const LAYER: u8 = 2;

const _: () = {
    assert!(LAYER > core_types::LAYER);
    assert!(LAYER > term_engine::LAYER);
};

#[cfg(test)]
mod tests {
    use std::hint::black_box;

    #[test]
    fn layer_sits_above_dependencies() {
        assert!(black_box(super::LAYER) > black_box(core_types::LAYER));
        assert!(black_box(super::LAYER) > black_box(term_engine::LAYER));
    }
}
