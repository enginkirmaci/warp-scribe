# ADR 0006 — Warp Scribe brand icon and family mark (T08)

Status: accepted. The owner selected **G — Studio Mic** from the round-3
microphone-based concepts on 2026-12-15. The final app assets, packaging
icons, Windows ICO, desktop entry and family mark/glyph sources are in the
repository; the kit About wiring is T09's job (nothing under
`warp-suite/kits` was touched here).

Date: 2026-12-15
Environment: suite icon recipe (`rsvg-convert 2.63.4`, ImageMagick 7.1.2-36,
Pillow), app repository `warp-scribe 0.1.5`, `app.toml` `icon_prefix =
"warpscribe"`, `scalable_svg = "packaging/linux/icons/warpscribe.svg"`.

## Context

Warp Scribe needs its own icon and family About mark, in the suite's visual
language, distinct from the old `omarchy-scribe` icon (a simple monochrome
bar microphone) and from the marks of Station (bars), Agent (spark), Notes
(page), Flow (chevrons), SnapIt (zones) and Pomodoro (stopwatch/ring).

Two earlier rounds were shown to the owner and not selected:

- round 1: A "Wave & Caret" (W waveform + caret), B "Voice Bubble";
- round 2: C "Quill", D "Inkwell", E "Ink Swash".

The owner then asked for microphone-based concepts. Round 3 offered F
"Handheld Mic" (diagonal handheld mic), G "Studio Mic" (rounded-square studio
capsule with grille slots, shock-mount yoke and stand) and H "Capsule Wave"
(pill capsule on a cradle with a wavy base). The owner chose **G**.

## Decision

### The mark — Studio Mic

The icon is a front-facing studio microphone on a 128 grid:

- lead shape: the rounded-square capsule (`x=36..92, y=12..78, rx=20`, shifted
  down 3 in the final geometry), filled with the suite chalk gradient
  `#FFFFFF` → `#F2F3F4`;
- second shape: three Electric Blue `#2878F0` rounded grille slots
  (`x=46..82, y=24/36/48, h=8, rx=4`), the blue U-shaped shock-mount yoke
  (`M26 52 V62 C26 80 43 90 64 90 C85 90 102 80 102 62 V52`, stroke 8,
  round caps), the blue stem (`M64 90 V102`) and the blue base
  (`x=42..86, y=100..110, rx=5`);
- the suite drop shadow (`feDropShadow dx=0 dy=2 stdDeviation=2.2
  flood-opacity=0.24`) on a transparent ground;
- `role="img" aria-label="Warp Scribe"`, no `<text>` elements, no baked text
  at any size; no part of the old `omarchy-scribe` icon is reused.

The 24-box family decomposition follows the kit marks:

- lead (`assets/icons/scribe-mark.svg`): the capsule;
- second (`assets/icons/scribe-mark-second.svg`): grille slots, yoke, stem and
  base, `currentColor`;
- glyph (`assets/icons/scribe-glyph.svg`): capsule + second at
  `opacity=".45"`, `currentColor` — the family glyph convention.

All 24-box assets are monochrome `currentColor` with no literal colour, so
the caller tints them (titlebar/About mark pair, tray). On `BRAND_GROUND`
`#141517` the mark pair paints chalk `#F2F3F4` on the capsule and Electric
Blue on the grille/mount, matching the family marks.

The 16 px render keeps the white capsule, the blue grille rows and the blue
base/stand legible; 16/32/64/256 were inspected from the final packaging PNGs.

### Final app packaging assets

- `packaging/linux/icons/warpscribe.svg` — the 128 scalable mark (source of
  truth for all packaging renders; matches `app.toml` `scalable_svg`).
- `packaging/linux/icons/warpscribe-16.png`, `-24`, `-32`, `-48`, `-64`,
  `-128`, `-256`, `-512` — the suite hicolor pipeline steps, named with
  `icon_prefix = "warpscribe"` so `scripts/build/build.sh` picks them up.
- `packaging/windows/warp-scribe.ico` — seven PNG-compressed frames (16, 24,
  32, 48, 64, 128, 256), matching the other apps' `.ico`; `build.rs` already
  passes `packaging/windows/warp-scribe.ico` to the Windows resource block.
