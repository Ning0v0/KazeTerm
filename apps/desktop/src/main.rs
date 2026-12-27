#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]

//! KazeTerm desktop entry point: thin bootstrap delegating UI startup to `crates/ui`.

fn is_headless_info_flag(arg: &str) -> bool {
    matches!(arg, "--version" | "-V" | "--smoke-check")
}

fn should_exit_headless<I, S>(args: I) -> bool
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    args.into_iter()
        .any(|arg| is_headless_info_flag(arg.as_ref()))
}

fn main() {
    if should_exit_headless(std::env::args().skip(1)) {
        println!("KazeTerm {}", env!("CARGO_PKG_VERSION"));
        return;
    }

    ui::run_desktop_app();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_headless_smoke_and_version_flags() {
        assert!(should_exit_headless(["--smoke-check"]));
        assert!(should_exit_headless(["--version"]));
        assert!(should_exit_headless(["-V"]));
        assert!(!should_exit_headless(Vec::<&str>::new()));
        assert!(!should_exit_headless(["--unknown"]));
    }
}
