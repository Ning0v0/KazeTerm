//! KazeTerm desktop entry point: thin bootstrap only (tracing, Tokio runtime and GPUI app arrive in M0 Task 4).

fn main() {
    println!(
        "KazeTerm {} (workspace skeleton)",
        env!("CARGO_PKG_VERSION")
    );
}
