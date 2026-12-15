//! warp-scribe-cli — the console client of the running Warp Scribe core.
//!
//! This target deliberately links `warp-scribe-core` directly and never
//! imports the GPUI application library. It is a normal console-subsystem
//! binary on Windows (no `windows_subsystem` attribute).

fn main() {
    if std::env::args_os()
        .skip(1)
        .any(|arg| arg == "--version" || arg == "-V")
    {
        println!("{}", warp_scribe_core::version_line());
        return;
    }

    eprintln!("warp-scribe-cli: lifecycle commands arrive with the CLI task");
}
