//! Build facts for the core crate, so the console client can print the same
//! version line without linking the GPUI application library.

fn main() {
    warpui_kit_build::emit(warpui_kit_build::AppInfo::new(
        "Warp Scribe",
        "Headless dictation core for Warp Scribe",
        "warp-scribe-cli.exe",
    ));
}
