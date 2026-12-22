//! Embedded assets: Warp Scribe's own icon files first, then gpui-kit's
//! bundled icon catalog as the fallback for any glyph the app does not ship.
//!
//! This is deliberately app-local (not `warpui-kit-platform`'s `assets`
//! feature): the console client lives in the same package as the GUI and must
//! stay gpui-free. Keeping the asset source here avoids pulling gpui into the
//! CLI's feature graph.
//!
//! The family's window and rail glyphs are embedded here so the titlebar and
//! rail use the same 24-grid, 1.9-stroke set as the other apps.

use std::borrow::Cow;

use gpui::{AssetSource, SharedString};
use gpui_kit::assets::AllAssets;
use rust_embed::RustEmbed;

#[derive(RustEmbed)]
#[folder = "assets"]
pub struct Assets;

pub struct EmbedAssets {
    fallback: AllAssets,
}

impl EmbedAssets {
    pub fn new() -> Self {
        Self {
            fallback: AllAssets,
        }
    }
}

impl Default for EmbedAssets {
    fn default() -> Self {
        Self::new()
    }
}

impl AssetSource for EmbedAssets {
    fn load(&self, path: &str) -> anyhow::Result<Option<Cow<'static, [u8]>>> {
        match Assets::get(path) {
            Some(file) => Ok(Some(file.data)),
            None => self.fallback.load(path),
        }
    }

    fn list(&self, path: &str) -> anyhow::Result<Vec<SharedString>> {
        let mut ours: Vec<SharedString> = Assets::iter()
            .filter(|candidate| candidate.starts_with(path))
            .map(SharedString::from)
            .collect();
        ours.extend(self.fallback.list(path)?);
        Ok(ours)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn our_assets_load_first_and_gpui_kit_provides_the_family_icons() {
        let assets = EmbedAssets::new();
        assert!(
            assets
                .load("icons/scribe-tray-idle.svg")
                .expect("asset lookup")
                .is_some(),
            "the app's own T08 tray asset is embedded"
        );
        for icon in [
            "icons/minus.svg",
            "icons/x.svg",
            "icons/clock.svg",
            "icons/info.svg",
            "icons/settings.svg",
        ] {
            assert!(
                assets.load(icon).expect("asset lookup").is_some(),
                "the family glyph {icon} is embedded"
            );
        }
    }
}