- `packaging/linux/warp-scribe.desktop` —
  `Name=Warp Scribe`,
  `Exec=__WARP_SUITE_BIN__/warp-scribe` (resolved by the suite at install),
  **`Icon=warpscribe`**, **`StartupWMClass=warp-scribe`**,
  `Terminal=false`, `Categories=Utility;`. The window's `app_id` in the GPUI
  host is `warp-scribe`, matching `StartupWMClass`.

### App-owned family and tray sources

Under `assets/icons/` (so `scripts/meta/check-icons.py` validates them):

- `scribe-mark.svg`, `scribe-mark-second.svg`, `scribe-glyph.svg` — the
  family mark pair and glyph described above.
- `scribe-tray-idle.svg` — the glyph (second voice at 45%).
- `scribe-tray-listening.svg` — the glyph with the grille/mount fully on and
  a small live dot at the top right.
- `scribe-tray-transcribing.svg` — the glyph with the grille/mount fully on.
- `scribe-tray-error.svg` — the glyph with a small quiet exclamation at the
  top right.

These names are deliberate: the kit's future About files are
`assets/glyphs/scribe.svg`, `assets/marks/scribe.svg` and
`assets/marks/scribe-second.svg` (T09); using `scribe-glyph.svg`,
`scribe-mark.svg` and `scribe-mark-second.svg` in the app keeps
`check-icons.py`'s "one home" rule happy (an app copy named exactly like a
family glyph would be flagged once T09 lands). The tray phase files are
monochrome sources; T23 owns the real tray implementation and may colour or
rasterise them to `ksni` ARGB32 pixmaps.

### T09 handoff (kit files, not edited here)

| kit path | copy of app asset |
| --- | --- |
| `kits/warpui-kit-core/assets/marks/scribe.svg` | `assets/icons/scribe-mark.svg` |
| `kits/warpui-kit-core/assets/marks/scribe-second.svg` | `assets/icons/scribe-mark-second.svg` |
| `kits/warpui-kit-core/assets/glyphs/scribe.svg` | `assets/icons/scribe-glyph.svg` |

T09 owns `AppId::Scribe`, the `SUITE` row, the per-app licence/copyright
change, the kit tag and the app pin. No kit file, manifest or other app was
modified by T08.

## Verification

- `rsvg-convert -w N -h N packaging/linux/icons/warpscribe.svg` for
  N in 16, 24, 32, 48, 64, 128, 256, 512: all PNGs report the exact square
  dimensions and are RGBA.
- `packaging/windows/warp-scribe.ico`: 7 PNG-compressed frames
  (16, 24, 32, 48, 64, 128, 256), verified by reading the ICO directory and
  `magick identify`/`file`.
- All new SVGs (packaging SVG + 7 `assets/icons/scribe-*.svg`) parse as XML;
  no `<text>` element exists in any of them.
- 16/32/64/256 final renders inspected (including the contact sheet in
  `.build/brand-concepts/concept-g-studio-mic/sheet.png` and a zoomed 16 px
  check): the capsule, grille and stand read as a studio microphone at all
  four sizes.
- `python3 scripts/meta/check-icons.py` from the suite root:
  `icons ok (164 files, 106 distinct glyphs, 10 name(s) in more than one app,
  10 let differ)` — exit 0.
- `packaging/linux/warp-scribe.desktop` checked for
  `Icon=warpscribe`, `StartupWMClass=warp-scribe`, and the
  `__WARP_SUITE_BIN__` Exec placeholder the suite build rewrites.
- Old `omarchy-scribe` assets, other apps' icons and `warp-suite/kits/` were
  not changed.

## Consequences

- The app icon, Windows exe icon, desktop entry and family About will all
  identify Warp Scribe by the Studio Mic: capsule (chalk) + grille, shock
  mount and stand (Electric Blue).
- T09 can copy the three 24-box sources verbatim into the kit; its About
  `AppId::Scribe` (`key() == "scribe"`) then renders the same mark/glyph as
  the app and the desktop entry.
- T23 should replace the probe's generated tray pixmaps with real phase
  icons derived from `scribe-tray-*.svg`; T24 keeps the overlay palette and
  typography matching this brand.
