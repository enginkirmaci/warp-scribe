//! Warp Scribe — the GPUI application shell.
// no console window behind a packaged Windows exe; debug builds keep it for logs
#![cfg_attr(
    all(target_os = "windows", not(debug_assertions)),
    windows_subsystem = "windows"
)]

fn main() {
    // The support contract answers before any lock, log, window or core starts.
    if std::env::args_os()
        .skip(1)
        .any(|arg| arg == "--version" || arg == "-V")
    {
        println!("{}", warp_scribe::version_line());
        return;
    }

    eprintln!("warp-scribe: the application shell arrives with the walking-skeleton task");
}
