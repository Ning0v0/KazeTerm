//! [Layer 0] Shared data types, IDs, config, event enums, errors (zero I/O or UI deps).

/// Architectural layer in the workspace DAG (see AGENTS.md §3).
pub const LAYER: u8 = 0;

#[cfg(test)]
mod tests {
    use std::hint::black_box;

    #[test]
    fn layer_is_zero() {
        assert_eq!(black_box(super::LAYER), 0);
    }
}
