//! The title bar's family row is the kit's, not a local copy.

/// Scribe is the newest window; the row must remain the shared shape.
#[test]
fn the_titlebar_uses_the_shared_family_row() {
    let titlebar = include_str!("../src/ui/window.rs");
    assert!(
        titlebar.contains("shell::family_links"),
        "the title bar uses shell::family_links instead of a local sibling row"
    );
}
