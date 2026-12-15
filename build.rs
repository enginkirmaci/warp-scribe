//! Build facts and the Windows resource block come from the shared kit. The
//! icon path is relative to this app's manifest directory; the asset arrives
//! with the brand work.

fn main() {
    warpui_kit_build::emit(
        warpui_kit_build::AppInfo::new(
            "Warp Scribe",
            "Live dictation at the cursor",
            "warp-scribe.exe",
        )
        .with_icon("packaging/windows/warp-scribe.ico"),
    );
}
