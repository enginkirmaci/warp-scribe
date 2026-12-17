//! The About tab's app-owned pieces: the MIT text that ships with the binary
//! and the installed-family scan. The screen itself is
//! `warpui_kit_core::about::{list, detail, license_dialog}`, like every other
//! suite app; Warp Scribe's row carries MIT and this crate's own LICENSE is
//! what the dialog shows.

use gpui::prelude::*;
use gpui::{AnyElement, IntoElement, div, px};
use warpui_kit_core::about::{self, AppId, Member};

/// The licence text ships with the binary, not only with the repository.
pub const LICENSE: &str = include_str!("../../LICENSE");

/// The running app's row, available synchronously before any sibling scan
/// lands. About never opens blank.
pub fn seeded_members() -> Vec<Member> {
    vec![about::current_member(
        AppId::Scribe,
        &warpui_kit_core::build_info!(),
    )]
}

/// Read the installed family: the running app plus every sibling binary that
/// answers `--version`. This spawns processes, so callers must run it off the
/// GPUI foreground thread.
pub fn detect_members() -> Vec<Member> {
    about::detect_installed(AppId::Scribe, &warpui_kit_core::build_info!())
}

/// The full MIT licence as scrollable prose. No markdown dependency is needed
/// for the fixed licence text: lines keep their paragraph/blank spacing and
/// wrap inside the kit's licence dialog card.
pub fn license_body() -> AnyElement {
    let mut body = div()
        .debug_selector(|| "scribe-license-text".into())
        .flex()
        .flex_col()
        .gap_0p5()
        .w_full();
    for line in LICENSE.lines() {
        if line.trim().is_empty() {
            body = body.child(div().h(px(8.)));
        } else {
            body = body.child(div().w_full().whitespace_normal().child(line.to_string()));
        }
    }
    body.into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_shipped_license_is_mit_and_not_gpl() {
        // git checkout on Windows may materialize the tracked text with CRLF;
        // the shipped licence is still the same MIT text.
        let license = LICENSE.replace("\r\n", "\n");
        assert!(license.starts_with("MIT License\n"));
        assert!(license.contains("Permission is hereby granted, free of charge"));
        assert!(license.contains("THE SOFTWARE IS PROVIDED \"AS IS\""));
        assert!(!license.contains("GNU General Public"));
    }

    #[test]
    fn the_seeded_member_is_scribe_with_the_mit_row() {
        let members = seeded_members();
        assert_eq!(members.len(), 1);
        assert_eq!(members[0].id(), AppId::Scribe);
        assert_eq!(members[0].app.license, "MIT");
        assert_eq!(members[0].app.binary, "warp-scribe");
        let line = members[0].version_line();
        assert!(line.starts_with("Warp Scribe "), "version line: {line}");
        assert!(line.contains(&format!("({})", members[0].commit)));
    }
}
