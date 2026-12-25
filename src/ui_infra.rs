//! Shared, zero-dependency UI infrastructure portable across the Web frontend
//! (`src/web/static/*`) and the native `wgpu` desktop workspace (`src/wgpu_workspace.rs`).
//!
//! Keeps color palettes, layout metrics, starter prompts, markdown block parsing,
//! verbosity modes, inspector tabs, and UI action intents in ONE pure-Rust crate
//! module so both Web and native WGPU surfaces remain visually synchronized without
//! duplicating constants or bundling Chromium/Electron.

use serde::{Deserialize, Serialize};

/// Canonical RGBA color helper (`[r, g, b, a]`).
pub type Rgba = [u8; 4];
/// Canonical RGB color helper (`[r, g, b]`).
pub type Rgb = [u8; 3];

use std::collections::BTreeMap;

/// The shipped palettes, in the order a picker shows them.
///
/// Dark first because it is the default and what every existing install is
/// showing. The rest are ordered by feel rather than alphabetically: warm
/// sepia, the two cool darks, solarized daylight, maximum contrast, the
/// white daylight theme, and then the personalities - the frosted slate, the
/// warm paper, the neon dusk, the muted linen and the green terminal.
///
/// This stays a tuple of `(slug, label, tokens)` because the catalog endpoint
/// and the native picker destructure it that way. The non-colour half of each
/// theme lives in `BUILTIN_PERSONALITIES`, keyed by the same slug, and a test
/// pins the two tables to one another.
pub const BUILTIN_THEMES: [(&str, &str, ThemeTokens); 12] = [
    ("dark", "Midnight", ThemeTokens::DARK),
    ("sepia", "Amber Sepia", ThemeTokens::SEPIA),
    ("indigo", "Midnight Indigo", ThemeTokens::INDIGO),
    ("forest", "Quiet Forest", ThemeTokens::FOREST),
    ("solar", "Solarized Daylight", ThemeTokens::SOLAR),
    ("contrast", "High Contrast", ThemeTokens::CONTRAST),
    ("light", "Daylight", ThemeTokens::LIGHT),
    ("slate-glass", "Slate Glass", ThemeTokens::SLATE_GLASS),
    ("paper", "Paper", ThemeTokens::PAPER),
    ("neon-dusk", "Neon Dusk", ThemeTokens::NEON_DUSK),
    ("linen", "Linen", ThemeTokens::LINEN),
    ("terminal", "Terminal Green", ThemeTokens::TERMINAL),
];

/// Single source of truth for the Harness dark theme (`src/web/static/style.css` `:root`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThemeTokens {
    pub bg_base: Rgb,
    pub bg_sidebar: Rgb,
    pub bg_nav: Rgb,
    pub bg_card: Rgb,
    pub bg_card_hover: Rgb,
    pub bg_input: Rgb,
    pub bg_elevated: Rgb,
    pub bg_inspector: Rgb,

    pub border_subtle: Rgba,
    pub border_card: Rgba,
    pub border_focus: Rgba,
    pub border_hover: Rgba,

    pub text_primary: Rgb,
    pub text_secondary: Rgb,
    pub text_muted: Rgb,
    pub text_dim: Rgb,
    pub text_dark: Rgb,

    pub accent_blue: Rgb,
    pub accent_cyan: Rgb,
    pub accent_purple: Rgb,
    pub accent_green: Rgb,
    pub accent_amber: Rgb,
    pub accent_red: Rgb,
}

impl ThemeTokens {
    pub const DARK: Self = Self {
        bg_base: [0x09, 0x0a, 0x0e],       // --bg-base: #090a0e
        bg_sidebar: [0x0d, 0x0e, 0x13],    // --bg-sidebar: #0d0e13
        bg_nav: [0x0b, 0x0c, 0x11],        // --bg-nav: #0b0c11
        bg_card: [0x12, 0x13, 0x1a],       // --bg-card: #12131a
        bg_card_hover: [0x17, 0x19, 0x23], // --bg-card-hover: #171923
        bg_input: [0x13, 0x14, 0x1c],      // --bg-input: #13141c
        bg_elevated: [0x19, 0x1b, 0x25],   // --bg-elevated: #191b25
        bg_inspector: [0x0d, 0x0e, 0x14],  // --bg-inspector: #0d0e14

        border_subtle: [0xff, 0xff, 0xff, 17], // rgba(255,255,255,0.065)
        border_card: [0xff, 0xff, 0xff, 24],   // rgba(255,255,255,0.095)
        border_focus: [0x60, 0xa5, 0xfa, 115], // rgba(96,165,250,0.45)
        border_hover: [0xff, 0xff, 0xff, 41],  // rgba(255,255,255,0.16)

        text_primary: [0xec, 0xee, 0xf2],   // --text-primary: #eceef2
        text_secondary: [0xa1, 0xa6, 0xb4], // --text-secondary: #a1a6b4
        text_muted: [0x9a, 0xa0, 0xb0],     // --text-muted: #9aa0b0
        text_dim: [0x7c, 0x82, 0x90],       // --text-dim: #7c8290
        text_dark: [0x09, 0x0a, 0x0e],

        accent_blue: [0x3b, 0x82, 0xf6],   // --accent-blue: #3b82f6
        accent_cyan: [0x06, 0xb6, 0xd4],   // --accent-cyan: #06b6d4
        accent_purple: [0x8b, 0x5c, 0xf6], // --accent-purple: #8b5cf6
        accent_green: [0x10, 0xb9, 0x81],  // --accent-green: #10b981
        accent_amber: [0xf5, 0x9e, 0x0b],  // --accent-amber: #f59e0b
        accent_red: [0xef, 0x44, 0x44],    // --accent-red: #ef4444
    };

    #[inline]
    pub const fn rgba(rgb: Rgb, a: u8) -> Rgba {
        [rgb[0], rgb[1], rgb[2], a]
    }

    /// The single source of truth for the Harness light theme.
    ///
    /// This is the reason `ThemeTokens` is a struct of named colours rather than
    /// a bag of hexes: the second theme is a second constant, not a second
    /// codebase. The class name `dark-theme` on `<body>` has been the only theme
    /// rule since wave 1, which implied a light sibling that was never built.
    ///
    /// The accents are DARKER than the dark theme's, not the same. On a white
    /// surface the same blue is roughly half the contrast, and an accent you can
    /// read is not an accent you squint at.
    pub const LIGHT: Self = Self {
        bg_base: [0xf7, 0xf8, 0xfa],       // --bg-base: #f7f8fa
        bg_sidebar: [0xff, 0xff, 0xff],    // --bg-sidebar: #ffffff
        bg_nav: [0xee, 0xf0, 0xf4],        // --bg-nav: #eef0f4
        bg_card: [0xff, 0xff, 0xff],       // --bg-card: #ffffff
        bg_card_hover: [0xf1, 0xf3, 0xf6], // --bg-card-hover: #f1f3f6
        bg_input: [0xff, 0xff, 0xff],      // --bg-input: #ffffff
        bg_elevated: [0xff, 0xff, 0xff],   // --bg-elevated: #ffffff
        bg_inspector: [0xf2, 0xf4, 0xf7],  // --bg-inspector: #f2f4f7

        border_subtle: [0x0f, 0x12, 0x18, 13], // rgba(15,18,24,0.05)
        border_card: [0x0f, 0x12, 0x18, 22],   // rgba(15,18,24,0.09)
        border_focus: [0x25, 0x63, 0xeb, 128], // rgba(37,99,235,0.5) - the light accent, as the dark ring is its own
        border_hover: [0x0f, 0x12, 0x18, 44],  // rgba(15,18,24,0.17)

        text_primary: [0x0f, 0x12, 0x18],   // --text-primary: #0f1218
        text_secondary: [0x4a, 0x51, 0x60], // --text-secondary: #4a5160
        text_muted: [0x5a, 0x61, 0x70],     // --text-muted: #5a6170
        text_dim: [0x6b, 0x72, 0x80],      // --text-dim: #6b7280
        // Ink for text sitting ON an accent fill. In the dark theme that is the
        // near-black base; on a light theme it is white, because the accent fills
        // stay saturated.
        text_dark: [0xff, 0xff, 0xff],

        accent_blue: [0x25, 0x63, 0xeb],   // --accent-blue: #2563eb
        accent_cyan: [0x0e, 0x74, 0x90],   // --accent-cyan: #0e7490 (darkened: white ink must clear 4.5:1)
        accent_purple: [0x7c, 0x3a, 0xed], // --accent-purple: #7c3aed
        accent_green: [0x04, 0x78, 0x57],  // --accent-green: #047857 (darkened: white ink must clear 4.5:1)
        accent_amber: [0xb4, 0x53, 0x09],  // --accent-amber: #b45309
        accent_red: [0xdc, 0x26, 0x26],    // --accent-red: #dc2626
    };

    /// A warm, paper-toned dark reading theme for long writing sessions and
    /// low-light evening use, when cold white light feels harsh. Roasted-umber
    /// surfaces rather than grey-black, so the whole console reads as paper
    /// under a lamp instead of a screen in a dark room.
    pub const SEPIA: Self = Self {
        bg_base: [0x1b, 0x15, 0x10],
        bg_sidebar: [0x22, 0x1a, 0x13],
        bg_nav: [0x17, 0x11, 0x0c],
        bg_card: [0x24, 0x1c, 0x14],
        bg_card_hover: [0x2d, 0x24, 0x18],
        bg_input: [0x1f, 0x18, 0x11],
        bg_elevated: [0x2a, 0x21, 0x18],
        bg_inspector: [0x1e, 0x18, 0x12],

        border_subtle: [0xff, 0xf0, 0xd6, 23],
        border_card: [0xff, 0xf0, 0xd6, 36],
        border_focus: [0xe0, 0xa3, 0x3e, 128],
        border_hover: [0xff, 0xf0, 0xd6, 61],

        text_primary: [0xf2, 0xe6, 0xd3],
        text_secondary: [0xcb, 0xb6, 0x8f],
        text_muted: [0xb8, 0xa3, 0x82],
        text_dim: [0x9c, 0x8a, 0x6a],
        text_dark: [0x24, 0x17, 0x08],

        accent_blue: [0x7b, 0x9d, 0xf2],
        accent_cyan: [0x56, 0xb8, 0xc2],
        accent_purple: [0xa7, 0x8b, 0xfa],
        accent_green: [0x8a, 0xa5, 0x4f],
        accent_amber: [0xf0, 0xc5, 0x3f],
        accent_red: [0xe0, 0x60, 0x50],
    };

    /// A deep cool navy dark theme with one warm amber accent, for focus work
    /// at night when near-black feels empty. Indigo instead of black buys depth
    /// for free, and keeping exactly ONE warm accent is what makes the amber
    /// read as a signal rather than as another colour.
    pub const INDIGO: Self = Self {
        bg_base: [0x0a, 0x10, 0x26],
        bg_sidebar: [0x0d, 0x15, 0x33],
        bg_nav: [0x09, 0x10, 0x22],
        bg_card: [0x10, 0x1a, 0x3a],
        bg_card_hover: [0x16, 0x22, 0x47],
        bg_input: [0x0f, 0x18, 0x37],
        bg_elevated: [0x18, 0x26, 0x48],
        bg_inspector: [0x0d, 0x15, 0x33],

        border_subtle: [0xdb, 0xe4, 0xff, 32],
        border_card: [0xdb, 0xe4, 0xff, 36],
        border_focus: [0x6e, 0xa8, 0xfe, 128],
        border_hover: [0xdb, 0xe4, 0xff, 61],

        text_primary: [0xe6, 0xeb, 0xf7],
        text_secondary: [0xa9, 0xb6, 0xd6],
        text_muted: [0x95, 0xa2, 0xc4],
        text_dim: [0x78, 0x86, 0xab],
        text_dark: [0x07, 0x11, 0x28],

        accent_blue: [0x6e, 0xa8, 0xfe],
        accent_cyan: [0x22, 0xcf, 0xbe],
        accent_purple: [0xa7, 0x8b, 0xfa],
        accent_green: [0x2b, 0xc9, 0x5f],
        accent_amber: [0xf0, 0xb4, 0x29],
        // Rose rather than alarm red: a cool palette keeps its warm accents
        // counted, and the third warm one gets a hue of its own.
        accent_red: [0xf2, 0x71, 0x7f],
    };

    /// An off-white working theme with the Solarized palette's hues tuned for
    /// contrast. Canonical Solarized accents fail AA on their own base3
    /// (3.1-3.4:1), so this is the palette with the accents DARKENED rather
    /// than the palette as published - a citation is not a licence to ship
    /// unreadable buttons.
    pub const SOLAR: Self = Self {
        bg_base: [0xfd, 0xf6, 0xe3],
        bg_sidebar: [0xf6, 0xef, 0xdc],
        bg_nav: [0xee, 0xe8, 0xd5],
        bg_card: [0xfd, 0xf6, 0xe3],
        bg_card_hover: [0xf3, 0xe9, 0xd0],
        bg_input: [0xff, 0xfd, 0xf3],
        bg_elevated: [0xf8, 0xf0, 0xd8],
        bg_inspector: [0xf2, 0xea, 0xd3],

        border_subtle: [0x2b, 0x35, 0x3c, 34],
        border_card: [0x2b, 0x35, 0x3c, 41],
        border_focus: [0x1c, 0x6d, 0xc0, 140],
        border_hover: [0x2b, 0x35, 0x3c, 61],

        text_primary: [0x00, 0x2b, 0x36],
        text_secondary: [0x3a, 0x5a, 0x61],
        text_muted: [0x4e, 0x64, 0x69],
        text_dim: [0x5f, 0x70, 0x75],
        text_dark: [0xff, 0xff, 0xff],

        accent_blue: [0x1a, 0x6e, 0xc6],
        accent_cyan: [0x12, 0x73, 0x6e],
        accent_purple: [0x57, 0x47, 0xc4],
        accent_green: [0x5f, 0x7a, 0x1a],
        accent_amber: [0x96, 0x52, 0x0a],
        accent_red: [0xa6, 0x22, 0x20],
    };

    /// A calm natural dark theme built from desaturated moss, sage and clay
    /// tones, for long stretches of reading logs and code with less visual
    /// heat. Accents are held at 28-50% saturation while their HUE POSITIONS
    /// stay put, so green still reads as green and red still reads as stop.
    pub const FOREST: Self = Self {
        bg_base: [0x0e, 0x14, 0x10],
        bg_sidebar: [0x12, 0x1b, 0x14],
        bg_nav: [0x0d, 0x13, 0x0f],
        bg_card: [0x16, 0x21, 0x1a],
        bg_card_hover: [0x1c, 0x2a, 0x20],
        bg_input: [0x13, 0x1d, 0x15],
        bg_elevated: [0x1a, 0x27, 0x1d],
        bg_inspector: [0x12, 0x1b, 0x14],

        border_subtle: [0xd6, 0xe8, 0xd6, 30],
        border_card: [0xd6, 0xe8, 0xd6, 33],
        border_focus: [0x84, 0xa8, 0x60, 128],
        border_hover: [0xd6, 0xe8, 0xd6, 56],

        text_primary: [0xdf, 0xe9, 0xdc],
        text_secondary: [0xa9, 0xbd, 0xa6],
        text_muted: [0x92, 0xa6, 0x8f],
        text_dim: [0x74, 0x82, 0x6f],
        text_dark: [0x10, 0x1a, 0x12],

        accent_blue: [0x7b, 0xa7, 0xc9],
        accent_cyan: [0x5a, 0xa9, 0xa2],
        accent_purple: [0xa5, 0x8f, 0xc0],
        accent_green: [0x84, 0xa8, 0x60],
        accent_amber: [0xd8, 0xab, 0x42],
        accent_red: [0xd0, 0x76, 0x60],
    };

    /// A maximum-contrast theme for glare, low vision and bright rooms:
    /// pure black, a 21:1 body text ratio, and borders loud enough to be
    /// found without being read. Stock `#ef4444` on black is only 4.4:1, so
    /// the red here is lightened to `#ff7575` - the exception being the whole
    /// point of the theme.
    pub const CONTRAST: Self = Self {
        bg_base: [0x00, 0x00, 0x00],
        bg_sidebar: [0x05, 0x05, 0x05],
        bg_nav: [0x00, 0x00, 0x00],
        bg_card: [0x0b, 0x0b, 0x0b],
        bg_card_hover: [0x15, 0x15, 0x15],
        bg_input: [0x0a, 0x0a, 0x0a],
        bg_elevated: [0x17, 0x17, 0x17],
        bg_inspector: [0x06, 0x06, 0x06],

        border_subtle: [0xff, 0xff, 0xff, 77],
        border_card: [0xff, 0xff, 0xff, 115],
        border_focus: [0xff, 0xff, 0xff, 217],
        border_hover: [0xff, 0xff, 0xff, 153],

        text_primary: [0xff, 0xff, 0xff],
        text_secondary: [0xd4, 0xd4, 0xd4],
        text_muted: [0xba, 0xba, 0xba],
        text_dim: [0xa5, 0xa5, 0xa5],
        text_dark: [0x00, 0x00, 0x00],

        accent_blue: [0x6b, 0xa5, 0xff],
        accent_cyan: [0x3e, 0xe0, 0xe8],
        accent_purple: [0xcd, 0xa6, 0xff],
        accent_green: [0x4f, 0xe0, 0x85],
        accent_amber: [0xff, 0xb4, 0x3d],
        accent_red: [0xff, 0x75, 0x75],
    };

    /// A cool blue-grey dark theme for frosted-pane work: the palette is
    /// deliberately close-ranged (base to card is a few steps) because the
    /// glass surface layer supplies the depth, and a wide palette under
    /// translucency reads as mud.
    pub const SLATE_GLASS: Self = Self {
        bg_base: [0x0b, 0x12, 0x20],
        bg_sidebar: [0x10, 0x1a, 0x2c],
        bg_nav: [0x0d, 0x15, 0x24],
        bg_card: [0x16, 0x21, 0x33],
        bg_card_hover: [0x1c, 0x2a, 0x40],
        bg_input: [0x13, 0x1d, 0x2e],
        bg_elevated: [0x1d, 0x2b, 0x42],
        bg_inspector: [0x12, 0x1c, 0x2d],

        border_subtle: [0xd6, 0xe6, 0xff, 30],
        border_card: [0xd6, 0xe6, 0xff, 38],
        border_focus: [0x5a, 0xa7, 0xff, 140],
        border_hover: [0xd6, 0xe6, 0xff, 58],

        text_primary: [0xe8, 0xee, 0xf8],
        text_secondary: [0xaa, 0xb8, 0xcc],
        text_muted: [0x9b, 0xab, 0xc2],
        text_dim: [0x7d, 0x8e, 0xa6],
        text_dark: [0x07, 0x10, 0x1e],

        accent_blue: [0x5a, 0xa7, 0xff],
        accent_cyan: [0x3f, 0xd0, 0xd8],
        accent_purple: [0xa7, 0x8b, 0xfa],
        accent_green: [0x4a, 0xde, 0x80],
        accent_amber: [0xf5, 0xb8, 0x4a],
        accent_red: [0xf2, 0x72, 0x72],
    };

    /// A warm, ink-on-paper LIGHT theme: cream rather than white, with a
    /// serif voice and generous rhythm. It is the daylight reading theme,
    /// not a second dark one.
    pub const PAPER: Self = Self {
        bg_base: [0xf4, 0xef, 0xe4],
        bg_sidebar: [0xfa, 0xf6, 0xec],
        bg_nav: [0xec, 0xe5, 0xd6],
        bg_card: [0xff, 0xfd, 0xf7],
        bg_card_hover: [0xf6, 0xf0, 0xe3],
        bg_input: [0xff, 0xfd, 0xf7],
        bg_elevated: [0xff, 0xfd, 0xf7],
        bg_inspector: [0xf2, 0xec, 0xdf],

        border_subtle: [0x2a, 0x24, 0x18, 30],
        border_card: [0x2a, 0x24, 0x18, 40],
        border_focus: [0x2f, 0x5f, 0x8f, 140],
        border_hover: [0x2a, 0x24, 0x18, 61],

        text_primary: [0x2a, 0x24, 0x18],
        text_secondary: [0x5a, 0x51, 0x40],
        text_muted: [0x66, 0x5c, 0x48],
        text_dim: [0x7a, 0x70, 0x58],
        text_dark: [0xff, 0xfd, 0xf7],

        accent_blue: [0x2f, 0x5f, 0x8f],
        accent_cyan: [0x12, 0x6a, 0x6a],
        accent_purple: [0x6b, 0x4a, 0x8c],
        accent_green: [0x4f, 0x6b, 0x2a],
        accent_amber: [0x8a, 0x5a, 0x12],
        accent_red: [0x9c, 0x34, 0x28],
    };

    /// A deep violet night theme with glowing accents, meant to be read with
    /// the gradient surface on: base and card are close enough that the wash
    /// is depth, not a stripe.
    pub const NEON_DUSK: Self = Self {
        bg_base: [0x12, 0x0a, 0x1f],
        bg_sidebar: [0x18, 0x0d, 0x29],
        bg_nav: [0x0f, 0x08, 0x1b],
        bg_card: [0x1e, 0x12, 0x33],
        bg_card_hover: [0x28, 0x18, 0x45],
        bg_input: [0x1a, 0x0f, 0x2d],
        bg_elevated: [0x2a, 0x1a, 0x47],
        bg_inspector: [0x17, 0x0d, 0x28],

        border_subtle: [0xf0, 0xe9, 0xff, 34],
        border_card: [0xf0, 0xe9, 0xff, 42],
        border_focus: [0xc0, 0x84, 0xfc, 150],
        border_hover: [0xf0, 0xe9, 0xff, 63],

        text_primary: [0xf0, 0xe9, 0xff],
        text_secondary: [0xbc, 0xab, 0xda],
        text_muted: [0xa9, 0x96, 0xcc],
        text_dim: [0x8a, 0x76, 0xb0],
        text_dark: [0x0d, 0x06, 0x18],

        accent_blue: [0x63, 0xa8, 0xff],
        accent_cyan: [0x3e, 0xe6, 0xd8],
        accent_purple: [0xc0, 0x84, 0xfc],
        accent_green: [0x6e, 0xe7, 0xa0],
        accent_amber: [0xfb, 0xbf, 0x4a],
        accent_red: [0xfb, 0x71, 0x85],
    };

    /// A muted warm-grey LIGHT theme - the quiet cream one, without the sun.
    /// Same family as PAPER, cooler and flatter, for people who want the
    /// warmth without the yellow.
    pub const LINEN: Self = Self {
        bg_base: [0xef, 0xe9, 0xdf],
        bg_sidebar: [0xf6, 0xf1, 0xe8],
        bg_nav: [0xe7, 0xe0, 0xd4],
        bg_card: [0xf9, 0xf5, 0xee],
        bg_card_hover: [0xf1, 0xeb, 0xe0],
        bg_input: [0xfb, 0xf8, 0xf2],
        bg_elevated: [0xfb, 0xf8, 0xf2],
        bg_inspector: [0xec, 0xe5, 0xd9],

        border_subtle: [0x33, 0x30, 0x2a, 28],
        border_card: [0x33, 0x30, 0x2a, 38],
        border_focus: [0x3c, 0x64, 0x8c, 140],
        border_hover: [0x33, 0x30, 0x2a, 60],

        text_primary: [0x33, 0x30, 0x2a],
        text_secondary: [0x5f, 0x59, 0x4e],
        text_muted: [0x6a, 0x63, 0x57],
        text_dim: [0x7d, 0x75, 0x67],
        text_dark: [0xfb, 0xf8, 0xf2],

        accent_blue: [0x3c, 0x64, 0x8c],
        accent_cyan: [0x2a, 0x6f, 0x6b],
        accent_purple: [0x79, 0x55, 0x8f],
        accent_green: [0x5b, 0x6f, 0x3a],
        accent_amber: [0x94, 0x64, 0x1f],
        accent_red: [0xa3, 0x47, 0x36],
    };

    /// A green-on-black terminal theme: monospace voice, sharp corners, bold
    /// borders and flat elevation. Built for maximum legibility of logs and
    /// code, not for decoration.
    pub const TERMINAL: Self = Self {
        bg_base: [0x05, 0x0a, 0x05],
        bg_sidebar: [0x08, 0x10, 0x08],
        bg_nav: [0x04, 0x08, 0x04],
        bg_card: [0x0a, 0x12, 0x0a],
        bg_card_hover: [0x10, 0x1a, 0x10],
        bg_input: [0x0b, 0x14, 0x0b],
        bg_elevated: [0x12, 0x20, 0x12],
        bg_inspector: [0x09, 0x11, 0x09],

        border_subtle: [0xd8, 0xf5, 0xd0, 30],
        border_card: [0xd8, 0xf5, 0xd0, 38],
        border_focus: [0x5e, 0xe0, 0x7a, 150],
        border_hover: [0xd8, 0xf5, 0xd0, 58],

        text_primary: [0xd8, 0xf5, 0xd0],
        text_secondary: [0xa8, 0xd6, 0xa0],
        text_muted: [0x97, 0xc7, 0x8f],
        text_dim: [0x7a, 0xa6, 0x72],
        text_dark: [0x04, 0x10, 0x04],

        accent_blue: [0x6f, 0xb7, 0xff],
        accent_cyan: [0x4f, 0xe0, 0xc8],
        accent_purple: [0xc9, 0xa0, 0xff],
        accent_green: [0x5e, 0xe0, 0x7a],
        accent_amber: [0xe8, 0xc8, 0x4a],
        accent_red: [0xff, 0x7b, 0x6b],
    };

    /// Pick a theme by the name the config carries.
    ///
    /// Delegates to `Theme::by_name` so the palette half and the full
    /// `Theme` half cannot disagree: this used to know only light and dark,
    /// so `sepia` was SEPIA in a `Theme` and DARK here. `None` and unknown
    /// still answer `DARK`: dark is what every existing install is using, so
    /// an absent key must not silently re-theme anyone.
    pub fn by_name(name: &str) -> Self {
        Theme::by_name(name).tokens
    }

    /// The canonical slug of this palette, for writing back to the config.
    pub fn name(&self) -> &'static str {
        self.slug()
    }

    /// The other of the dark/light pair, for a two-state toggle. It is not a
    /// cycle through the twelve builtins - a picker is the control for that.
    pub fn toggled(&self) -> Self {
        if *self == Self::LIGHT {
            Self::DARK
        } else {
            Self::LIGHT
        }
    }

    pub fn hex(rgb: Rgb) -> String {
        format!("#{:02x}{:02x}{:02x}", rgb[0], rgb[1], rgb[2])
    }

    /// Generate canonical `:root` CSS variables for the Web UI bridge.
    pub fn to_css_variables(&self) -> String {
        format!(
            "--bg-base: {}; --bg-sidebar: {}; --bg-nav: {}; --bg-card: {}; \
             --bg-card-hover: {}; --bg-input: {}; --bg-elevated: {}; --bg-inspector: {}; \
             --border-subtle: {}; --border-card: {}; --border-focus: {}; --border-hover: {}; \
             --text-primary: {}; --text-secondary: {}; --text-muted: {}; --text-dim: {}; \
             --text-dark: {}; \
             --accent-blue: {}; --accent-cyan: {}; --accent-purple: {}; \
             --accent-green: {}; --accent-amber: {}; --accent-red: {};",
            Self::hex(self.bg_base),
            Self::hex(self.bg_sidebar),
            Self::hex(self.bg_nav),
            Self::hex(self.bg_card),
            Self::hex(self.bg_card_hover),
            Self::hex(self.bg_input),
            Self::hex(self.bg_elevated),
            Self::hex(self.bg_inspector),
            rgba_css(self.border_subtle),
            rgba_css(self.border_card),
            rgba_css(self.border_focus),
            rgba_css(self.border_hover),
            Self::hex(self.text_primary),
            Self::hex(self.text_secondary),
            Self::hex(self.text_muted),
            Self::hex(self.text_dim),
            Self::hex(self.text_dark),
            Self::hex(self.accent_blue),
            Self::hex(self.accent_cyan),
            Self::hex(self.accent_purple),
            Self::hex(self.accent_green),
            Self::hex(self.accent_amber),
            Self::hex(self.accent_red),
        )
    }

    /// A theme's `label()` is the display name; `slug()` is the stable key.
    ///
    /// Both exist because they fail differently: a label can be reworded without
    /// breaking a saved config, while a slug that changes silently re-themes
    /// nobody and loudly re-themes nobody who wrote it down.
    pub fn slug(&self) -> &'static str {
        for (s, _, tokens) in BUILTIN_THEMES {
            if tokens == *self {
                return s;
            }
        }
        "dark"
    }
}

/// Shape language: how sharp the corners of the interface are.
///
/// The three variants are the three answers an operator actually has - a
/// terminal-sharp console, the shipped soft default, and a rounded consumer
/// feel - and each maps onto the SAME four rungs (`--radius-sm` .. `--radius-xl`)
/// rather than defining its own scale. `Soft` is the default and reproduces
/// the values this stylesheet always had, which is what keeps the dark theme
/// pixel-identical at default property values.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RadiusStyle {
    Sharp,
    #[default]
    Soft,
    Round,
}

impl RadiusStyle {
    /// The four rungs, in pixels, in scale order (sm, md, lg, xl).
    pub const fn rungs(self) -> [u8; 4] {
        match self {
            Self::Sharp => [2, 4, 6, 8],
            Self::Soft => [6, 10, 14, 18],
            Self::Round => [10, 16, 22, 28],
        }
    }
}

/// How a theme's surfaces are finished: flat paint, a two-stop gradient, or
/// translucent panes over the base.
///
/// This is a THEME property, not an operator setting: a frosted theme is a
/// different product from the same palette painted flat. The web turns it into
/// custom properties (`--surface-blur`, translucent `-paint` twins); the native
/// window reads the same `Theme` and paints the gradient or the alpha blend.
/// The software painter has no backdrop blur - that is a compositor feature -
/// so glass on the native side is translucency only, honestly, not a faked
/// blur.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SurfaceStyle {
    #[default]
    Flat,
    Gradient,
    Glass,
}

impl SurfaceStyle {
    /// Backdrop blur in pixels: none unless the surface is glass.
    pub const fn blur_px(self) -> u8 {
        match self {
            Self::Glass => 18,
            Self::Flat | Self::Gradient => 0,
        }
    }

    /// The `saturate()` factor that goes with the blur. 1 is a no-op, so a
    /// non-glass theme composites exactly as it did.
    pub const fn saturate(self) -> &'static str {
        match self {
            Self::Glass => "1.35",
            Self::Flat | Self::Gradient => "1",
        }
    }

    /// Alpha (0-255) a background token paints at.
    ///
    /// The base is the backdrop and stays opaque; every surface stacked on it
    /// becomes a pane. A flat or gradient theme paints every surface opaque,
    /// which is what keeps the dark theme pixel-identical.
    pub fn surface_alpha(self, field: &str) -> u8 {
        if self != Self::Glass {
            return 255;
        }
        match field {
            "bg_base" => 255,
            "bg_sidebar" => 235,
            "bg_nav" => 220,
            "bg_card" => 217,
            "bg_card_hover" => 230,
            "bg_input" => 209,
            "bg_elevated" => 235,
            "bg_inspector" => 224,
            _ => 255,
        }
    }
}

/// Rhythm: how much air sits between things. A multiplier over the one
/// `--space-*` scale, never a second scale - `compact` tightens the rungs that
/// already exist, `roomy` opens them, and the rung names keep meaning what
/// they meant.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Density {
    Compact,
    #[default]
    Comfortable,
    Roomy,
}

impl Density {
    /// The `--density-scale` value: 1 is the shipped rhythm.
    pub const fn scale(self) -> &'static str {
        match self {
            Self::Compact => "0.85",
            Self::Comfortable => "1",
            Self::Roomy => "1.15",
        }
    }
}

/// Voice: the family body text is set in. Code stays monospace whatever this
/// says - this is the reading face, not the code face.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FontFamily {
    #[default]
    Sans,
    Serif,
    Mono,
}

impl FontFamily {
    /// The `--font-body` stack. Sans and mono reuse the existing stacks so
    /// there is one list per family; serif is the only new one.
    pub const fn stack(self) -> &'static str {
        match self {
            Self::Sans => "var(--font-sans)",
            Self::Serif => "Georgia, 'Iowan Old Style', 'Palatino Linotype', 'Book Antiqua', serif",
            Self::Mono => "var(--font-mono)",
        }
    }
}

/// Elevation language: how loudly a surface floats above the one behind it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ShadowStyle {
    Flat,
    #[default]
    Soft,
    Deep,
}

impl ShadowStyle {
    /// The four elevation rungs (`--shadow-1` .. `--shadow-4`), smallest first.
    ///
    /// `Soft` repeats the shadow values the stylesheet already painted, so the
    /// default theme is unchanged; `Flat` removes them and `Deep` doubles down.
    pub const fn rungs(self) -> [&'static str; 4] {
        match self {
            Self::Flat => ["none", "none", "none", "none"],
            Self::Soft => [
                "0 1px 3px rgba(0, 0, 0, 0.45)",
                "0 6px 18px var(--shadow-soft)",
                "0 14px 34px rgba(0, 0, 0, 0.65)",
                "0 24px 64px rgba(0, 0, 0, 0.85)",
            ],
            Self::Deep => [
                "0 2px 6px rgba(0, 0, 0, 0.55)",
                "0 10px 26px var(--shadow-soft)",
                "0 20px 46px rgba(0, 0, 0, 0.72)",
                "0 34px 86px rgba(0, 0, 0, 0.9)",
            ],
        }
    }
}

/// The non-colour half of a theme: shape, rhythm, voice, elevation, weight.
///
/// A palette alone is not a design system - two themes with the same 23
/// colours and a different radius and density read as different products.
/// These live beside `ThemeTokens` rather than inside it because `ThemeTokens`
/// is the 23-token wire contract the web editor and the native window already
/// speak, and because a theme saved before this wave is a colours-only object:
/// every field here is `#[serde(default)]`, so an old theme loads as exactly
/// itself. They are THEME properties, not operator settings - a theme carries
/// its personality, and a settings page that also has an opinion still wins
/// where it has one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThemeDesign {
    #[serde(default)]
    pub radius: RadiusStyle,
    #[serde(default)]
    pub density: Density,
    #[serde(default)]
    pub font_family: FontFamily,
    #[serde(default)]
    pub shadow: ShadowStyle,
    /// 1 or 2; anything else is refused by the parser.
    #[serde(default = "default_border_weight")]
    pub border_weight: u8,
    /// Flat paint, a derived two-stop gradient, or translucent panes. Old
    /// themes have no key and load as `flat`, which is what they were.
    #[serde(default)]
    pub surface_style: SurfaceStyle,
}

fn default_border_weight() -> u8 {
    1
}

// Hand-written rather than derived: `u8::default()` is 0, and a theme with no
// border at all is not the default theme - one pixel is.
impl Default for ThemeDesign {
    fn default() -> Self {
        Self {
            radius: RadiusStyle::default(),
            density: Density::default(),
            font_family: FontFamily::default(),
            shadow: ShadowStyle::default(),
            border_weight: default_border_weight(),
            surface_style: SurfaceStyle::default(),
        }
    }
}

impl ThemeDesign {
    /// The design property names, in the order the editor shows them. Also the
    /// list the flat JSON parser accepts as known keys.
    pub const FIELDS: [&'static str; 6] = [
        "radius",
        "density",
        "font_family",
        "shadow",
        "border_weight",
        "surface_style",
    ];

    /// The CSS custom properties this design resolves to. This is the design
    /// half of the ONE resolution point (`Theme::css_variables`); nothing
    /// else in the codebase is allowed to spell these values.
    pub fn css_variables(&self) -> Vec<(String, String)> {
        let [sm, md, lg, xl] = self.radius.rungs();
        let mut out = vec![
            ("--radius-sm".to_string(), format!("{sm}px")),
            ("--radius-md".to_string(), format!("{md}px")),
            ("--radius-lg".to_string(), format!("{lg}px")),
            ("--radius-xl".to_string(), format!("{xl}px")),
            ("--density-scale".to_string(), self.density.scale().to_string()),
            ("--font-body".to_string(), self.font_family.stack().to_string()),
            ("--border-width".to_string(), format!("{}px", self.border_weight)),
            (
                "--surface-blur".to_string(),
                format!("{}px", self.surface_style.blur_px()),
            ),
            (
                "--surface-saturate".to_string(),
                self.surface_style.saturate().to_string(),
            ),
            (
                // The whole filter as one value: `none` for flat and gradient
                // keeps the surfaces exactly as they painted before (and does
                // not open a stacking context), while glass composes the two
                // tokens above.
                "--surface-filter".to_string(),
                match self.surface_style {
                    SurfaceStyle::Glass => {
                        "blur(var(--surface-blur)) saturate(var(--surface-saturate))".to_string()
                    }
                    SurfaceStyle::Flat | SurfaceStyle::Gradient => "none".to_string(),
                },
            ),
        ];
        for (i, rung) in self.shadow.rungs().iter().enumerate() {
            out.push((format!("--shadow-{}", i + 1), rung.to_string()));
        }
        out
    }

    /// Parse the six optional keys out of a flat theme object.
    ///
    /// Absent means default; present but wrong is an error NAMING the field,
    /// the same contract the colour fields have - a half-applied theme fails
    /// at the door, not in the middle of a repaint.
    pub fn from_value(
        obj: &serde_json::Map<String, serde_json::Value>,
    ) -> Result<Self, String> {
        let radius = match obj.get("radius") {
            None => RadiusStyle::default(),
            Some(v) => serde_json::from_value::<RadiusStyle>(v.clone())
                .map_err(|e| format!("radius: {e}"))?,
        };
        let density = match obj.get("density") {
            None => Density::default(),
            Some(v) => serde_json::from_value::<Density>(v.clone())
                .map_err(|e| format!("density: {e}"))?,
        };
        let font_family = match obj.get("font_family") {
            None => FontFamily::default(),
            Some(v) => serde_json::from_value::<FontFamily>(v.clone())
                .map_err(|e| format!("font_family: {e}"))?,
        };
        let shadow = match obj.get("shadow") {
            None => ShadowStyle::default(),
            Some(v) => serde_json::from_value::<ShadowStyle>(v.clone())
                .map_err(|e| format!("shadow: {e}"))?,
        };
        let border_weight = match obj.get("border_weight") {
            None => default_border_weight(),
            Some(v) => match v.as_u64() {
                Some(1) => 1,
                Some(2) => 2,
                _ => return Err("border_weight: expected 1 or 2".to_string()),
            },
        };
        let surface_style = match obj.get("surface_style") {
            None => SurfaceStyle::default(),
            Some(v) => serde_json::from_value::<SurfaceStyle>(v.clone())
                .map_err(|e| format!("surface_style: {e}"))?,
        };
        Ok(Self { radius, density, font_family, shadow, border_weight, surface_style })
    }

    /// The flat JSON entries `to_value` writes back, so export -> edit ->
    /// import is a fixed point for the design fields too.
    pub fn to_value_entries(&self) -> [(&'static str, serde_json::Value); 6] {
        [
            ("radius", serde_json::json!(self.radius)),
            ("density", serde_json::json!(self.density)),
            ("font_family", serde_json::json!(self.font_family)),
            ("shadow", serde_json::json!(self.shadow)),
            ("border_weight", serde_json::json!(self.border_weight)),
            ("surface_style", serde_json::json!(self.surface_style)),
        ]
    }
}

/// Build a `ThemeDesign` in a const table without spelling out six defaults.
const fn design(
    radius: RadiusStyle,
    density: Density,
    font_family: FontFamily,
    shadow: ShadowStyle,
    border_weight: u8,
    surface_style: SurfaceStyle,
) -> ThemeDesign {
    ThemeDesign {
        radius,
        density,
        font_family,
        shadow,
        border_weight,
        surface_style,
    }
}

/// The non-colour personality of each builtin: a one-line description and the
/// design it resolves to, keyed by the same slug as `BUILTIN_THEMES`.
///
/// Parallel to that table rather than merged into it: `BUILTIN_THEMES` is the
/// tuple shape the catalog endpoint and the native picker destructure, and its
/// element type is a wire contract outside this module. A test pins the two to
/// the same slugs in the same order, so they cannot drift apart silently.
///
/// The first seven keep the default design - they shipped before the design
/// system existed and the dark theme must stay pixel-identical. The five
/// personalities after them each move at least two properties, which is the
/// half of `ThemeDesign` that was never exercised by a shipped theme.
pub const BUILTIN_PERSONALITIES: [(&str, &str, ThemeDesign); 12] = [
    ("dark", "The shipped near-black console.", design(
        RadiusStyle::Soft, Density::Comfortable, FontFamily::Sans,
        ShadowStyle::Soft, 1, SurfaceStyle::Flat)),
    ("sepia", "Warm paper tones under a lamp.", design(
        RadiusStyle::Soft, Density::Comfortable, FontFamily::Sans,
        ShadowStyle::Soft, 1, SurfaceStyle::Flat)),
    ("indigo", "Deep navy with one amber signal.", design(
        RadiusStyle::Soft, Density::Comfortable, FontFamily::Sans,
        ShadowStyle::Soft, 1, SurfaceStyle::Flat)),
    ("forest", "Moss, sage and clay - easy on long logs.", design(
        RadiusStyle::Soft, Density::Comfortable, FontFamily::Sans,
        ShadowStyle::Soft, 1, SurfaceStyle::Flat)),
    ("solar", "Solarized daylight with readable accents.", design(
        RadiusStyle::Soft, Density::Comfortable, FontFamily::Sans,
        ShadowStyle::Soft, 1, SurfaceStyle::Flat)),
    ("contrast", "Maximum contrast for glare and low vision.", design(
        RadiusStyle::Soft, Density::Comfortable, FontFamily::Sans,
        ShadowStyle::Soft, 1, SurfaceStyle::Flat)),
    ("light", "Clean white daylight.", design(
        RadiusStyle::Soft, Density::Comfortable, FontFamily::Sans,
        ShadowStyle::Soft, 1, SurfaceStyle::Flat)),
    ("slate-glass", "Frosted blue-slate panes over a deep base.", design(
        RadiusStyle::Round, Density::Compact, FontFamily::Sans,
        ShadowStyle::Deep, 1, SurfaceStyle::Glass)),
    ("paper", "Cream paper, serif voice, generous rhythm.", design(
        RadiusStyle::Soft, Density::Roomy, FontFamily::Serif,
        ShadowStyle::Flat, 1, SurfaceStyle::Flat)),
    ("neon-dusk", "Violet night with a gradient wash and glowing accents.", design(
        RadiusStyle::Sharp, Density::Comfortable, FontFamily::Sans,
        ShadowStyle::Deep, 2, SurfaceStyle::Gradient)),
    ("linen", "Muted warm linen - quiet, flat and soft.", design(
        RadiusStyle::Round, Density::Roomy, FontFamily::Sans,
        ShadowStyle::Flat, 1, SurfaceStyle::Flat)),
    ("terminal", "Green-on-black terminal: mono, sharp, high legibility.", design(
        RadiusStyle::Sharp, Density::Compact, FontFamily::Mono,
        ShadowStyle::Flat, 2, SurfaceStyle::Flat)),
];

/// The design a builtin slug resolves to; unknown slugs get the default.
pub fn builtin_design(slug: &str) -> ThemeDesign {
    BUILTIN_PERSONALITIES
        .iter()
        .find(|(s, _, _)| *s == slug)
        .map(|(_, _, d)| *d)
        .unwrap_or_default()
}

/// The one-line description of a builtin slug; empty for unknown slugs.
pub fn builtin_description(slug: &str) -> &'static str {
    BUILTIN_PERSONALITIES
        .iter()
        .find(|(s, _, _)| *s == slug)
        .map(|(_, d, _)| *d)
        .unwrap_or("")
}

/// One gradient painted behind a surface, for themes that want one.
///
/// The native painter has no gradient primitive, so it paints the bands itself
/// (see `wgpu_workspace::paint_surface`); the web turns this into a
/// `linear-gradient()` custom property. Both come from this one struct so the
/// two surfaces cannot disagree about a theme.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ThemeGradient {
    pub from: Rgb,
    pub to: Rgb,
    /// Degrees clockwise from "to top". 180 is the usual top-to-bottom.
    pub angle_deg: u16,
}

impl ThemeGradient {
    pub fn css(&self) -> String {
        format!(
            "linear-gradient({}deg, {}, {})",
            self.angle_deg,
            ThemeTokens::hex(self.from),
            ThemeTokens::hex(self.to)
        )
    }
}

/// A theme is a slug, a label, its tokens, and any gradients it carries.
///
/// `Deref` to `ThemeTokens` is deliberate: every existing call site reads
/// `self.theme.bg_card` and friends, and making them all `self.theme.tokens.*`
/// would touch hundreds of lines for no gain. Field access auto-derefs, so the
/// tokens stay reachable as `theme.<field>` and the new parts are
/// `theme.<slug|label|gradients>`.
///
/// Serialization is deliberately FLAT and hand-written (see the impls below):
/// the JSON a theme is stored in is the same JSON an operator pastes into the
/// validator, hex strings and all - one shape, one parser, no second format
/// to drift from the first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Theme {
    pub slug: String,
    pub label: String,
    /// One line shown under the name in a picker. Empty is allowed: a theme
    /// pasted before this field existed has nothing to say and loads as "".
    pub description: String,
    pub tokens: ThemeTokens,
    /// Shape, rhythm, voice, elevation and surface finish. Defaulted on load,
    /// so a colours-only theme from before this wave is unchanged.
    pub design: ThemeDesign,
    /// Keyed by token field name (`bg_base`, `bg_sidebar`, ...). A background
    /// with an entry here paints as a gradient everywhere it is the surface;
    /// everywhere else it falls back to its flat colour, because a gradient
    /// used as a border colour is not a thing.
    pub gradients: BTreeMap<String, ThemeGradient>,
}

const BG_FIELDS: [&str; 8] = [
    "bg_base",
    "bg_sidebar",
    "bg_nav",
    "bg_card",
    "bg_card_hover",
    "bg_input",
    "bg_elevated",
    "bg_inspector",
];

const HEX_FIELDS: [&str; 19] = [
    "bg_base",
    "bg_sidebar",
    "bg_nav",
    "bg_card",
    "bg_card_hover",
    "bg_input",
    "bg_elevated",
    "bg_inspector",
    "text_primary",
    "text_secondary",
    "text_muted",
    "text_dim",
    "text_dark",
    "accent_blue",
    "accent_cyan",
    "accent_purple",
    "accent_green",
    "accent_amber",
    "accent_red",
];
const BORDER_FIELDS: [&str; 4] = ["border_subtle", "border_card", "border_focus", "border_hover"];

impl std::ops::Deref for Theme {
    type Target = ThemeTokens;
    fn deref(&self) -> &ThemeTokens {
        &self.tokens
    }
}

impl Theme {
    /// A theme from a slug, a label and a palette.
    ///
    /// The personality - design and description - is looked up by slug, so a
    /// caller that only has the tuple from `BUILTIN_THEMES` (the catalog
    /// endpoint, the native picker) still gets the whole theme. An unknown
    /// slug is the default design with no description, which is what a custom
    /// theme with no saved design is.
    pub fn builtin(slug: &str, label: &str, tokens: ThemeTokens) -> Self {
        Self {
            slug: slug.to_string(),
            label: label.to_string(),
            description: builtin_description(slug).to_string(),
            tokens,
            design: builtin_design(slug),
            gradients: BTreeMap::new(),
        }
    }

    /// Resolve a theme from the name the config carries plus the saved theme,
    /// if there is one. The caller has already looked the name up; this is the
    /// one place the two answers become a theme, so the web's pre-paint frame,
    /// its runtime injection and the native window cannot disagree.
    pub fn resolve(name: &str, saved: Option<&Theme>) -> Theme {
        saved.cloned().unwrap_or_else(|| Self::by_name(name))
    }

    /// Resolve a theme by the slug the config carries.
    ///
    /// `None`, an empty string and an unknown slug all answer `dark`: dark is
    /// what every existing install is showing, so a typo must not silently
    /// re-theme anybody. A custom theme is matched by its slug elsewhere (the
    /// config owns those); this is the builtin half.
    pub fn by_name(name: &str) -> Self {
        let lowered = name.trim().to_ascii_lowercase();
        let slug = match lowered.as_str() {
            "" => "dark",
            // The alias light's config has always accepted.
            "day" => "light",
            other => other,
        };
        for (s, label, tokens) in BUILTIN_THEMES {
            if s == slug {
                return Self::builtin(s, label, tokens);
            }
        }
        Self::builtin("dark", "Midnight", ThemeTokens::DARK)
    }

    /// The gradient painted behind a background field, if any.
    ///
    /// An explicitly stored gradient always wins. Otherwise a `gradient`
    /// surface style derives a two-stop wash from the theme's own base and
    /// card surfaces - no new colour fields, and the same derivation on both
    /// surfaces because both call this one function. A flat or glass theme
    /// derives nothing.
    pub fn gradient_for(&self, field: &str) -> Option<ThemeGradient> {
        if let Some(g) = self.gradients.get(field) {
            return Some(*g);
        }
        if self.design.surface_style != SurfaceStyle::Gradient {
            return None;
        }
        let t = &self.tokens;
        match field {
            "bg_base" => Some(ThemeGradient {
                from: t.bg_base,
                to: t.bg_card,
                angle_deg: 180,
            }),
            "bg_sidebar" => Some(ThemeGradient {
                from: t.bg_sidebar,
                to: t.bg_card,
                angle_deg: 180,
            }),
            _ => None,
        }
    }

    /// Alpha (0-255) a background token paints at under this theme's surface
    /// style. Opaque for everything but glass; the base stays the backdrop.
    pub fn surface_alpha(&self, field: &str) -> u8 {
        self.design.surface_style.surface_alpha(field)
    }

    /// The `:root` custom properties this theme paints, as name/value pairs.
    ///
    /// THE one resolution point: colours, gradient paint twins and the design
    /// properties all come out of here. The web's pre-paint frame
    /// (`get_index`), its runtime injection (`/api/themes`) and the editor's
    /// live preview all call this, and the native window reads the same
    /// `Theme` fields directly because it has no CSS. A second copy of any of
    /// these values is how the page paint and the window disagree.
    ///
    /// Every background gets a `-paint` twin alongside its flat colour. The CSS
    /// paints surfaces from the twin, so a pasted gradient works with no
    /// per-theme stylesheet, and a theme with no gradient simply twin-paints its
    /// own flat colour. Borders and text keep using the flat name, because
    /// `border: 1px solid var(--...)` cannot take a gradient and a browser
    /// handed one silently drops the whole declaration.
    pub fn css_variables(&self) -> Vec<(String, String)> {
        let t = &self.tokens;
        let flat = t.to_css_variables();
        let mut out: Vec<(String, String)> = flat
            .split(';')
            .map(|pair| pair.trim())
            .filter(|pair| !pair.is_empty())
            .filter_map(|pair| pair.split_once(':'))
            .map(|(k, v)| (k.trim().to_string(), v.trim().to_string()))
            .collect();

        for field in [
            "bg_base",
            "bg_sidebar",
            "bg_nav",
            "bg_card",
            "bg_card_hover",
            "bg_input",
            "bg_elevated",
            "bg_inspector",
        ] {
            let name = format!("--{}", field.replace('_', "-"));
            let flat = match field {
                "bg_base" => t.bg_base,
                "bg_sidebar" => t.bg_sidebar,
                "bg_nav" => t.bg_nav,
                "bg_card" => t.bg_card,
                "bg_card_hover" => t.bg_card_hover,
                "bg_input" => t.bg_input,
                "bg_elevated" => t.bg_elevated,
                _ => t.bg_inspector,
            };
            // Explicit gradient, then a derived one, then the glass pane, then
            // the flat colour. Glass comes after gradients because a theme is
            // one surface style, and an explicit gradient on a glass theme is
            // still a gradient the author asked for.
            let paint = if let Some(g) = self.gradient_for(field) {
                g.css()
            } else {
                let alpha = self.surface_alpha(field);
                if alpha < 255 {
                    rgba_css([flat[0], flat[1], flat[2], alpha])
                } else {
                    ThemeTokens::hex(flat)
                }
            };
            out.push((format!("{name}-paint"), paint));
        }
        // The composer and the popover paint their own layered fills rather
        // than a bare background token. Both are emitted for EVERY theme, not
        // only glass: a custom property injected by the previous theme stays on
        // :root until something overwrites it, so switching glass -> flat has to
        // write the flat answer back. The non-glass strings are the exact
        // expressions style.css declares, so dark resolves to the same pixels.
        let glass = self.design.surface_style == SurfaceStyle::Glass;
        let input = self.tokens.bg_input;
        out.push((
            "--composer-fill".to_string(),
            if glass {
                rgba_css([input[0], input[1], input[2], self.surface_alpha("bg_input")])
            } else {
                "color-mix(in srgb, var(--bg-input) 94%, transparent)".to_string()
            },
        ));
        let elevated = self.tokens.bg_elevated;
        out.push((
            "--popover-fill".to_string(),
            if glass {
                rgba_css([
                    elevated[0],
                    elevated[1],
                    elevated[2],
                    self.surface_alpha("bg_elevated"),
                ])
            } else {
                "color-mix(in srgb, var(--surface-13) 97%, transparent)".to_string()
            },
        ));
        out.extend(self.design.css_variables());
        out
    }

    /// Parse a pasted theme. Strict on purpose: an unknown key or a malformed
    /// hex answers an error naming the field, because a half-applied theme
    /// fails in the middle of a repaint rather than at the door.
    pub fn from_json(slug: &str, json: &str) -> Result<Self, String> {
        let value: serde_json::Value =
            serde_json::from_str(json).map_err(|e| format!("theme JSON: {e}"))?;
        let mut theme = Self::from_value(&value)?;
        theme.slug = slug.to_string();
        Ok(theme)
    }

    // The one parser every entry point shares: the web's validate endpoint,
    // config load, and config save all funnel through here, so a theme that
    // loads is a theme that validates and vice versa.
    //
    // Accepted shape (flat, one JSON object). Any of the 19 hex colour fields
    // (3, 6 or 8 hex digits, hash-prefixed). The 4 border fields additionally
    // accept rgba(r, g, b, a). Optional <bg_field>_gradient objects with
    // from, to and angle_deg (defaults 180). Optional label, slug and
    // description. Optional design properties (radius, density, font_family,
    // shadow, border_weight, surface_style), each defaulted when absent so a
    // 23-colour theme from before the design system still loads as itself.
    //
    // Unknown keys are rejected so a typo in a hand-written theme cannot smuggle
    // a field the renderer ignores while the author believes it is applied.
    pub fn from_value(value: &serde_json::Value) -> Result<Self, String> {
        let obj = value
            .as_object()
            .ok_or_else(|| "theme must be a JSON object".to_string())?;

        let design = ThemeDesign::from_value(obj)?;
        let mut gradients: BTreeMap<String, ThemeGradient> = BTreeMap::new();
        let mut label: Option<String> = None;
        let mut slug: Option<String> = None;
        let mut description: Option<String> = None;

        for key in obj.keys() {
            if key == "label" || key == "slug" || key == "description" {
                continue;
            }
            if let Some(bg) = key.strip_suffix("_gradient") {
                if !BG_FIELDS.contains(&bg) {
                    return Err(format!("{key} is not a gradientable background field"));
                }
                continue;
            }
            if !HEX_FIELDS.contains(&key.as_str())
                && !BORDER_FIELDS.contains(&key.as_str())
                && !ThemeDesign::FIELDS.contains(&key.as_str())
            {
                return Err(format!("unknown theme field {key}"));
            }
        }

        let str_field = |k: &str| -> Result<&str, String> {
            match obj.get(k) {
                None => Err(format!("missing field {k}")),
                Some(v) => v
                    .as_str()
                    .ok_or_else(|| format!("{k}: expected a colour string")),
            }
        };
        let rgb = |k: &str| -> Result<Rgb, String> {
            parse_color(str_field(k)?)
                .map(|c| [c[0], c[1], c[2]])
                .map_err(|e| format!("{k}: {e}"))
        };
        let border = |k: &str| -> Result<Rgba, String> {
            parse_color(str_field(k)?).map_err(|e| format!("{k}: {e}"))
        };

        for field in BG_FIELDS {
            if let Some(g) = obj.get(&format!("{field}_gradient")) {
                let go = g
                    .as_object()
                    .ok_or_else(|| format!("{field}_gradient must be an object"))?;
                for gk in go.keys() {
                    if !matches!(gk.as_str(), "from" | "to" | "angle_deg") {
                        return Err(format!("unknown key {gk} in {field}_gradient"));
                    }
                }
                let from = go.get("from").and_then(|v| v.as_str())
                    .ok_or_else(|| format!("{field}_gradient is missing from"))?;
                let to = go.get("to").and_then(|v| v.as_str())
                    .ok_or_else(|| format!("{field}_gradient is missing to"))?;
                let angle_deg = match go.get("angle_deg") {
                    None => 180,
                    Some(v) => v
                        .as_u64()
                        .filter(|v| *v <= 360)
                        .ok_or_else(|| format!("{field}_gradient.angle_deg must be an integer 0-360"))?
                        as u16,
                };
                gradients.insert(
                    field.to_string(),
                    ThemeGradient {
                        from: parse_color(from)
                            .map(|c| [c[0], c[1], c[2]])
                            .map_err(|e| format!("{field}_gradient.from: {e}"))?,
                        to: parse_color(to)
                            .map(|c| [c[0], c[1], c[2]])
                            .map_err(|e| format!("{field}_gradient.to: {e}"))?,
                        angle_deg,
                    },
                );
            }
        }
        if let Some(v) = obj.get("label") {
            label = Some(
                v.as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| "label must be a non-empty string".to_string())?
                    .to_string(),
            );
        }
        if let Some(v) = obj.get("slug") {
            slug = Some(
                v.as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| "slug must be a non-empty string".to_string())?
                    .to_ascii_lowercase(),
            );
        }
        if let Some(v) = obj.get("description") {
            description = Some(
                v.as_str()
                    .ok_or_else(|| "description must be a string".to_string())?
                    .trim()
                    .to_string(),
            );
        }

        Ok(Self {
            slug: slug.unwrap_or_else(|| "custom".to_string()),
            label: label.unwrap_or_else(|| "Custom theme".to_string()),
            description: description.unwrap_or_default(),
            tokens: ThemeTokens {
                bg_base: rgb("bg_base")?,
                bg_sidebar: rgb("bg_sidebar")?,
                bg_nav: rgb("bg_nav")?,
                bg_card: rgb("bg_card")?,
                bg_card_hover: rgb("bg_card_hover")?,
                bg_input: rgb("bg_input")?,
                bg_elevated: rgb("bg_elevated")?,
                bg_inspector: rgb("bg_inspector")?,
                border_subtle: border("border_subtle")?,
                border_card: border("border_card")?,
                border_focus: border("border_focus")?,
                border_hover: border("border_hover")?,
                text_primary: rgb("text_primary")?,
                text_secondary: rgb("text_secondary")?,
                text_muted: rgb("text_muted")?,
                text_dim: rgb("text_dim")?,
                text_dark: rgb("text_dark")?,
                accent_blue: rgb("accent_blue")?,
                accent_cyan: rgb("accent_cyan")?,
                accent_purple: rgb("accent_purple")?,
                accent_green: rgb("accent_green")?,
                accent_amber: rgb("accent_amber")?,
                accent_red: rgb("accent_red")?,
            },
            design,
            gradients,
        })
    }

    /// The canonical flat JSON for a theme: the exact shape from_value
    /// accepts, so export -> edit -> import is a fixed point.
    pub fn to_value(&self) -> serde_json::Value {
        let t = &self.tokens;
        let mut map = serde_json::Map::new();
        map.insert("slug".into(), serde_json::Value::String(self.slug.clone()));
        map.insert("label".into(), serde_json::Value::String(self.label.clone()));
        if !self.description.is_empty() {
            map.insert(
                "description".into(),
                serde_json::Value::String(self.description.clone()),
            );
        }
        for (field, value) in [
            ("bg_base", t.bg_base), ("bg_sidebar", t.bg_sidebar), ("bg_nav", t.bg_nav),
            ("bg_card", t.bg_card), ("bg_card_hover", t.bg_card_hover), ("bg_input", t.bg_input),
            ("bg_elevated", t.bg_elevated), ("bg_inspector", t.bg_inspector),
            ("text_primary", t.text_primary), ("text_secondary", t.text_secondary),
            ("text_muted", t.text_muted), ("text_dim", t.text_dim), ("text_dark", t.text_dark),
            ("accent_blue", t.accent_blue), ("accent_cyan", t.accent_cyan),
            ("accent_purple", t.accent_purple), ("accent_green", t.accent_green),
            ("accent_amber", t.accent_amber), ("accent_red", t.accent_red),
        ] {
            map.insert(field.to_string(), serde_json::Value::String(ThemeTokens::hex(value)));
        }
        for (field, value) in [
            ("border_subtle", t.border_subtle), ("border_card", t.border_card),
            ("border_focus", t.border_focus), ("border_hover", t.border_hover),
        ] {
            map.insert(field.to_string(), serde_json::Value::String(rgba_css(value)));
        }
        for (field, gradient) in &self.gradients {
            map.insert(
                format!("{field}_gradient"),
                serde_json::json!({
                    "from": ThemeTokens::hex(gradient.from),
                    "to": ThemeTokens::hex(gradient.to),
                    "angle_deg": gradient.angle_deg,
                }),
            );
        }
        for (field, value) in self.design.to_value_entries() {
            map.insert(field.to_string(), value);
        }
        serde_json::Value::Object(map)
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string_pretty(&self.to_value()).unwrap_or_else(|_| "{}".to_string())
    }
}

impl serde::Serialize for Theme {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        self.to_value().serialize(serializer)
    }
}

impl<'de> serde::Deserialize<'de> for Theme {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let value = serde_json::Value::deserialize(deserializer)?;
        Theme::from_value(&value).map_err(serde::de::Error::custom)
    }
}


/// `rgba(r, g, b, a)` as a CSS string, with the alpha rounded to three
/// decimals (then trailing zeros trimmed) so the emitted value stays a
/// faithful round-trip of the `u8` alpha rather than `0.06666667`.
pub fn rgba_css(c: Rgba) -> String {
    let a = (c[3] as f32 / 255.0 * 1000.0).round() / 1000.0;
    let alpha = format!("{a:.3}");
    let alpha = alpha.trim_end_matches('0').trim_end_matches('.');
    format!("rgba({}, {}, {}, {})", c[0], c[1], c[2], alpha)
}

/// Parse `#rgb`, `#rrggbb`, `#rrggbbaa` or `rgba(r, g, b, a)` into an Rgba.
///
/// The border fields are alpha-carrying, which is why every colour in a theme
/// JSON accepts the `rgba()` form as well as a hex one.
pub fn parse_color(s: &str) -> Result<Rgba, String> {
    let t = s.trim();
    if let Some(rest) = t.strip_prefix('#') {
        if !rest.chars().all(|c| c.is_ascii_hexdigit()) {
            return Err(format!("`{s}` is not a hex colour"));
        }
        let wide = |i: usize, s: &str| -> Result<u8, String> {
            let hex = &s[i * 2..i * 2 + 2];
            u8::from_str_radix(hex, 16).map_err(|_| format!("`{s}` is not a hex colour"))
        };
        return match rest.len() {
            3 => {
                let one = |i: usize| -> Result<u8, String> {
                    let c = rest.as_bytes()[i] as char;
                    u8::from_str_radix(&format!("{c}{c}"), 16)
                        .map_err(|_| format!("`{s}` is not a hex colour"))
                };
                Ok([one(0)?, one(1)?, one(2)?, 255])
            }
            6 => Ok([wide(0, rest)?, wide(1, rest)?, wide(2, rest)?, 255]),
            8 => Ok([wide(0, rest)?, wide(1, rest)?, wide(2, rest)?, wide(3, rest)?]),
            _ => Err(format!("`{s}` is not a hex colour")),
        };
    }
    if let Some(rest) = t.strip_prefix("rgba(").and_then(|r| r.strip_suffix(')')) {
        let parts: Vec<&str> = rest.split(',').map(|p| p.trim()).collect();
        if parts.len() == 4 {
            let n = |p: &str| p.parse::<f32>().map_err(|_| format!("`{s}` is not rgba()"));
            let (r, g, b, a) = (n(parts[0])?, n(parts[1])?, n(parts[2])?, n(parts[3])?);
            let a8 = if a <= 1.0 { (a * 255.0).round() as u8 } else { a as u8 };
            return Ok([r.clamp(0.0, 255.0) as u8, g.clamp(0.0, 255.0) as u8, b.clamp(0.0, 255.0) as u8, a8]);
        }
    }
    Err(format!("`{s}` is not a colour"))
}

/// Shared layout geometry matching `src/web/static/style.css`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct LayoutSpec {
    pub sidebar_w: f32,
    pub inspector_w: f32,
    pub top_nav_h: f32,
    pub goal_banner_h: f32,
    pub stream_max_w: f32,
    pub composer_max_w: f32,
    pub radius_sm: f32,
    pub radius_md: f32,
    pub radius_lg: f32,
    pub radius_xl: f32,
}

impl LayoutSpec {
    pub const WEB_PARITY: Self = Self {
        sidebar_w: 264.0,
        // The base `.inspector-pane` width; the sheet narrows it in media
        // queries, which a fixed native panel cannot follow.
        inspector_w: 420.0,
        top_nav_h: 46.0,
        goal_banner_h: 34.0,
        stream_max_w: 820.0,
        composer_max_w: 820.0,
        radius_sm: 6.0,
        radius_md: 10.0,
        radius_lg: 14.0,
        radius_xl: 18.0,
    };
}

/// Starter card definition shared between the Web welcome canvas and native WGPU surface.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct StarterPromptSpec {
    pub tag: &'static str,
    pub title: &'static str,
    pub subtitle: &'static str,
    pub prompt: &'static str,
}

/// One slash command, as both surfaces advertise it. The NATIVE window has no
/// picker at all today, so until this list exists on the wire the operator has
/// to already know a command exists to type it.
#[derive(Debug, Clone, Copy, Serialize)]
pub struct SlashOptionSpec {
    /// With the leading slash: "/goal".
    pub name: &'static str,
    pub label: &'static str,
    pub desc: &'static str,
    /// The icon key the clients map to a glyph (reuse the web's existing keys).
    pub icon: &'static str,
}

pub const STARTER_PROMPTS: [StarterPromptSpec; 4] = [
    StarterPromptSpec {
        tag: "SYS",
        title: "Workspace & System Audit",
        subtitle: "Inspect host telemetry, memory & repo layout",
        prompt: "Check host telemetry, memory usage, and inspect the workspace structure.",
    },
    StarterPromptSpec {
        tag: "SWM",
        title: "Multi-Agent Swarm Review",
        subtitle: "Spawn parallel reviewers and summarize",
        prompt: "Spawn parallel subagents to review the codebase architecture and create a summary artifact.",
    },
    StarterPromptSpec {
        tag: "WEB",
        title: "Browser UI Inspection",
        subtitle: "Audit rendered DOM, layout, and console",
        prompt: "Use browser_ui to open http://localhost:3000, take a screenshot, and check for console errors or DOM issues.",
    },
    StarterPromptSpec {
        tag: "SRC",
        title: "Live Web Research",
        subtitle: "Search external docs and synthesize key points",
        prompt: "Search the web for the latest Rust engineering updates and summarize key highlights.",
    },
];

/// Provider preset catalog shared between Web UI and native WGPU Add Provider flow.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct ProviderPresetSpec {
    pub id: &'static str,
    pub name: &'static str,
    pub category: &'static str, // "popular" | "local" | "custom"
    pub badge: &'static str,
    pub api_base: &'static str,
    pub default_model: &'static str,
    pub requires_key: bool,
    pub key_placeholder: &'static str,
}

/// Ordered catalog: Popular Cloud, Local (No Key Needed), and Custom OpenAI-Compatible.
pub const PROVIDER_CATALOG: [ProviderPresetSpec; 17] = [
    ProviderPresetSpec {
        id: "openai",
        name: "OpenAI",
        category: "popular",
        badge: "OpenAI",
        api_base: "https://api.openai.com/v1",
        default_model: "gpt-4o",
        requires_key: false,
        key_placeholder: "sk-...",
    },
    ProviderPresetSpec {
        id: "anthropic",
        name: "Anthropic",
        category: "popular",
        badge: "Claude",
        api_base: "https://api.anthropic.com/v1",
        default_model: "claude-sonnet-4-20250514",
        requires_key: false,
        key_placeholder: "sk-ant-...",
    },
    ProviderPresetSpec {
        id: "google",
        name: "Google Gemini",
        category: "popular",
        badge: "Gemini",
        api_base: "https://generativelanguage.googleapis.com/v1beta/openai",
        default_model: "gemini-2.5-flash",
        requires_key: false,
        key_placeholder: "AIza...",
    },
    ProviderPresetSpec {
        id: "deepseek",
        name: "DeepSeek",
        category: "popular",
        badge: "DeepSeek",
        api_base: "https://api.deepseek.com/v1",
        default_model: "deepseek-chat",
        requires_key: false,
        key_placeholder: "sk-...",
    },
    ProviderPresetSpec {
        id: "openrouter",
        name: "OpenRouter",
        category: "popular",
        badge: "Router",
        api_base: "https://openrouter.ai/api/v1",
        default_model: "deepseek/deepseek-r1",
        requires_key: false,
        key_placeholder: "sk-or-v1-...",
    },
    ProviderPresetSpec {
        id: "groq",
        name: "Groq",
        category: "popular",
        badge: "Groq",
        api_base: "https://api.groq.com/openai/v1",
        default_model: "llama-3.3-70b-versatile",
        requires_key: false,
        key_placeholder: "gsk_...",
    },
    ProviderPresetSpec {
        id: "mistral",
        name: "Mistral AI",
        category: "popular",
        badge: "Mistral",
        api_base: "https://api.mistral.ai/v1",
        default_model: "mistral-large-latest",
        requires_key: false,
        key_placeholder: "API key...",
    },
    ProviderPresetSpec {
        id: "xai",
        name: "xAI (Grok)",
        category: "popular",
        badge: "xAI",
        api_base: "https://api.x.ai/v1",
        default_model: "grok-3",
        requires_key: false,
        key_placeholder: "xai-...",
    },
    ProviderPresetSpec {
        id: "nvidia",
        name: "NVIDIA NIM",
        category: "popular",
        badge: "Nvidia",
        api_base: "https://integrate.api.nvidia.com/v1",
        default_model: "nvidia/nemotron-3-nano-omni-30b-a3b-reasoning",
        requires_key: false,
        key_placeholder: "nvapi-...",
    },
    ProviderPresetSpec {
        id: "together",
        name: "Together AI",
        category: "popular",
        badge: "Together",
        api_base: "https://api.together.xyz/v1",
        default_model: "meta-llama/Llama-3.3-70B-Instruct-Turbo",
        requires_key: false,
        key_placeholder: "API key...",
    },
    ProviderPresetSpec {
        id: "fireworks",
        name: "Fireworks AI",
        category: "popular",
        badge: "Fireworks",
        api_base: "https://api.fireworks.ai/inference/v1",
        default_model: "accounts/fireworks/models/deepseek-v3",
        requires_key: false,
        key_placeholder: "fw_...",
    },
    ProviderPresetSpec {
        id: "github-copilot",
        name: "GitHub Models",
        category: "popular",
        badge: "GitHub",
        api_base: "https://models.inference.ai.azure.com",
        default_model: "gpt-4o",
        requires_key: false,
        key_placeholder: "ghp_...",
    },
    ProviderPresetSpec {
        id: "ollama",
        name: "Ollama (Local)",
        category: "local",
        badge: "Local",
        api_base: "http://localhost:11434/v1",
        default_model: "qwen2.5-coder:14b",
        requires_key: false,
        key_placeholder: "Optional for local Ollama",
    },
    ProviderPresetSpec {
        id: "lm-studio",
        name: "LM Studio (Local)",
        category: "local",
        badge: "Local",
        api_base: "http://localhost:1234/v1",
        default_model: "local-model",
        requires_key: false,
        key_placeholder: "Optional for LM Studio",
    },
    ProviderPresetSpec {
        id: "llama-cpp",
        name: "llama.cpp (Local)",
        category: "local",
        badge: "Local",
        api_base: "http://localhost:8080/v1",
        default_model: "default",
        requires_key: false,
        key_placeholder: "Optional for llama.cpp server",
    },
    ProviderPresetSpec {
        id: "vllm",
        name: "vLLM / SGLang (Local)",
        category: "local",
        badge: "Local",
        api_base: "http://localhost:8000/v1",
        default_model: "default",
        requires_key: false,
        key_placeholder: "Optional for local server",
    },
    ProviderPresetSpec {
        id: "custom-openai",
        name: "Custom OpenAI Compatible",
        category: "custom",
        badge: "Custom",
        api_base: "https://api.example.com/v1",
        default_model: "",
        requires_key: false,
        key_placeholder: "sk-... (optional — blank sends no Authorization header)",
    },
];

/// Right inspector drawer tabs shared between Web and WGPU.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InspectorTab {
    Swarm,
    Files,
    Tools,
    /// Per-turn prefill / decode ledger. The web has had this surface for
    /// several waves; the native stored the same numbers for its top-nav pill
    /// and never put them anywhere an operator could read them per turn.
    Stats,
}

impl InspectorTab {
    pub fn label(self) -> &'static str {
        match self {
            Self::Swarm => "Swarm",
            Self::Files => "Files",
            Self::Tools => "Tools",
            Self::Stats => "Stats",
        }
    }
}

/// Modal / overlay states portable across frontends.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OverlayKind {
    None,
    CommandPalette,
    Settings,
    Providers,
    Automations,
    ModelPicker,
    Skills,
    /// Renaming a conversation: one text field and two buttons. Reuses the
    /// existing modal machinery (scrim, backdrop click, Escape, key swallow).
    RenameSession,
    /// Confirming a deletion. Deletion is unrecoverable in this codebase, so
    /// every exit that is not the confirm button must cancel.
    ConfirmDeleteSession,
    /// Choosing a theme. The web console has a full per-part editor; the native
    /// window lists the shipped palettes and applies one, which is the part of
    /// the choice that changes how the window looks.
    ThemePicker,
    /// What the current context is made of: the composition breakdown the web
    /// ring opens. The native pill used to open Settings instead, which is a
    /// control that answers a different question than the one it was asked.
    ContextBreakdown,
}

/// Typography role used by cross-surface renderers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FontKind {
    Sans,
    Mono,
}

/// Lightweight parsed Markdown block for clean zero-DOM streaming rendering.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MarkdownBlock {
    Heading { level: u8, text: String },
    Bullet { text: String },
    CodeBlock { lang: String, lines: Vec<String> },
    Paragraph { text: String },
    Rule,
}

/// Strip common inline markdown punctuation (`**bold**`, `__text__`) while preserving
/// inline `` `code` `` delimiters concisely for plain/styled renderers.
pub fn clean_inline_markdown(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let chars: Vec<char> = s.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if i + 1 < chars.len()
            && ((chars[i] == '*' && chars[i + 1] == '*')
                || (chars[i] == '_' && chars[i + 1] == '_'))
        {
            i += 2;
            continue;
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

/// Parse streaming Markdown text into compact, render-ready blocks (`Heading`,
/// `CodeBlock`, `Bullet`, `Rule`, `Paragraph`). Handles unclosed trailing fences
/// gracefully during live token streaming.
pub fn parse_markdown_blocks(input: &str) -> Vec<MarkdownBlock> {
    let normalized = input.replace("\r\n", "\n");
    let mut blocks: Vec<MarkdownBlock> = Vec::new();
    let mut para_buf: Vec<String> = Vec::new();
    let mut in_code = false;
    // The opening fence's backtick run. A close must be at least this long,
    // so an agent writing a markdown sample inside a code block does not end
    // it at the inner fence.
    let mut fence_len = 0usize;
    let mut code_lang = String::new();
    let mut code_lines: Vec<String> = Vec::new();

    let flush_para = |buf: &mut Vec<String>, out: &mut Vec<MarkdownBlock>| {
        if !buf.is_empty() {
            out.push(MarkdownBlock::Paragraph {
                text: clean_inline_markdown(&buf.join(" ")),
            });
            buf.clear();
        }
    };

    for raw_line in normalized.lines() {
        let trimmed = raw_line.trim();
        let ticks = trimmed.chars().take_while(|c| *c == '`').count();
        if ticks >= 3 {
            // Backticks are one byte each, so `ticks` is also a byte index.
            let info = trimmed[ticks..].trim();
            if in_code {
                // CommonMark's close: at least as long as the opening run and
                // nothing after it. ```` inside a ``` block is content, and a
                // "```rust" line is content too - the old any-fence toggles
                // split a nested sample into three empty blocks.
                if ticks >= fence_len && info.is_empty() {
                    blocks.push(MarkdownBlock::CodeBlock {
                        lang: std::mem::take(&mut code_lang),
                        lines: std::mem::take(&mut code_lines),
                    });
                    in_code = false;
                    fence_len = 0;
                } else {
                    code_lines.push(raw_line.to_string());
                }
            } else {
                flush_para(&mut para_buf, &mut blocks);
                in_code = true;
                fence_len = ticks;
                code_lang = info.to_string();
                code_lines.clear();
            }
            continue;
        }

        if in_code {
            code_lines.push(raw_line.to_string());
            continue;
        }

        if trimmed.is_empty() {
            flush_para(&mut para_buf, &mut blocks);
            continue;
        }

        if trimmed == "---" || trimmed == "***" || trimmed == "___" {
            flush_para(&mut para_buf, &mut blocks);
            blocks.push(MarkdownBlock::Rule);
            continue;
        }

        if let Some(rest) = trimmed.strip_prefix("### ") {
            flush_para(&mut para_buf, &mut blocks);
            blocks.push(MarkdownBlock::Heading {
                level: 3,
                text: clean_inline_markdown(rest.trim()),
            });
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("## ") {
            flush_para(&mut para_buf, &mut blocks);
            blocks.push(MarkdownBlock::Heading {
                level: 2,
                text: clean_inline_markdown(rest.trim()),
            });
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("# ") {
            flush_para(&mut para_buf, &mut blocks);
            blocks.push(MarkdownBlock::Heading {
                level: 1,
                text: clean_inline_markdown(rest.trim()),
            });
            continue;
        }

        if let Some(rest) = trimmed
            .strip_prefix("- ")
            .or_else(|| trimmed.strip_prefix("* "))
            .or_else(|| trimmed.strip_prefix("• "))
        {
            flush_para(&mut para_buf, &mut blocks);
            blocks.push(MarkdownBlock::Bullet {
                text: clean_inline_markdown(rest.trim()),
            });
            continue;
        }

        para_buf.push(trimmed.to_string());
    }

    if in_code {
        blocks.push(MarkdownBlock::CodeBlock {
            lang: code_lang,
            lines: code_lines,
        });
    }
    flush_para(&mut para_buf, &mut blocks);
    blocks
}

/// Serializable UI metadata bundle exposed on `/api/ui/tokens` and shared directly
/// with the WGPU desktop surface.
#[derive(Debug, Clone, Serialize)]
pub struct UiManifest {
    pub theme: ThemeTokens,
    /// The non-colour half of the same theme, so the native window reads the
    /// whole design from one endpoint instead of only the palette.
    pub design: ThemeDesign,
    pub layout: LayoutSpec,
    pub starter_prompts: Vec<StarterPromptSpec>,
    pub provider_catalog: Vec<ProviderPresetSpec>,
    /// The slash commands both surfaces advertise (src/state.rs's list).
    pub slash_options: Vec<SlashOptionSpec>,
    /// The engine's permission wait, so a label cannot say 120s while the
    /// engine waits for something else.
    pub permission_timeout_secs: u64,
}

impl UiManifest {
    /// Resolve the manifest against the live config.
    ///
    /// The theme follows the SAME resolution `get_index` does
    /// (normalize_theme -> custom_themes lookup -> builtin by name): a second
    /// path is how the page paint and the manifest disagree.
    pub fn for_config(cfg: &crate::config::HarnessConfig) -> Self {
        let theme_name = crate::config::normalize_theme(&cfg.theme, &cfg.custom_themes);
        let resolved = Theme::resolve(&theme_name, cfg.custom_themes.get(&theme_name));
        Self {
            theme: resolved.tokens,
            design: resolved.design,
            layout: LayoutSpec::WEB_PARITY,
            starter_prompts: STARTER_PROMPTS.to_vec(),
            provider_catalog: PROVIDER_CATALOG.to_vec(),
            slash_options: crate::state::BUILTIN_SLASH_OPTIONS.to_vec(),
            permission_timeout_secs: crate::engine::loop_runner::PERMISSION_TIMEOUT_SECS,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dark_theme_tokens_match_web_style_css_exactly() {
        let css = include_str!("web/static/style.css");
        let t = ThemeTokens::DARK;
        // Scoped to the DEFAULT block: a palette that only exists under
        // `[data-theme="dark"]` would leave a fresh page unstyled, and a
        // whole-file `contains` cannot tell the difference.
        let dark = css_block(css, ":root {");
        for (var, rgb) in [
            ("--bg-base", t.bg_base),
            ("--bg-sidebar", t.bg_sidebar),
            ("--bg-nav", t.bg_nav),
            ("--bg-card", t.bg_card),
            ("--bg-card-hover", t.bg_card_hover),
            ("--bg-input", t.bg_input),
            ("--bg-elevated", t.bg_elevated),
            ("--bg-inspector", t.bg_inspector),
            ("--text-primary", t.text_primary),
            ("--text-secondary", t.text_secondary),
            ("--text-muted", t.text_muted),
            ("--text-dim", t.text_dim),
            ("--accent-blue", t.accent_blue),
            ("--accent-cyan", t.accent_cyan),
            ("--accent-purple", t.accent_purple),
            ("--accent-green", t.accent_green),
            ("--accent-amber", t.accent_amber),
            ("--accent-red", t.accent_red),
        ] {
            let needle = format!("{var}: {};", ThemeTokens::hex(rgb));
            assert!(
                dark.contains(&needle),
                "Web style.css drifted from ThemeTokens::DARK for `{needle}`"
            );
        }
        // The slice really is the whole block: the last accent sits ~6k
        // characters in, so an empty or truncated slice cannot pass above.
        assert!(dark.contains("--accent-red:"), "the :root slice is truncated");
        assert_border_matches(dark, &t);
    }

    /// The border fields carry alpha, so they cannot be pinned with the hex
    /// assertions above: `rgba_css` rounds to three decimals (17/255 emits
    /// "0.067" where the hand-written palette says 0.065), and a string compare
    /// would fail on a rounding difference rather than on a real drift. Channels
    /// must match exactly; alpha within one 1/255 step.
    fn assert_border_matches(block_css: &str, t: &crate::ui_infra::ThemeTokens) {
        for (var, rgba) in [
            ("--border-subtle", t.border_subtle),
            ("--border-card", t.border_card),
            ("--border-focus", t.border_focus),
            ("--border-hover", t.border_hover),
        ] {
            let needle = format!("{var}: rgba({}, {}, {}, ", rgba[0], rgba[1], rgba[2]);
            assert!(
                block_css.contains(&needle),
                "style.css drifted from ThemeTokens for {var}: \
                 expected a channel triple of ({}, {}, {})",
                rgba[0], rgba[1], rgba[2]
            );
            // And the alpha, parsed back out and compared numerically.
            let start = block_css.find(&needle).expect("the needle matched") + needle.len();
            let rest = &block_css[start..];
            let alpha: f32 = rest
                .split(|c| c == ')' || c == ';')
                .next()
                .expect("an alpha token")
                .trim()
                .parse()
                .expect("a numeric alpha");
            // Compared against the true ratio rather than `rgba_css`'s
            // three-decimal string, because the sheet writes alpha by hand at
            // two decimals: rounding first turns the light `--border-card` step
            // (22/255 emits "0.086" where the sheet says 0.09, a 0.0037 gap)
            // into 0.004, which sits exactly on the tolerance and fails on the
            // f32 epsilon alone. One 1/255 step is what the comment above
            // promises, and 0.0037 fits inside it.
            let want = rgba[3] as f32 / 255.0;
            assert!(
                (alpha - want).abs() <= 1.0 / 255.0,
                "style.css {var} alpha {alpha} disagrees with ThemeTokens' {want}"
            );
        }
    }

    /// The light theme has the same parity guarantee.
    ///
    /// This is the reason `ThemeTokens` is a struct of named colours: the second
    /// theme is a second constant pinned to a second CSS block, and the two are
    /// checked the same way. Without this test the light palette in Rust would
    /// be free to drift from the one in `style.css`, and the native window would
    /// paint a different "light" than the browser does.
    ///
    /// The scoping is asserted too. `:root[data-theme="light"]` must not be able
    /// to leak into the dark branch, or the default palette would depend on
    /// document structure rather than on the attribute.
    #[test]
    fn light_theme_tokens_match_web_style_css_and_cannot_leak() {
        let css = include_str!("web/static/style.css");
        let t = ThemeTokens::LIGHT;
        // The light block, SLICED to its closing brace. Asserting over
        // "everything after the block opens" is what let the first version of
        // this conversion hide a real bug: the light declarations were appended
        // AFTER the closing brace, where CSS ignores a bare declaration
        // entirely, so light mode silently kept the dark values while every
        // assertion here passed. A block is between its braces, not after them.
        let light_block = css_block(css, ":root[data-theme=\"light\"] {");
        // The DEFAULT block, also sliced whole: the old leak check read only
        // the first 200 characters after `:root {`, which is 3% of a 6k block,
        // so a light value leaking in anywhere past the first two variables
        // was invisible.
        let dark_block = css_block(css, ":root {");
        for (var, rgb) in [
            ("--bg-base", t.bg_base),
            ("--bg-sidebar", t.bg_sidebar),
            ("--bg-nav", t.bg_nav),
            ("--bg-card", t.bg_card),
            ("--bg-card-hover", t.bg_card_hover),
            ("--bg-input", t.bg_input),
            ("--bg-elevated", t.bg_elevated),
            ("--bg-inspector", t.bg_inspector),
            ("--text-primary", t.text_primary),
            ("--text-secondary", t.text_secondary),
            ("--text-muted", t.text_muted),
            ("--text-dim", t.text_dim),
            ("--accent-blue", t.accent_blue),
            ("--accent-cyan", t.accent_cyan),
            ("--accent-purple", t.accent_purple),
            ("--accent-green", t.accent_green),
            ("--accent-amber", t.accent_amber),
            ("--accent-red", t.accent_red),
            ("--text-dark", t.text_dark),
        ] {
            let needle = format!("{var}: {};", ThemeTokens::hex(rgb));
            assert!(
                light_block.contains(&needle),
                "Web style.css drifted from ThemeTokens::LIGHT for `{needle}`"
            );
            // And it must NOT be in the default `:root` block, or the light
            // palette would be the dark one.
            assert!(
                !dark_block.contains(&needle),
                "light value {needle} leaked into the default palette"
            );
        }
        // The dark block is the whole block, not a prefix: its last accent is
        // far past where the old guard stopped looking.
        assert!(dark_block.contains("--accent-red:"), "the :root slice is truncated");
        assert_border_matches(light_block, &t);

        // The dark `--text-dark` (ink on an accent fill) stays in the default
        // block, and the light one overrides it - they must differ, or the
        // assertion above is vacuous.
        let dark_needle = format!("--text-dark: {};", ThemeTokens::hex(ThemeTokens::DARK.text_dark));
        assert!(dark_block.contains(&dark_needle), "the dark text-dark is missing");
        assert_ne!(ThemeTokens::DARK.text_dark, ThemeTokens::LIGHT.text_dark);

        // The mechanism the JS uses: `data-theme` on the DOCUMENT ELEMENT.
        assert!(
            css.contains(":root[data-theme=\"light\"]"),
            "the theme switch relies on :root[data-theme=...]"
        );
    }

    /// An unknown theme name answers dark, on both surfaces.
    ///
    /// Re-theming an operator without being asked is not a neutral act, so a
    /// typo must fall back to what they already had rather than to a guess.
    /// No custom-property declaration may live outside a ruleset.
    ///
    /// A bare `--foo: #fff;` between rules is IGNORED by CSS, so a conversion
    /// that puts one there produces a variable that reads perfectly wired up
    /// and silently never applies. That is exactly what happened here once: the
    /// light block's own declarations were appended after its closing brace, and
    /// light mode kept the dark values while the value test - which checked
    /// "after the block opens" - passed. This is the structural half of that
    /// pair: brace balance, per block, for every block in the file.
    #[test]
    fn no_custom_property_is_declared_outside_a_ruleset() {
        let css = include_str!("web/static/style.css");
        let mut depth: i32 = 0;
        let mut in_block_comment = false;
        for (ln, raw) in css.lines().enumerate() {
            let line = raw.trim();
            // Track comments so commented-out markup is not counted.
            if in_block_comment {
                if line.contains("*/") {
                    in_block_comment = false;
                }
                continue;
            }
            if line.starts_with("/*") && !line.contains("*/") {
                in_block_comment = true;
                continue;
            }
            if line.starts_with("/*") {
                continue;
            }
            assert!(
                !line.starts_with("--") || depth > 0,
                "style.css line {} declares a custom property outside any ruleset: {line}",
                ln + 1
            );
            depth += line.matches('{').count() as i32;
            depth -= line.matches('}').count() as i32;
            assert!(depth >= 0, "style.css line {} closes a block that never opened", ln + 1);
        }
        assert_eq!(depth, 0, "style.css ends with {} unclosed blocks", depth);
    }

    #[test]
    fn an_unknown_theme_name_answers_dark() {
        assert_eq!(ThemeTokens::by_name("light"), ThemeTokens::LIGHT);
        assert_eq!(ThemeTokens::by_name("Light"), ThemeTokens::LIGHT);
        assert_eq!(ThemeTokens::by_name("day"), ThemeTokens::LIGHT);
        assert_eq!(ThemeTokens::by_name("dark"), ThemeTokens::DARK);
        assert_eq!(ThemeTokens::by_name(""), ThemeTokens::DARK);
        assert_eq!(ThemeTokens::by_name("midnight"), ThemeTokens::DARK);
        assert_eq!(ThemeTokens::by_name("neon"), ThemeTokens::DARK);
        // Every shipped palette resolves through the one rule, and its slug
        // resolves back to it - the two-theme version of this test passed
        // while `by_name("sepia")` answered DARK.
        for (slug, _label, tokens) in BUILTIN_THEMES {
            assert_eq!(ThemeTokens::by_name(slug), tokens, "by_name misses {slug}");
            assert_eq!(tokens.name(), slug, "name() of {slug} is not its slug");
        }
        // Round-tripping through the name is stable.
        assert_eq!(ThemeTokens::DARK.toggled(), ThemeTokens::LIGHT);
        assert_eq!(ThemeTokens::LIGHT.toggled(), ThemeTokens::DARK);
        assert_eq!(ThemeTokens::by_name(ThemeTokens::LIGHT.name()), ThemeTokens::LIGHT);
        assert_eq!(ThemeTokens::by_name(ThemeTokens::DARK.name()), ThemeTokens::DARK);
    }

    /// `LayoutSpec` says it matches style.css, but nothing pinned it, and the
    /// inspector width and top-nav height had already drifted (336 vs 420px,
    /// 48 vs 46px) - the native window framed a different layout than the
    /// browser it is meant to mirror. Each field is read back out of the rule
    /// it came from, so the next drift fails here instead of shipping.
    #[test]
    fn layout_spec_matches_the_stylesheet() {
        let css = include_str!("web/static/style.css");
        fn px(block: &str, prop: &str) -> f32 {
            let at = block
                .find(&format!("{prop}:"))
                .unwrap_or_else(|| panic!("no {prop} in the block"));
            let value = block[at + prop.len() + 1..].trim_start();
            let value = value.split(';').next().unwrap_or(value).trim();
            value
                .strip_suffix("px")
                .unwrap_or_else(|| panic!("{prop} is not a px length: {value}"))
                .parse()
                .unwrap_or_else(|_| panic!("{prop} is not a number: {value}"))
        }
        let l = LayoutSpec::WEB_PARITY;
        // The sidebar width is a dragged variable now; its tier fallback is
        // the value the native window must still mirror.
        let sidebar_block = css_block(css, ".sidebar {");
        let sidebar_fallback_at = sidebar_block
            .find("var(--sidebar-width, ")
            .expect("the sidebar width lost its tier fallback");
        let sidebar_fallback = &sidebar_block[sidebar_fallback_at + "var(--sidebar-width, ".len()..];
        let sidebar_fallback: f32 = sidebar_fallback[..sidebar_fallback.find("px").expect("no px")].parse().expect("the sidebar fallback is a number");
        assert_eq!(sidebar_fallback, l.sidebar_w);
        assert_eq!(px(css_block(css, ".inspector-pane {"), "width"), l.inspector_w);
        assert_eq!(px(css_block(css, ".top-nav {"), "height"), l.top_nav_h);
        assert_eq!(px(css_block(css, ".stream-content {"), "max-width"), l.stream_max_w);
        assert_eq!(
            px(css_block(css, ".prompt-dock-container {"), "max-width"),
            l.composer_max_w
        );
        // The radius rungs are the design default's, not a second scale.
        assert_eq!(
            [l.radius_sm, l.radius_md, l.radius_lg, l.radius_xl],
            ThemeDesign::default().radius.rungs().map(|n| n as f32)
        );
    }

    #[test]
    fn markdown_block_parser_handles_streaming_and_fenced_code() {
        let md = "## Summary\n\n- Fixed **root** cause\n```rust\nlet x = 1;\n```\n\nDone.";
        let blocks = parse_markdown_blocks(md);
        assert_eq!(blocks.len(), 4);
        assert!(matches!(blocks[0], MarkdownBlock::Heading { level: 2, ref text } if text == "Summary"));
        assert!(matches!(blocks[1], MarkdownBlock::Bullet { ref text } if text == "Fixed root cause"));
        assert!(matches!(blocks[2], MarkdownBlock::CodeBlock { ref lang, ref lines } if lang == "rust" && lines == &["let x = 1;"]));
        assert!(matches!(blocks[3], MarkdownBlock::Paragraph { ref text } if text == "Done."));
    }

    /// A fence is a RUN of backticks, not a toggle on any line that starts
    /// with three: an agent writing a markdown sample nests a shorter fence
    /// inside a longer one, and a toggle ends the block at the first inner
    /// line and loses the rest. Streaming is the same document, so an
    /// unclosed trailing fence must still yield its block.
    #[test]
    fn markdown_block_parser_keeps_nested_fences_and_streaming_partials() {
        let blocks = parse_markdown_blocks("````markdown\n```rust\nlet x = 1;\n```\n````");
        assert_eq!(
            blocks,
            vec![MarkdownBlock::CodeBlock {
                lang: "markdown".into(),
                lines: vec!["```rust".into(), "let x = 1;".into(), "```".into()],
            }]
        );

        // A fence line carrying an info string is content, not a close.
        assert_eq!(
            parse_markdown_blocks("```\n```rust\nstill code\n```"),
            vec![MarkdownBlock::CodeBlock {
                lang: String::new(),
                lines: vec!["```rust".into(), "still code".into()],
            }]
        );

        // Mid-stream: the closing fence has not arrived yet, and the block is
        // emitted rather than dropped.
        assert_eq!(
            parse_markdown_blocks("```rust\nlet x = 1;"),
            vec![MarkdownBlock::CodeBlock {
                lang: "rust".into(),
                lines: vec!["let x = 1;".into()],
            }]
        );
        // A half-received fence is prose; it must not open an empty block.
        assert_eq!(
            parse_markdown_blocks("``"),
            vec![MarkdownBlock::Paragraph { text: "``".into() }]
        );

        // CRLF mid-stream parses as the same document as LF.
        assert_eq!(
            parse_markdown_blocks("a\r\n\r\n- b\r\n"),
            parse_markdown_blocks("a\n\n- b\n")
        );
    }

    /// WCAG relative-luminance contrast, for the floor tests below. Implemented
    /// here rather than pulled from a crate so the assertion is auditable.
    fn contrast(a: [u8; 3], b: [u8; 3]) -> f64 {
        fn lum(c: [u8; 3]) -> f64 {
            let f = |v: u8| {
                let c = v as f64 / 255.0;
                if c <= 0.03928 {
                    c / 12.92
                } else {
                    ((c + 0.055) / 1.055).powf(2.4)
                }
            };
            0.2126 * f(c[0]) + 0.7152 * f(c[1]) + 0.0722 * f(c[2])
        }
        let (hi, lo) = {
            let (a, b) = (lum(a), lum(b));
            if a > b { (a, b) } else { (b, a) }
        };
        (hi + 0.05) / (lo + 0.05)
    }

    fn bg_pairs(t: &ThemeTokens) -> [(&'static str, Rgb); 8] {
        [
            ("bg_base", t.bg_base),
            ("bg_sidebar", t.bg_sidebar),
            ("bg_nav", t.bg_nav),
            ("bg_card", t.bg_card),
            ("bg_card_hover", t.bg_card_hover),
            ("bg_input", t.bg_input),
            ("bg_elevated", t.bg_elevated),
            ("bg_inspector", t.bg_inspector),
        ]
    }

    /// The colour a surface actually shows.
    ///
    /// Under `glass` a surface is a translucent pane over the base, so the
    /// nominal token is never what the operator sees. Contrast is measured
    /// against this composite - the worst reading is included because every
    /// pane is walked, and the base under it is the darkest/densest backdrop
    /// the ink can land on. Flat and gradient themes paint opaque and are
    /// returned unchanged.
    fn effective_bg(t: &ThemeTokens, d: &ThemeDesign, field: &str, flat: Rgb) -> Rgb {
        let alpha = d.surface_style.surface_alpha(field);
        if alpha >= 255 {
            return flat;
        }
        let a = f64::from(alpha) / 255.0;
        let over = |fg: u8, bg: u8| (f64::from(fg) * a + f64::from(bg) * (1.0 - a)).round() as u8;
        [
            over(flat[0], t.bg_base[0]),
            over(flat[1], t.bg_base[1]),
            over(flat[2], t.bg_base[2]),
        ]
    }

    /// Every builtin theme must clear the same contrast floors, or shipping it
    /// is shipping a theme nobody can read. These are the numbers the design
    /// review measured by hand; here they are enforced, so a future palette
    /// edit cannot drift a theme out of readable territory silently.
    ///
    /// Glass is measured on its composite, not its nominal colour: a pane that
    /// reads 7:1 as a solid can fall under 4.5:1 once the base shows through.
    #[test]
    fn every_builtin_theme_meets_its_contrast_floors() {
        for (slug, _label, tokens) in BUILTIN_THEMES {
            let design = builtin_design(slug);
            for (name, bg) in bg_pairs(&tokens) {
                let bg = effective_bg(&tokens, &design, name, bg);
                let ratio = |text: Rgb| contrast(text, bg);
                assert!(
                    ratio(tokens.text_primary) >= 4.5,
                    "{slug}: text_primary on {name} is {:.2}:1",
                    ratio(tokens.text_primary)
                );
                assert!(
                    ratio(tokens.text_secondary) >= 4.5,
                    "{slug}: text_secondary on {name} is {:.2}:1",
                    ratio(tokens.text_secondary)
                );
                assert!(
                    ratio(tokens.text_muted) >= 4.5,
                    "{slug}: text_muted on {name} is {:.2}:1",
                    ratio(tokens.text_muted)
                );
                assert!(
                    ratio(tokens.text_dim) >= 3.0,
                    "{slug}: text_dim on {name} is {:.2}:1",
                    ratio(tokens.text_dim)
                );
            }
            for accent in [
                tokens.accent_blue,
                tokens.accent_cyan,
                tokens.accent_purple,
                tokens.accent_green,
                tokens.accent_amber,
                tokens.accent_red,
            ] {
                assert!(
                    contrast(accent, tokens.bg_base) >= 3.0,
                    "{slug}: an accent is under 3.0:1 on bg_base"
                );
                assert!(
                    contrast(tokens.text_dark, accent) >= 4.5,
                    "{slug}: text_dark is under 4.5:1 on an accent fill"
                );
            }
        }

        // `--ink-white` is the strongest SURFACE ink, and it lives only in the
        // stylesheet. In the light block it must resolve to the body ink, not
        // to a literal white: white on white is how every heading, input and
        // palette query became unreadable, and a contrast floor on the token
        // itself is the only check that sees it.
        let css = include_str!("web/static/style.css");
        assert!(
            css.contains("--ink-white: #ffffff;"),
            "the dark surface ink is the strongest ink, #ffffff"
        );
        let light = css_block(css, ":root[data-theme=\"light\"] {");
        let ink = light
            .split("--ink-white:")
            .nth(1)
            .and_then(|rest| rest.split(';').next())
            .map(str::trim)
            .expect("the light block declares --ink-white");
        let ink = match ink {
            "var(--text-primary)" => ThemeTokens::LIGHT.text_primary,
            hex => {
                let hex = hex
                    .strip_prefix('#')
                    .unwrap_or_else(|| panic!("--ink-white is neither a token nor a hex: {hex}"));
                let channel = |i: usize| {
                    u8::from_str_radix(&hex[i..i + 2], 16).expect("a hex channel")
                };
                [channel(0), channel(2), channel(4)]
            }
        };
        for (name, bg) in bg_pairs(&ThemeTokens::LIGHT) {
            let r = contrast(ink, bg);
            assert!(
                r >= 4.5,
                "light: --ink-white is {r:.2}:1 on {name} - surface ink must read on its surface"
            );
        }

        // `--ink-on-accent` is the other half of that pair: the ink painted ON
        // an accent fill (primary buttons, the stop circle, a checked switch's
        // thumb). It was a literal `#ffffff` for every theme, which is
        // 2.15:1 on the dark theme's amber and 3.68:1 on its blue - under the
        // 4.5:1 floor the loop above already pins `text_dark` to. The token
        // lives only in the stylesheet, so read it there and walk the same
        // every theme: every accent fill it can land on must clear 4.5:1.
        // A plain fn rather than a closure: the returned borrow is the block's,
        // and a closure would have to spell that lifetime out.
        fn declared(block: &str) -> &str {
            block
                .split("--ink-on-accent:")
                .nth(1)
                .and_then(|rest| rest.split(';').next())
                .map(str::trim)
                .expect("a :root block declares --ink-on-accent")
        }
        // An alias resolves per theme - `--text-dark` is near-black on dark and
        // white on light, and the five themes in between get theirs from the
        // server-injected canonical tokens - so one declaration covers all
        // theme. A literal hex would be one value for all of them, which is the
        // shape that failed, so it is measured rather than trusted.
        let resolve = |decl: &str, tokens: &ThemeTokens| -> Rgb {
            match decl {
                "var(--text-dark)" => tokens.text_dark,
                hex => {
                    let hex = hex
                        .strip_prefix('#')
                        .unwrap_or_else(|| panic!("--ink-on-accent is neither a token nor a hex: {hex}"));
                    let channel = |i: usize| {
                        u8::from_str_radix(&hex[i..i + 2], 16).expect("a hex channel")
                    };
                    [channel(0), channel(2), channel(4)]
                }
            }
        };
        let dark_block = css_block(css, ":root {");
        let decl = declared(dark_block);
        for (slug, _label, tokens) in BUILTIN_THEMES {
            let ink = resolve(decl, &tokens);
            for accent in [
                tokens.accent_blue,
                tokens.accent_cyan,
                tokens.accent_purple,
                tokens.accent_green,
                tokens.accent_amber,
                tokens.accent_red,
            ] {
                let r = contrast(ink, accent);
                assert!(
                    r >= 4.5,
                    "{slug}: --ink-on-accent is {r:.2}:1 on an accent fill - ink ON a fill must read on the fill"
                );
            }
        }
    }

    /// Hue separation and border visibility, the two properties an independent
    /// audit found drifting in the five new themes.
    ///
    /// Contrast alone cannot catch either: two accents can both clear 4.5:1 and
    /// still be nearly the same colour (SEPIA's amber and red were 24.8 degrees
    /// apart, which reads as one hue in a status dot), and a border can be
    /// "subtle" past the point of being invisible when it is composited over
    /// its own surface. Both floors here are measured from the token values.
    #[test]
    fn builtin_themes_keep_accents_apart_and_borders_visible() {
        // HSL hue in degrees, from an sRGB triple.
        let hue_deg = |c: Rgb| -> f32 {
            let (r, g, b) = (c[0] as f32 / 255.0, c[1] as f32 / 255.0, c[2] as f32 / 255.0);
            let max = r.max(g).max(b);
            let min = r.min(g).min(b);
            let d = max - min;
            if d <= 0.0 {
                return 0.0;
            }
            let h = if max == r {
                ((g - b) / d) % 6.0
            } else if max == g {
                (b - r) / d + 2.0
            } else {
                (r - g) / d + 4.0
            };
            (h * 60.0).rem_euclid(360.0)
        };
        let gap = |a: Rgb, b: Rgb| -> f32 {
            let (x, y) = (hue_deg(a), hue_deg(b));
            let d = (x - y).abs();
            d.min(360.0 - d)
        };
        let composite = |fg: Rgba, bg: Rgb| -> Rgb {
            let a = fg[3] as f32 / 255.0;
            [
                (fg[0] as f32 * a + bg[0] as f32 * (1.0 - a)).round() as u8,
                (fg[1] as f32 * a + bg[1] as f32 * (1.0 - a)).round() as u8,
                (fg[2] as f32 * a + bg[2] as f32 * (1.0 - a)).round() as u8,
            ]
        };

        let accents = |t: &ThemeTokens| -> [Rgb; 6] {
            [
                t.accent_blue,
                t.accent_cyan,
                t.accent_purple,
                t.accent_green,
                t.accent_amber,
                t.accent_red,
            ]
        };

        for (slug, _label, tokens) in BUILTIN_THEMES {
            let six = accents(&tokens);
            for i in 0..six.len() {
                for j in (i + 1)..six.len() {
                    let g = gap(six[i], six[j]);
                    // 25 degrees is the floor every shipped theme keeps; the
                    // five new ones sit at 30+ (measured in an independent
                    // audit), and DARK/LIGHT were already there.
                    assert!(
                        g >= 25.0,
                        "{slug}: accents {i} and {j} are {g:.1} degrees apart - one hue past the floor"
                    );
                }
            }
            for (field, bg) in [
                ("bg_base", tokens.bg_base),
                ("bg_card", tokens.bg_card),
                ("bg_elevated", tokens.bg_elevated),
            ] {
                for (bname, border) in [
                    ("border_subtle", tokens.border_subtle),
                    ("border_card", tokens.border_card),
                ] {
                    let painted = composite(border, bg);
                    let r = contrast(painted, bg);
                    // 1.10 is the "a border exists here" floor: SOLAR and
                    // FOREST's subtle borders were 1.19-1.20 before their
                    // alphas were lifted; invisible borders are a theme bug
                    // nobody sees until they cannot find the edge of a panel.
                    assert!(
                        r >= 1.10,
                        "{slug}: {bname} over {field} composites to {r:.3}:1 - the border is invisible"
                    );
                }
            }
        }
    }

    #[test]
    fn the_builtin_catalog_is_unique_labelled_and_resolvable() {
        let mut seen = std::collections::HashSet::new();
        for (slug, label, _) in BUILTIN_THEMES {
            assert!(seen.insert(slug), "duplicate slug {slug}");
            assert!(!label.trim().is_empty(), "{slug} has an empty label");
            let resolved = Theme::by_name(slug);
            assert_eq!(resolved.slug, slug, "round-trip through by_name");
        }
        assert_eq!(BUILTIN_THEMES.len(), 12);
        // The aliases the old config accepted still hold.
        assert_eq!(Theme::by_name("day").slug, "light");
        assert_eq!(Theme::by_name("Midnight").slug, "dark");
        assert_eq!(Theme::by_name("neon").slug, "dark");
        assert_eq!(Theme::by_name("").slug, "dark");
    }

    #[test]
    fn a_theme_json_round_trips() {
        let json = r##"{
            "label": "Roundtrip",
            "bg_base": "#090a0e",
            "bg_sidebar": "#0d0e13",
            "bg_nav": "#0b0c11",
            "bg_card": "#12131a",
            "bg_card_hover": "#171923",
            "bg_input": "#13141c",
            "bg_elevated": "#191b25",
            "bg_inspector": "#0d0e14",
            "border_subtle": "rgba(255, 255, 255, 0.065)",
            "border_card": "rgba(255, 255, 255, 0.095)",
            "border_focus": "rgba(96, 165, 250, 0.45)",
            "border_hover": "rgba(255, 255, 255, 0.16)",
            "text_primary": "#eceef2",
            "text_secondary": "#a1a6b4",
            "text_muted": "#9aa0b0",
            "text_dim": "#7c8290",
            "text_dark": "#090a0e",
            "accent_blue": "#3b82f6",
            "accent_cyan": "#06b6d4",
            "accent_purple": "#8b5cf6",
            "accent_green": "#10b981",
            "accent_amber": "#f59e0b",
            "accent_red": "#ef4444",
            "bg_base_gradient": { "from": "#090a0e", "to": "#1a1b26", "angle_deg": 180 }
        }"##;
        let back = Theme::from_json("roundtrip", json).expect("a valid theme parses");
        assert_eq!(back.label, "Roundtrip");
        assert_eq!(back.slug, "roundtrip");
        assert_eq!(back.tokens.bg_base, [0x09, 0x0a, 0x0e]);
        assert_eq!(back.gradients.len(), 1);
        let json2 = back.to_json();
        let again = Theme::from_json("roundtrip", &json2).expect("the written JSON parses");
        assert_eq!(again, back);
    }

    #[test]
    fn a_broken_theme_json_says_which_field() {
        // Missing a field.
        let err = Theme::from_json("t", r##"{"bg_base": "#000000"}"##).unwrap_err();
        assert!(err.contains("missing field"), "{err}");
        // Unknown key - a typo must not be silently ignored.
        let full = String::from(
            r##"{
            "bg_base": "#090a0e", "bg_sidebar": "#0d0e13", "bg_nav": "#0b0c11",
            "bg_card": "#12131a", "bg_card_hover": "#171923", "bg_input": "#13141c",
            "bg_elevated": "#191b25", "bg_inspector": "#0d0e14",
            "border_subtle": "rgba(255, 255, 255, 0.065)", "border_card": "rgba(255, 255, 255, 0.095)",
            "border_focus": "rgba(96, 165, 250, 0.45)", "border_hover": "rgba(255, 255, 255, 0.16)",
            "text_primary": "#eceef2", "text_secondary": "#a1a6b4", "text_muted": "#9aa0b0",
            "text_dim": "#7c8290", "text_dark": "#090a0e",
            "accent_blue": "#3b82f6", "accent_cyan": "#06b6d4", "accent_purple": "#8b5cf6",
            "accent_green": "#10b981", "accent_amber": "#f59e0b", "accent_red": "#ef4444"
        }"##,
        );
        let pos = full.rfind('}').expect("the test JSON has a closing brace");
        let with_unknown = format!("{}, \"colr\": \"#ffffff\"}}", &full[..pos]);
        let err = Theme::from_json("t", &with_unknown).unwrap_err();
        assert!(err.contains("colr"), "{err}");
        // A bad hex in a named field must name the field.
        let bad = full.replacen("#3b82f6", "#zz82f6", 1);
        let err = Theme::from_json("t", &bad).unwrap_err();
        assert!(err.contains("accent_blue"), "{err}");
        // A malformed rgba alpha.
        let bad = full.replacen("0.065", "nope", 1);
        let err = Theme::from_json("t", &bad).unwrap_err();
        assert!(err.contains("border_subtle"), "{err}");
        // A present field of the wrong type says so; it is not "missing".
        let wrong = full.replacen("\"#090a0e\"", "5", 1);
        let err = Theme::from_json("t", &wrong).unwrap_err();
        assert!(err.contains("bg_base") && !err.contains("missing"), "{err}");
    }

    /// A theme saved before the design system existed is 23 colours, a slug
    /// and a label. It must load as itself, with every design property at the
    /// default the dark theme paints - not as an error, and not as a theme
    /// that silently lost its shape.
    #[test]
    fn a_colours_only_theme_loads_with_the_default_design() {
        let mut old = Theme::builtin("dark", "Midnight", ThemeTokens::DARK).to_value();
        let obj = old.as_object_mut().expect("a theme exports as an object");
        for field in ThemeDesign::FIELDS {
            assert!(obj.remove(field).is_some(), "a fresh export carries {field}");
        }
        let back = Theme::from_json("old-export", &old.to_string())
            .expect("a 23-colour theme still loads");
        assert_eq!(back.design, ThemeDesign::default());

        // And a design that was chosen survives a full export -> import cycle.
        let mut styled = back.clone();
        styled.slug = "styled".to_string();
        styled.design = ThemeDesign {
            radius: RadiusStyle::Round,
            density: Density::Compact,
            font_family: FontFamily::Serif,
            shadow: ShadowStyle::Deep,
            border_weight: 2,
            surface_style: SurfaceStyle::Glass,
        };
        let again = Theme::from_json("styled", &styled.to_json()).expect("the export parses");
        assert_eq!(again, styled);
        assert_eq!(again.css_variables(), styled.css_variables());
    }

    /// A design value that is not one of the three answers is refused at the
    /// door, with the field named - the same contract the colour fields keep.
    #[test]
    fn a_malformed_design_field_names_itself() {
        let base = Theme::builtin("dark", "Midnight", ThemeTokens::DARK).to_value();
        for (key, value) in [
            ("radius", serde_json::json!("blob")),
            ("density", serde_json::json!("airy")),
            ("font_family", serde_json::json!("comic")),
            ("shadow", serde_json::json!("glow")),
            ("border_weight", serde_json::json!(3)),
            ("surface_style", serde_json::json!("frosted")),
        ] {
            let mut v = base.clone();
            v.as_object_mut().expect("an object").insert(key.to_string(), value);
            let err = Theme::from_json("t", &v.to_string()).unwrap_err();
            assert!(err.contains(key), "the error must name {key}: {err}");
        }
    }

    /// Every shipped theme resolves every design property to a value the
    /// stylesheet can consume - the non-colour half of "every builtin stays
    /// legible". A palette is not a design system if one of them has no
    /// shape, rhythm or voice.
    #[test]
    fn every_builtin_theme_resolves_every_design_property() {
        for (slug, label, tokens) in BUILTIN_THEMES {
            let vars: std::collections::HashMap<String, String> =
                Theme::builtin(slug, label, tokens).css_variables().into_iter().collect();
            for rung in ["--radius-sm", "--radius-md", "--radius-lg", "--radius-xl"] {
                let v = vars.get(rung).unwrap_or_else(|| panic!("{slug} has no {rung}"));
                let px = v.strip_suffix("px").and_then(|n| n.parse::<u16>().ok());
                assert!(px.is_some_and(|n| n > 0), "{slug}: {rung} is not a px length: {v}");
            }
            let density: f32 = vars["--density-scale"].parse().expect("a numeric density");
            assert!((0.5..2.0).contains(&density), "{slug}: density scale {density}");
            assert!(!vars["--font-body"].trim().is_empty(), "{slug}: no body font");
            for shadow in ["--shadow-1", "--shadow-2", "--shadow-3", "--shadow-4"] {
                assert!(!vars[shadow].trim().is_empty(), "{slug}: {shadow} is empty");
            }
            assert!(
                matches!(vars["--border-width"].as_str(), "1px" | "2px"),
                "{slug}: border width {}",
                vars["--border-width"]
            );
            let blur = vars
                .get("--surface-blur")
                .unwrap_or_else(|| panic!("{slug} has no --surface-blur"));
            assert!(blur.ends_with("px"), "{slug}: --surface-blur is not a length: {blur}");
            let saturate: f32 = vars["--surface-saturate"].parse().expect("a numeric saturate");
            assert!((1.0..=2.0).contains(&saturate), "{slug}: saturate {saturate}");
        }
    }

    /// The personality table is real: every builtin has a description, it is
    /// aligned with the palette table, and the five new themes each move at
    /// least two design properties off the default. That last half is what
    /// finally exercises `ThemeDesign`'s non-default variants - before this,
    /// every shipped theme was the default design and the enums were only
    /// tested by hand-built structs.
    #[test]
    fn every_builtin_has_a_personality_and_the_new_themes_move_the_design() {
        assert_eq!(
            BUILTIN_PERSONALITIES.len(),
            BUILTIN_THEMES.len(),
            "the personality table must cover the palette table"
        );
        for (i, ((slug, _label, _tokens), (pslug, desc, design))) in
            BUILTIN_THEMES.iter().zip(BUILTIN_PERSONALITIES).enumerate()
        {
            assert_eq!(*slug, pslug, "personality {i} is for the wrong theme");
            assert!(!desc.trim().is_empty(), "{slug} has no description");
            assert_eq!(Theme::by_name(slug).description, desc, "{slug}: by_name lost its description");
            assert_eq!(Theme::by_name(slug).design, design, "{slug}: by_name lost its design");
        }
        let default = ThemeDesign::default();
        for slug in ["slate-glass", "paper", "neon-dusk", "linen", "terminal"] {
            let d = builtin_design(slug);
            let moved = [
                d.radius != default.radius,
                d.density != default.density,
                d.font_family != default.font_family,
                d.shadow != default.shadow,
                d.border_weight != default.border_weight,
                d.surface_style != default.surface_style,
            ]
            .into_iter()
            .filter(|m| *m)
            .count();
            assert!(moved >= 2, "{slug} moves only {moved} design propert(ies)");
        }
        // The dark theme is the one that must not move: it is the default.
        assert_eq!(builtin_design("dark"), default);
    }

    /// A `gradient` surface style derives its wash from the theme's own base
    /// and card, and an explicit gradient still wins over the derivation.
    #[test]
    fn a_gradient_surface_derives_its_paint_from_base_and_card() {
        let t = Theme::by_name("neon-dusk");
        assert_eq!(t.design.surface_style, SurfaceStyle::Gradient);
        let g = t.gradient_for("bg_base").expect("a gradient theme derives a base wash");
        assert_eq!(g.from, ThemeTokens::NEON_DUSK.bg_base);
        assert_eq!(g.to, ThemeTokens::NEON_DUSK.bg_card);
        let vars: std::collections::HashMap<String, String> =
            t.css_variables().into_iter().collect();
        assert!(
            vars["--bg-base-paint"].starts_with("linear-gradient(180deg, "),
            "the derived gradient never reached the CSS twin: {}",
            vars["--bg-base-paint"]
        );

        // Explicit beats derived.
        let mut t = t;
        t.gradients.insert(
            "bg_base".to_string(),
            ThemeGradient { from: [1, 2, 3], to: [4, 5, 6], angle_deg: 90 },
        );
        assert_eq!(t.gradient_for("bg_base").unwrap().from, [1, 2, 3]);
        // A flat theme derives nothing.
        assert!(Theme::by_name("paper").gradient_for("bg_base").is_none());
    }

    /// A `glass` surface style makes the surfaces translucent, emits a blur
    /// token, and leaves the base opaque as the backdrop.
    #[test]
    fn a_glass_surface_derives_translucent_paints_and_a_blur() {
        let t = Theme::by_name("slate-glass");
        assert_eq!(t.design.surface_style, SurfaceStyle::Glass);
        let vars: std::collections::HashMap<String, String> =
            t.css_variables().into_iter().collect();
        assert_eq!(vars["--surface-blur"], "18px");
        assert!(vars["--surface-filter"].contains("blur(var(--surface-blur))"));
        assert!(vars["--bg-card-paint"].starts_with("rgba("), "the card pane is not translucent");
        assert!(vars["--bg-sidebar-paint"].starts_with("rgba("));
        assert_eq!(vars["--bg-base-paint"], "#0b1220", "the base is the opaque backdrop");
        assert!(vars.contains_key("--composer-fill"));
        assert!(vars.contains_key("--popover-fill"));

        // The composite really is between the pane and the base - the check
        // the contrast test relies on would be vacuous otherwise.
        let nominal = ThemeTokens::SLATE_GLASS.bg_card;
        let composite = effective_bg(&t.tokens, &t.design, "bg_card", nominal);
        assert_ne!(composite, nominal);
        let base = ThemeTokens::SLATE_GLASS.bg_base;
        for i in 0..3 {
            let (lo, hi) = (nominal[i].min(base[i]), nominal[i].max(base[i]));
            assert!(composite[i] >= lo && composite[i] <= hi, "the composite left its two ends");
        }
        // A flat theme keeps every surface opaque.
        let flat = Theme::by_name("paper");
        assert_eq!(flat.surface_alpha("bg_card"), 255);
        assert_eq!(
            flat.css_variables().into_iter().collect::<std::collections::HashMap<_, _>>()["--surface-blur"],
            "0px"
        );
    }

    /// An old theme JSON has no surface key and loads as flat; a theme saved
    /// with one round-trips it. This is the backward-compatibility contract
    /// for every custom theme already on disk.
    #[test]
    fn an_old_theme_json_loads_as_flat_and_a_saved_surface_round_trips() {
        let mut old = Theme::builtin("dark", "Midnight", ThemeTokens::DARK).to_value();
        old.as_object_mut()
            .expect("an object")
            .remove("surface_style")
            .expect("a fresh export carries it");
        let back = Theme::from_json("old", &old.to_string()).expect("an old theme loads");
        assert_eq!(back.design.surface_style, SurfaceStyle::Flat);

        for style in [SurfaceStyle::Flat, SurfaceStyle::Gradient, SurfaceStyle::Glass] {
            let mut t = Theme::by_name("slate-glass");
            t.slug = "mine".into();
            t.design.surface_style = style;
            let again = Theme::from_json("mine", &t.to_json()).expect("the export parses");
            assert_eq!(again, t, "{style:?} did not survive export -> import");
            assert_eq!(again.design.surface_style, style);
        }
    }

    /// The manifest is the one answer both surfaces read for "what theme is
    /// live": it must follow the config through the same normalise -> custom
    /// lookup -> builtin path `get_index` uses, design half included.
    #[test]
    fn the_manifest_resolves_the_theme_the_config_names() {
        let mut cfg = crate::config::HarnessConfig::default();
        cfg.theme = "sepia".to_string();
        assert_eq!(UiManifest::for_config(&cfg).theme, ThemeTokens::SEPIA);

        cfg.custom_themes.insert(
            "mine".into(),
            Theme {
                slug: "mine".into(),
                label: "Mine".into(),
                description: String::new(),
                tokens: ThemeTokens::FOREST,
                design: ThemeDesign { radius: RadiusStyle::Round, ..Default::default() },
                gradients: std::collections::BTreeMap::new(),
            },
        );
        cfg.theme = "mine".into();
        let manifest = UiManifest::for_config(&cfg);
        assert_eq!(manifest.theme, ThemeTokens::FOREST);
        assert_eq!(manifest.design.radius, RadiusStyle::Round);

        // A typo is what every install already has, never a guess.
        cfg.theme = "no-such-theme".into();
        assert_eq!(UiManifest::for_config(&cfg).theme, ThemeTokens::DARK);
    }

    /// The default design IS what the stylesheet paints. If these drift, the
    /// dark theme stops being pixel-identical at default property values - the
    /// one rule this wave cannot break.
    #[test]
    fn the_default_design_matches_what_the_stylesheet_paints() {
        let css = include_str!("web/static/style.css");
        let defaults = ThemeDesign::default().css_variables();
        assert_eq!(defaults.len(), 14, "the design resolves to its full token set");
        let dark: std::collections::HashMap<String, String> =
            Theme::by_name("dark").css_variables().into_iter().collect();
        for (name, value) in &defaults {
            let needle = format!("{name}: {value};");
            assert!(css.contains(&needle), "style.css :root is missing `{needle}`");
            assert_eq!(&dark[name], value, "the dark theme resolves {name} away from its default");
        }
        // Density MULTIPLIES the one scale instead of forking it: every rung
        // is still its historical value times the theme's factor.
        for (i, rung) in ["2px", "4px", "6px", "8px", "10px", "12px"].iter().enumerate() {
            let needle = format!("--space-{}: calc({rung} * var(--density-scale));", i + 1);
            assert!(css.contains(&needle), "style.css lost the density multiplier on --space-{}", i + 1);
        }
    }

    /// The RADIUS census, the same contract the spacing scale keeps: a rung
    /// typed literally outside `:root` is a migration undone, and a new
    /// literal is a new number the design system does not know about.
    ///
    /// When a deliberate migration lands, re-run `node target/U3-census.mjs`
    /// and paste its table here - that is the contract, not a workaround.
    #[test]
    fn radius_literals_stay_inside_the_census_scale() {
        use std::collections::BTreeMap;
        let css = include_str!("web/static/style.css");
        // The rungs the design system actually resolves to, not a second copy
        // of their numbers.
        let rungs: Vec<String> = RadiusStyle::Soft.rungs().iter().map(|n| format!("{n}px")).collect();
        const CENSUS: [(&str, usize); 14] = [
            ("999px", 41),
            ("8px", 39),
            ("4px", 34),
            ("5px", 31),
            ("7px", 21),
            ("50%", 13),
            ("3px", 12),
            ("12px", 9),
            ("0", 4),
            ("2px", 3),
            ("16px", 2),
            ("9px", 2),
            ("13px", 1),
            ("14px 14px 4px 14px", 1),
        ];
        let mut seen: BTreeMap<String, usize> = BTreeMap::new();
        let mut rungs_typed: Vec<String> = Vec::new();
        let mut in_root = false;
        let mut depth = 0i32;
        let mut in_comment = false;
        for (n, raw) in css.lines().enumerate() {
            if in_comment {
                if raw.contains("*/") {
                    in_comment = false;
                }
                continue;
            }
            if raw.trim_start().starts_with("/*") {
                if !raw.contains("*/") {
                    in_comment = true;
                }
                continue;
            }
            if !in_root && raw.trim_start().starts_with(":root") {
                in_root = true;
                depth = 0;
            }
            if in_root {
                for ch in raw.chars() {
                    if ch == '{' {
                        depth += 1;
                    } else if ch == '}' {
                        depth -= 1;
                    }
                }
                if depth <= 0 {
                    in_root = false;
                }
                continue;
            }
            let mut rest = raw;
            while let Some(at) = rest.find("border-radius:") {
                let after = &rest[at + "border-radius:".len()..];
                let end = after.find([';', '}']).unwrap_or(after.len());
                let value = after[..end].trim();
                if !value.contains("var(") {
                    if rungs.iter().any(|r| r == value) {
                        rungs_typed.push(format!("{}: {}", n + 1, raw.trim()));
                    } else {
                        *seen.entry(value.to_string()).or_insert(0) += 1;
                    }
                }
                rest = &after[end..];
            }
        }
        assert!(
            rungs_typed.is_empty(),
            "{} radius rung(s) typed literally where var(--radius-*) belongs - \
             the migration came undone: {rungs_typed:#?}",
            rungs_typed.len()
        );
        let pinned: BTreeMap<String, usize> =
            CENSUS.iter().map(|(k, v)| (k.to_string(), *v)).collect();
        assert_eq!(
            seen, pinned,
            "the radius census moved - every entry must be a migration that landed; \
             re-run `node target/U3-census.mjs` and paste its table here"
        );
    }

    /// Borders and elevation at a coarser grain: the recipes that read the
    /// theme tokens are the migration, and the literal counts are the measure.
    /// A new `1px solid` or a new painted shadow fails here until it is either
    /// migrated or counted.
    #[test]
    fn border_and_shadow_literals_stay_inside_the_census() {
        let css = include_str!("web/static/style.css");
        let mut one_px = 0usize;
        let mut token_borders = 0usize;
        let mut literal_shadows = 0usize;
        let mut in_root = false;
        let mut depth = 0i32;
        let mut in_comment = false;
        for raw in css.lines() {
            if in_comment {
                if raw.contains("*/") {
                    in_comment = false;
                }
                continue;
            }
            if raw.trim_start().starts_with("/*") {
                if !raw.contains("*/") {
                    in_comment = true;
                }
                continue;
            }
            if !in_root && raw.trim_start().starts_with(":root") {
                in_root = true;
                depth = 0;
            }
            if in_root {
                for ch in raw.chars() {
                    if ch == '{' {
                        depth += 1;
                    } else if ch == '}' {
                        depth -= 1;
                    }
                }
                if depth <= 0 {
                    in_root = false;
                }
                continue;
            }
            for literal in ["1px solid", "1px dashed", "1px dotted"] {
                one_px += raw.matches(literal).count();
            }
            token_borders += raw.matches("var(--border-width) solid").count();
            if let Some(i) = raw.find("box-shadow:") {
                let value = raw[i + "box-shadow:".len()..].trim_start();
                if !value.starts_with("var(--shadow-") {
                    literal_shadows += 1;
                }
            }
        }
        // 261 minus the three `1px solid` borders on the removed
        // specialist tag pills and the subagent profile card.
        assert_eq!(
            one_px, 258,
            "a border literal moved - migrate it onto --border-width or update the count"
        );
        assert_eq!(token_borders, 28, "a --border-width border was removed");
        assert_eq!(
            literal_shadows, 31,
            "a box-shadow literal moved - migrate it onto --shadow-* or update the count"
        );
    }

    /// The editor controls are only real if every design property is offered,
    /// and the preview is only real if its element is both in the markup and
    /// bound in app.js. Pinned as a pair, the way the inspector ids are.
    #[test]
    fn the_theme_editor_offers_every_design_property_and_a_preview() {
        let html = include_str!("web/static/index.html");
        let js = include_str!("web/static/app.js");
        for field in ThemeDesign::FIELDS {
            assert!(
                js.contains(&format!("['{field}', ")),
                "app.js never offers the {field} control"
            );
        }
        assert!(html.contains("id=\"theme-preview\""), "index.html has no preview card");
        assert!(
            js.contains("getElementById('theme-preview')"),
            "app.js never binds #theme-preview"
        );
        assert!(js.contains("segmented-control"), "the design controls are not segmented");
        assert!(
            js.contains("syncThemePreview()"),
            "a design control never re-renders the preview"
        );
    }

    #[test]
    fn css_variables_carry_gradient_paints_without_touching_colour_uses() {
        let mut t = Theme::builtin("dark", "Midnight", ThemeTokens::DARK);
        let vars: std::collections::HashMap<String, String> =
            t.css_variables().into_iter().collect();
        // A flat theme's twin is the same colour, so CSS written against the
        // twin behaves exactly as it did against the flat variable.
        assert_eq!(vars["--bg-base-paint"], "#090a0e");
        t.gradients.insert(
            "bg_base".to_string(),
            ThemeGradient {
                from: [0x09, 0x0a, 0x0e],
                to: [0x1a, 0x1b, 0x26],
                angle_deg: 180,
            },
        );
        let vars: std::collections::HashMap<String, String> =
            t.css_variables().into_iter().collect();
        assert_eq!(
            vars["--bg-base-paint"],
            "linear-gradient(180deg, #090a0e, #1a1b26)"
        );
        // Borders are never repainted by a gradient.
        assert!(vars["--border-subtle"].starts_with("rgba("));
    }

    /// The rule block for one selector, sliced from the selector to the next
    /// `}` - enough to assert what a single rule reads without a CSS parser.
    fn rule_block<'a>(css: &'a str, selector: &str) -> &'a str {
        let start = css.find(selector).expect("the selector exists");
        let rest = &css[start..];
        let end = rest.find('}').expect("the rule closes");
        &rest[..end]
    }

    /// The body of the FIRST rule for `opener` (a selector plus its `{`),
    /// brace-matched to its own closing brace.
    ///
    /// `rule_block` stops at the first `}` and is fine for a leaf rule; a
    /// `:root` block is thousands of characters and must be sliced whole, or
    /// an assertion "this value is not in the block" passes for everything
    /// past the cut.
    fn css_block<'a>(css: &'a str, opener: &str) -> &'a str {
        let at = css
            .find(opener)
            .unwrap_or_else(|| panic!("style.css has no {opener}"));
        let body = &css[at + opener.len()..];
        let mut depth = 0i32;
        for (i, ch) in body.char_indices() {
            match ch {
                '{' => depth += 1,
                '}' if depth == 0 => return &body[..i],
                '}' => depth -= 1,
                _ => {}
            }
        }
        panic!("{opener} never closes");
    }

    /// The browser's welcome chips are static HTML, painted before any fetch,
    /// and the native window paints the same four from `STARTER_PROMPTS`. Two
    /// copies of one list drift the moment somebody edits one, so the texts are
    /// pinned here.
    #[test]
    fn the_web_welcome_chips_match_starter_prompts() {
        let html = include_str!("web/static/index.html");
        for spec in STARTER_PROMPTS {
            let needle = format!("data-prompt=\"{}\"", spec.prompt.replace('"', ""));
            assert!(
                html.contains(&needle),
                "the web welcome canvas is missing the starter prompt for {:?} - \
                 the browser and the native window would drift apart",
                spec.tag
            );
            // The visible label is the other half: the chip is the title the
            // native card paints, and only the prompt used to be pinned.
            let title = spec.title.replace('&', "&amp;");
            assert!(
                html.contains(&format!(">{title}</span>")),
                "the web welcome canvas labels the {:?} chip differently from STARTER_PROMPTS",
                spec.tag
            );
        }
    }

    /// The provider catalog is rendered by BOTH surfaces (the web's Add
    /// Provider list from `/api/providers/presets`, the native picker from the
    /// same constant), so a duplicate id or an out-of-order group is one bug
    /// shown twice. Order is part of the contract: the doc says popular, then
    /// local, then custom.
    #[test]
    fn the_provider_catalog_is_unique_well_formed_and_grouped() {
        let mut ids = std::collections::HashSet::new();
        let rank = |category: &str| -> u8 {
            match category {
                "popular" => 0,
                "local" => 1,
                "custom" => 2,
                other => panic!("unknown provider category {other}"),
            }
        };
        let mut last = 0u8;
        for p in PROVIDER_CATALOG {
            assert!(ids.insert(p.id), "duplicate provider id {}", p.id);
            assert!(!p.name.trim().is_empty(), "{} has no name", p.id);
            assert!(!p.badge.trim().is_empty(), "{} has no badge", p.id);
            assert!(
                p.api_base.starts_with("http"),
                "{} has a non-URL api_base: {}",
                p.id,
                p.api_base
            );
            assert!(!p.key_placeholder.trim().is_empty(), "{} has no key hint", p.id);
            let r = rank(p.category);
            assert!(r >= last, "{} is out of catalog order", p.id);
            last = r;
        }
        // A local server is the no-key case; every cloud preset asks.
        for p in PROVIDER_CATALOG.iter().filter(|p| p.category == "local") {
            assert!(!p.requires_key, "{} is local but asks for a key", p.id);
        }
        assert!(PROVIDER_CATALOG.iter().any(|p| p.category == "custom"));
    }

    #[test]
    fn light_theme_surfaces_use_surface_ink_not_white_fill_ink() {
        let css = include_str!("web/static/style.css");
        // The two highest-traffic surfaces: the operator's own words and what
        // they are typing. Both sat on `--ink-white`, which the LIGHT block
        // redefines to #ffffff, so both were white-on-white.
        for selector in [".user-msg-content {", ".prompt-textarea {"] {
            let rule = rule_block(css, selector);
            assert!(!rule.contains("--ink-white"), "`{selector}` must take surface ink, not fill ink");
            assert!(rule.contains("--text-primary"), "`{selector}` must read --text-primary");
        }
        // The malformed var() that the parser silently dropped.
        assert!(!css.contains("var(--surface-14)65"), "A declaration with a stray suffix is invalid CSS and is dropped");
        // A segmented control needs a container rule, not just buttons.
        assert!(css.contains(".segmented-control {"), "the container shape must exist");
    }

    /// Every colour a theme cannot move is a surface that will stay dark on a
    /// light one. The `:root` blocks and the derived rule define the theme;
    /// everything else must read a token or derive from one.
    ///
    /// The sweep is deliberately literal: a rule that paints its own hex is one
    /// the operator's theme choice cannot reach, so a light theme leaves dark
    /// panels and a custom theme leaves the dark palette behind. The same holds
    /// for a white-alpha `rgba()` wash, which no theme can move at all - it is
    /// invisible on a light one. The two masks are exempt because a fade has to
    /// be black on every theme, and a hex in a comment is prose about a token
    /// rather than a declaration.
    #[test]
    fn no_colour_outside_the_theme_blocks_needs_a_theme_token() {
        let css = include_str!("web/static/style.css");
        let mut in_block = false;
        let mut depth = 0i32;
        let mut in_comment = false;
        let mut strays = Vec::new();
        for (n, raw) in css.lines().enumerate() {
            // Track block comments so prose that names a hex is not counted -
            // a multi-line comment's continuation lines do not start with `/*`.
            if in_comment {
                if raw.contains("*/") {
                    in_comment = false;
                }
                continue;
            }
            if raw.trim_start().starts_with("/*") {
                if !raw.contains("*/") {
                    in_comment = true;
                }
                continue;
            }
            if !in_block && raw.trim_start().starts_with(":root") {
                in_block = true;
                depth = 0;
            }
            if in_block {
                for ch in raw.chars() {
                    if ch == '{' {
                        depth += 1;
                    } else if ch == '}' {
                        depth -= 1;
                    }
                }
                if depth <= 0 {
                    in_block = false;
                }
                continue;
            }
            // A `#` inside a url() is part of a payload, not a colour this file
            // paints: the data URI percent-encodes it, so its content is opaque
            // to a hex scan and must not read as one.
            let mut scan = String::new();
            let mut rest: &str = raw;
            while let Some(i) = rest.find("url(") {
                scan.push_str(&rest[..i]);
                let after = &rest[i + 4..];
                match after.find(')') {
                    Some(j) => rest = &after[j + 1..],
                    None => break,
                }
            }
            scan.push_str(rest);
            if scan.contains("mask-image") {
                continue;
            }
            for tok in scan.split_whitespace() {
                let t = tok.trim_end_matches(';').trim_end_matches(',');
                let is_hex = t.starts_with('#')
                    && t.len() >= 4
                    && t.len() <= 9
                    && t[1..].chars().all(|c| c.is_ascii_hexdigit());
                if is_hex {
                    strays.push(format!("{}: {}", n + 1, scan.trim()));
                    break;
                }
            }
            // The same escape in the other syntax: `--hover-surface` is a 6%
            // wash of `--text-primary`, so it is dark on a light theme. A
            // literal `rgba(255, 255, 255, .)` wash is therefore white on
            // white - the control a light-theme operator cannot see. The three
            // border-ladder steps inside `:root` are the only sources of that
            // literal, and the block skip above already spares them; a comment
            // naming it is spared by the same skip that spares prose naming a
            // hex. This scan is what the hover sweep did not do: an audit of
            // `:hover` rules alone reads zero while ~75 static washes stand.
            if scan.contains("rgba(255, 255, 255") || scan.contains("rgba(255,255,255") {
                strays.push(format!("{}: {}", n + 1, scan.trim()));
            }
        }
        assert!(
            strays.is_empty(),
            "these rules colour themselves without a theme token: {:#?}",
            strays
        );
    }

    /// One length literal, as this census counts one: an optional minus, digits
    /// with at most one decimal point, and `px` or `rem`.
    ///
    /// Deliberately not a general parser. A `calc(100% - 8px)` arrives here as
    /// the tokens `calc(100%`, `-` and `8px)`, and the last of those does not
    /// end in a unit, so a computed value is never counted as a literal; nor is
    /// `var(--space-1)`, which is the entire point of the exercise.
    fn is_length_literal(tok: &str) -> bool {
        let num = match tok
            .strip_suffix("px")
            .or_else(|| tok.strip_suffix("rem"))
        {
            Some(n) => n,
            None => return false,
        };
        let num = num.strip_prefix('-').unwrap_or(num);
        if num.is_empty() {
            return false;
        }
        let mut seen_point = false;
        for (i, ch) in num.char_indices() {
            match ch {
                '.' => {
                    // No leading point, no trailing point, no second one.
                    if seen_point || i == 0 || i + 1 == num.len() {
                        return false;
                    }
                    seen_point = true;
                }
                d if d.is_ascii_digit() => {}
                _ => return false,
            }
        }
        true
    }

    /// The spacing and type SCALE is a promise: six space rungs and five type
    /// rungs, and every other length literal in the stylesheet on a KNOWN LIST.
    ///
    /// 945 spacing components and 334 font sizes cannot collapse onto tokens
    /// without a redesign, so the wave that introduced the rungs migrated the
    /// 778 that already sat on one and left the rest literal - and a literal
    /// nobody counted is how a stylesheet drifts back to 51 font sizes. This is
    /// that count. It reads every DECLARATION (comments stripped first, so
    /// prose about `padding: 5px` is not one) and does two things with what it
    /// finds:
    ///
    ///   1. fails when a rung is TYPED literally, because that is a migration
    ///      undone - `node target/K4-mutate.mjs rung-typed` proves this half is
    ///      not vacuous; and
    ///   2. fails when the set of non-rung literals is not exactly the table
    ///      below - a NEW value outside the scale fails it, and so does a
    ///      migration that forgot to decrement the count it replaced, which is
    ///      what makes the table a measurement rather than a snapshot.
    ///
    /// The walk is per declaration, not per line: this sheet writes hundreds of
    /// rules on ONE line, and the line-leading scan this replaced saw none of
    /// them (119 literal sites hid there). The old `node target/K4-census.mjs`
    /// still implements the line-leading walk; re-run it only after porting it
    /// to this rule, and paste its table over the one here. That is the
    /// contract, not a workaround.
    #[test]
    fn spacing_and_type_literals_stay_inside_the_census_scale() {
        use std::collections::BTreeMap;
        let css = strip_css_comments(include_str!("web/static/style.css"));

        /// The rungs the `SPACING & TYPE SCALE` block in style.css defines.
        const RUNGS: [&str; 11] = [
            "2px", "4px", "6px", "8px", "10px", "12px", "0.68rem", "0.72rem", "0.74rem", "0.75rem",
            "0.78rem",
        ];

        /// Every length literal on a scaled property that is NOT a rung, and
        /// how many sites use it, as the scale wave left it.
        const CENSUS: [(&str, usize); 66] = [
            ("-4px", 1),
            ("0.55rem", 1),
            ("0.5rem", 1),
            ("0.62rem", 2),
            ("0.63rem", 3),
            ("0.64rem", 3),
            ("0.65rem", 22),
            ("0.66rem", 16),
            ("0.67rem", 13),
            ("0.69rem", 12),
            ("0.6rem", 1),
            ("0.71rem", 12),
            ("0.73rem", 14),
            ("0.76rem", 19),
            ("0.77rem", 5),
            ("0.79rem", 4),
            ("0.7rem", 23),
            ("0.80rem", 1),
            ("0.81rem", 3),
            ("0.82rem", 15),
            ("0.83rem", 4),
            ("0.84rem", 12),
            ("0.85rem", 4),
            ("0.86rem", 5),
            ("0.87rem", 1),
            ("0.88rem", 1),
            ("0.8rem", 19),
            ("0.92rem", 1),
            ("0.93rem", 2),
            ("0.94rem", 1),
            ("0.95rem", 3),
            ("0.96rem", 1),
            ("0.98rem", 1),
            ("0.9rem", 5),
            ("1.02rem", 2),
            ("1.05rem", 3),
            ("1.0rem", 1),
            ("1.12rem", 1),
            ("1.15rem", 1),
            ("1.1rem", 2),
            ("1.28rem", 1),
            ("1.4rem", 1),
            ("11px", 14),
            ("13px", 6),
            ("14px", 34),
            ("15px", 5),
            ("16px", 19),
            ("18px", 4),
            ("190px", 1),
            ("1px", 49),
            ("1rem", 5),
            ("20px", 7),
            ("22px", 2),
            ("24px", 2),
            ("26px", 1),
            ("28px", 1),
            ("30px", 1),
            ("32px", 1),
            ("34px", 1),
            ("38px", 1),
            ("3px", 35),
            ("40px", 1),
            ("56px", 1),
            ("5px", 59),
            ("7px", 59),
            ("9px", 28),
        ];

        /// The properties whose lengths are on the scale: every padding, margin
        /// and gap shorthand plus their logical variants, and font-size. A
        /// width, a border or a radius is not a spacer and is not counted here.
        const SCALE_PROPS: [&str; 26] = [
            "padding", "padding-top", "padding-right", "padding-bottom", "padding-left",
            "padding-inline", "padding-inline-start", "padding-inline-end", "padding-block",
            "padding-block-start", "padding-block-end",
            "gap", "row-gap", "column-gap",
            "margin", "margin-top", "margin-right", "margin-bottom", "margin-left",
            "margin-inline", "margin-inline-start", "margin-inline-end", "margin-block",
            "margin-block-start", "margin-block-end",
            "font-size",
        ];

        let mut outside_scale: BTreeMap<String, usize> = BTreeMap::new();
        let mut rungs_typed: Vec<String> = Vec::new();
        // Every DECLARATION, wherever it sits: splitting on the three
        // separators gives one chunk per `prop: value` even when a whole rule
        // shares a line. The property is the text before the chunk's first
        // colon; a selector chunk (`.x:hover`) simply is not a scale property.
        for decl in css.split(|c: char| c == '{' || c == '}' || c == ';') {
            let Some((prop, value)) = decl.split_once(':') else { continue };
            let prop = prop.trim();
            if !SCALE_PROPS.contains(&prop) {
                continue;
            }
            for tok in value.split_whitespace() {
                let tok = tok.strip_suffix(',').unwrap_or(tok);
                if !is_length_literal(tok) {
                    continue;
                }
                if RUNGS.contains(&tok) {
                    rungs_typed.push(format!("{prop}: {tok}"));
                } else {
                    *outside_scale.entry(tok.to_string()).or_insert(0) += 1;
                }
            }
        }

        // (1) the migration held: no rung is still typed by hand.
        let shown = rungs_typed.len().min(10);
        assert!(
            rungs_typed.is_empty(),
            "{} scale rung(s) typed literally where var(--space-*) / var(--text-*) \
             belongs - the migration came undone: {:#?}",
            rungs_typed.len(),
            &rungs_typed[..shown]
        );

        // (2) the census is exact: same values, same counts, no new ones. Both
        // sides are maps, so the comparison is about CONTENT and not about the
        // order a table happens to be written in.
        let pinned: BTreeMap<String, usize> =
            CENSUS.iter().map(|(k, v)| (k.to_string(), *v)).collect();
        assert_eq!(
            outside_scale, pinned,
            "the spacing/type census moved - every entry above must be a migration \
             that landed; recount with this test's per-declaration rule and paste the table here"
        );
    }

    /// Every new inspector surface is an id in the HTML AND a binding in
    /// app.js. One without the other is a pane that renders nowhere (or a
    /// listener on nothing), and both files are edited by different waves -
    /// so the pair is pinned here rather than trusted.
    #[test]
    fn the_mirror_tree_and_stats_ids_are_declared_and_bound() {
        let html = include_str!("web/static/index.html");
        let js = include_str!("web/static/app.js");
        for id in [
            "browser-snapshot-viewer",
            "browser-snapshot-gallery",
            "workspace-tree-filter",
            "browser-search-input",
            "stat-turns",
            "stat-tools",
            "stat-cost",
            "stat-wall",
        ] {
            assert!(html.contains(&format!("id=\"{id}\"")), "index.html is missing #{id}");
            assert!(
                js.contains(&format!("getElementById('{id}')")),
                "app.js never binds #{id} - the element is dead"
            );
        }
    }

    /// The Stats graph draws one bar per recorded sample, in order, and a
    /// sample nothing timed is a placeholder - never a zero-height bar that
    /// would read as a fast turn. Both rates come from the same two numbers the
    /// stack is drawn from, and the title names every one of them.
    #[test]
    fn the_stats_graph_keeps_one_bar_per_sample_and_placeholders_for_unmeasured_ones() {
        let js = include_str!("web/static/app.js");

        let model = js_function(js, "turnGraphModel");
        assert!(model.contains("turnStats.map("), "the graph is not drawn per sample");
        assert!(
            !model.contains(".filter("),
            "the model drops samples instead of keeping a placeholder for them"
        );
        // Measured needs BOTH halves: a first token and a total containing it.
        let guard_at = model.find("const measured =").expect("no measured guard");
        let guard = &model[guard_at..guard_at + model[guard_at..].find(';').expect("no guard end")];
        assert!(guard.contains("ttft !== null"), "a missing first token still counts as measured");
        assert!(guard.contains("total !== null"), "a missing total still counts as measured");
        assert!(guard.contains("total >= ttft"), "a total shorter than its prefill is accepted");
        assert!(
            model.contains("prompt / (ttft / 1000)"),
            "prefill is not prompt over the first-token time"
        );
        assert!(
            model.contains("completion / (decodeMs / 1000)"),
            "decode is not completion over the decode span"
        );

        let title = js_function(js, "turnGraphTitle");
        for name in ["Turn #", "prompt", "completion", "ttft", "prefill", "decode"] {
            assert!(title.contains(name), "the title never names {name}");
        }
        assert!(title.contains("'--'"), "an unmeasured field has no '--'");

        let render = js_function(js, "renderTurnGraph");
        assert!(render.contains("model.forEach("), "the renderer walks something other than every bar");
        assert_eq!(
            render.matches("statsGraph.appendChild(bar)").count(),
            1,
            "a bar is built but not appended exactly once"
        );
        let measured_branch = render.find("if (b.measured)").expect("no measured branch");
        let placeholder = render.find("stats-graph-placeholder").expect("no placeholder");
        assert!(measured_branch < placeholder, "the placeholder is not the unmeasured branch");
        assert!(
            !render[measured_branch..placeholder].contains("is-empty"),
            "a measured bar is also drawn empty"
        );
        assert!(render.contains("placeholder.textContent = '--'"), "an unmeasured bar shows no '--'");
        // The placeholder branch sizes nothing: only the measured branch
        // touches the stack height.
        let after = &render[placeholder..];
        let placeholder_end = after.find("const x =").expect("no axis label after the placeholder");
        assert!(
            !after[..placeholder_end].contains("--bar-total"),
            "the placeholder claims a height, so it would read as a measured bar"
        );
    }

    /// The x axis toggle changes the label under a bar, never the samples: the
    /// model and the title do not read it, and the toggle only flips a flag.
    #[test]
    fn the_stats_graph_axis_toggle_relabels_not_reorders() {
        let js = include_str!("web/static/app.js");
        let render = js_function(js, "renderTurnGraph");
        let axis = render.find("statsGraphAxis === 'context'").expect("the axis never reads the toggle");
        let line = render[axis..].split('\n').next().unwrap_or("");
        assert!(line.contains("formatTokenCount("), "the context axis prints no size");
        assert!(line.contains("#${b.turn}"), "the turn axis prints no index");

        for name in ["turnGraphModel", "turnGraphTitle"] {
            let body = js_function(js, name);
            assert!(!body.contains("statsGraphAxis"), "{name} reads the axis toggle");
            assert!(!body.contains("statsGraphWidth"), "{name} reads the width toggle");
        }

        let toggle = js_function(js, "toggleGraphAxis");
        assert!(toggle.contains("statsGraphAxis ="), "the toggle does not flip the flag");
        assert!(toggle.contains("renderTurnGraph()"), "the toggle does not repaint");
        assert!(!toggle.contains("turnStats"), "the toggle rewrites the samples");
    }

    /// The width toggle changes only widths: the bar still carries the same
    /// title and stack, and the toggle never touches the samples.
    #[test]
    fn the_stats_graph_width_toggle_changes_widths_not_data() {
        let js = include_str!("web/static/app.js");
        let render = js_function(js, "renderTurnGraph");
        let guard = render.find("statsGraphWidth === 'context'").expect("the width never reads the toggle");
        let width = render.find("--bar-width").expect("no context width is set");
        assert!(guard < width, "the context width is not behind its toggle");
        let line = render[width..].split('\n').next().unwrap_or("");
        assert!(line.contains("b.prompt"), "the context width is not the prompt share");
        assert!(
            render.contains("statsGraph.classList.toggle('is-context'"),
            "the container never switches to the context layout"
        );

        let toggle = js_function(js, "toggleGraphWidth");
        assert!(toggle.contains("statsGraphWidth ="), "the toggle does not flip the flag");
        assert!(toggle.contains("renderTurnGraph()"), "the toggle does not repaint");
        assert!(!toggle.contains("turnStats"), "the toggle rewrites the samples");
    }

    /// The summary line is the median of what was measured and "--" when
    /// nothing was: an empty median list is null, and null formats as "--".
    #[test]
    fn the_stats_graph_summary_is_dashes_with_no_measurements() {
        let js = include_str!("web/static/app.js");
        let median = js_function(js, "medianOf");
        assert!(median.contains("typeof v === 'number'"), "the median trusts non-numbers");
        assert!(median.contains("Number.isFinite(v)"), "the median trusts a non-finite rate");
        assert!(
            median.contains("if (!sorted.length) return null"),
            "an empty median is not null, so it could format as a number"
        );

        let summary = js_function(js, "graphSummaryText");
        assert!(
            summary.contains("medianOf(model.map(b => b.prefillTokS))"),
            "the summary has no median prefill"
        );
        assert!(
            summary.contains("medianOf(model.map(b => b.decodeTokS))"),
            "the summary has no median decode"
        );
        assert!(summary.contains("v === null ? '--'"), "a missing median does not read '--'");
    }

    /// The graph's ids are in the markup AND bound, the legend names both
    /// halves of the stack, and at the overlay width the bars fold away while
    /// the summary line stays.
    #[test]
    fn the_stats_graph_controls_are_declared_bound_and_fold_at_64em() {
        let html = include_str!("web/static/index.html");
        let js = include_str!("web/static/app.js");
        let css = include_str!("web/static/style.css");

        for id in ["stats-graph", "stats-graph-summary", "btn-graph-x", "btn-graph-scale"] {
            assert!(html.contains(&format!("id=\"{id}\"")), "index.html is missing #{id}");
            assert!(
                js.contains(&format!("getElementById('{id}')")),
                "app.js never binds #{id} - the element is dead"
            );
        }
        assert!(html.contains("stats-graph-legend"), "no legend under the graph");
        assert!(
            html.contains("stats-graph-swatch is-prefill") && html.contains("stats-graph-swatch is-decode"),
            "the legend does not name both halves of the stack"
        );

        // Theme tokens only: no rule paints a colour of its own.
        for rule in [".stats-graph {", ".stats-graph-stack {", ".stats-graph-placeholder {"] {
            let block = rule_block(css, rule);
            assert!(block.contains("var(--"), "{rule} has no theme token");
        }

        // The overlay tier block is the one the layout already uses.
        let narrow = css_block(css, "@media (max-width: 64em) {");
        assert!(narrow.contains(".stats-graph,"), "the bars do not fold at 64em");
        assert!(narrow.contains(".stats-graph-toggles"), "the toggles stay with nothing to toggle");
        assert!(narrow.contains(".stats-graph-legend"), "the legend does not fold at 64em");
        let summary_at = narrow
            .find(".stats-graph-summary {")
            .expect("the summary has no narrow rule");
        let summary = &narrow[summary_at..];
        let summary = &summary[..summary.find('}').unwrap_or(summary.len())];
        assert!(
            !summary.contains("display: none"),
            "the summary folds too - nothing of the graph is left"
        );
    }


    /// The live tool verb has exactly ONE painter: the progress row. The
    /// activity-group summary used to call the same formatter, so a running
    /// tool drew two identical bars side by side ("the 2 browsing bars bug").
    /// This pins the call sites so the duplication cannot return silently.
    #[test]
    fn the_live_tool_verb_has_one_painter() {
        let js = include_str!("web/static/app.js");
        let calls = js.matches("formatToolFocusVerb(").count();
        assert_eq!(
            calls, 2,
            "expected the definition plus the progress row only, found {calls} call sites"
        );
        assert!(
            !js.contains("latestRunningLabel"),
            "the activity summary must show counts/state, not the live verb"
        );
    }

    /// The body of a top-level JS function, from its declaration to its
    /// column-zero closing brace. Panics when the function is missing and
    /// when the slice looks empty: an extraction that silently yielded ""
    /// would make every `contains` below pass for the wrong reason.
    fn js_function<'a>(js: &'a str, name: &str) -> &'a str {
        let marker = format!("function {name}(");
        let start = js
            .find(&marker)
            .unwrap_or_else(|| panic!("app.js has no {name}"));
        let rest = &js[start..];
        let end = rest.find("\n}\n").map(|i| i + 2).unwrap_or(rest.len());
        let body = &rest[..end];
        assert!(
            body.len() > marker.len() + 20,
            "{name} looks empty: {} bytes",
            body.len()
        );
        body
    }

    /// The transcript used to ERASE swarm tool calls and their output: a
    /// silent early return in `appendToolCall`/`updateToolCallResult` with no
    /// replacement row. There was no error to notice, so the guard is
    /// grep-level and positive: the erase predicate is gone AND the swarm
    /// painters are wired in.
    #[test]
    fn swarm_tool_calls_are_rendered_not_erased() {
        let js = include_str!("web/static/app.js");
        assert!(!js.contains("INVISIBLE_SWARM_TOOLS"), "the invisible-swarm set is back");
        assert!(!js.contains("isInvisibleSwarmTool"), "the erase predicate is back");

        let append = js_function(js, "appendToolCall");
        assert!(!append.contains("return null"), "appendToolCall still erases something");
        assert!(append.contains("buildToolCardElement("), "appendToolCall does not build through the shared builder");
        assert!(append.contains("streamContainer.appendChild(card)"), "the main transcript no longer appends the card");
        let build = js_function(js, "buildToolCardElement");
        assert!(build.contains("isSwarmTool(tool)"), "the card builder does not classify swarm calls");
        assert!(!build.contains("return null"), "the card builder erases something");
        assert!(build.contains("summarizeSwarmToolArgs("), "no swarm arg summary on the card");

        let update = js_function(js, "updateToolCallResult");
        assert!(update.contains("isSwarmTool(tool)"), "updateToolCallResult has no swarm branch");

        // The roles and the result are what make the card more than a shell.
        let roles = js_function(js, "swarmArgRoles");
        assert!(roles.contains("tasks"), "roles are not read from a batch");
        assert!(roles.contains("role"), "roles are not read from a single call");
        let result = js_function(js, "summarizeSwarmToolResult");
        assert!(result.contains("swarm_board"), "the board result is not summarised");
        assert!(result.contains("invoke_subagent"), "the delegation result is not summarised");
    }

    /// The activity ladder must exist by NAME: the audit's directive was a
    /// state that says "Orchestrating swarm" instead of falling back to
    /// "Thinking…". Labels are read out of the ladder function itself, so one
    /// that survives only in a comment does not count.
    #[test]
    fn the_activity_state_ladder_is_explicit() {
        let js = include_str!("web/static/app.js");
        let ladder = js_function(js, "progressRowLabel");
        for rung in [
            "case 'prefill'",
            "case 'thinking'",
            "case 'writing'",
            "case 'running'",
            "case 'orchestrating'",
            "case 'waiting-swarm'",
            "case 'approval'",
            "case 'compacting'",
            "case 'retrying'",
        ] {
            assert!(ladder.contains(rung), "the ladder has no {rung} rung");
        }
        for label in [
            "Orchestrating swarm",
            "Waiting for swarm workers",
            "Waiting for your approval",
            "Compacting context…",
            "Retrying (attempt",
        ] {
            assert!(ladder.contains(label), "the ladder never renders '{label}'");
        }

        // A swarm tool is never printed as its raw name.
        let verb = js_function(js, "formatToolFocusVerb");
        assert!(verb.contains("invoke_subagent"), "the row can still print a raw invoke_subagent");
        assert!(verb.contains("swarm_board"), "the row can still print a raw swarm_board");

        // The swarm rung outranks streaming, and the row itself carries a
        // ticking clock and the worker counts.
        let output = js_function(js, "modelOutputStarted");
        assert!(output.contains("refreshSwarmProgress()"), "streaming still clears a live swarm row");
        let row = js_function(js, "renderProgressRow");
        assert!(row.contains("msg-progress-elapsed"), "the row has no elapsed timer");
        assert!(row.contains("workers"), "the row has no worker count");
        assert!(row.contains("running"), "the row has no running count");
        let tick = js_function(js, "setProgressState");
        assert!(tick.contains("setInterval("), "the row never ticks without an event");
        assert!(tick.contains("startedAt"), "the clock is not preserved across states");
    }

    /// Every single-class selector in the stylesheet - comments stripped and
    /// selector lists split - because a family is DEFINED by a rule, and a
    /// class named only in prose is not a button.
    fn standalone_class_selectors(css: &str) -> Vec<String> {
        fn walk(css: &str, out: &mut Vec<String>) {
            let bytes = css.as_bytes();
            let mut head_start = 0usize;
            let mut i = 0usize;
            while i < bytes.len() {
                match bytes[i] {
                    b'{' => {
                        let head = css[head_start..i].trim();
                        // Find the matching close, so a nested block is one
                        // unit. Skipping to the FIRST `}` left a stray brace
                        // glued to the next selector, and `strip_prefix('.')`
                        // then dropped that selector - rules after a media
                        // query were invisible to this walk.
                        let mut depth = 1i32;
                        let mut j = i + 1;
                        while j < bytes.len() && depth > 0 {
                            match bytes[j] {
                                b'{' => depth += 1,
                                b'}' => depth -= 1,
                                _ => {}
                            }
                            j += 1;
                        }
                        let body = &css[i + 1..j.saturating_sub(1)];
                        for part in head.split(',') {
                            let part = part.trim();
                            let name = part.strip_prefix('.').unwrap_or("");
                            if !name.is_empty()
                                && name
                                    .chars()
                                    .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
                            {
                                out.push(part.to_string());
                            }
                        }
                        // A media query's inner rules are rules too; the head
                        // above ("@media ...") simply is not a class.
                        if body.contains('{') {
                            walk(body, out);
                        }
                        i = j;
                        head_start = j;
                        continue;
                    }
                    b'}' => head_start = i + 1,
                    _ => {}
                }
                i += 1;
            }
        }
        let css = strip_css_comments(css);
        let mut out = Vec::new();
        walk(&css, &mut out);
        out
    }

    /// A stylesheet with its block comments removed, so a hex or a
    /// declaration quoted in prose is not read as one. An unterminated
    /// comment swallows the rest, as in CSS.
    fn strip_css_comments(css: &str) -> String {
        let mut out = String::with_capacity(css.len());
        let mut rest = css;
        while let Some(i) = rest.find("/*") {
            out.push_str(&rest[..i]);
            match rest[i + 2..].find("*/") {
                Some(j) => rest = &rest[i + 2 + j + 2..],
                None => return out,
            }
        }
        out.push_str(rest);
        out
    }

    /// The walk behind the button and card guards must descend into @media:
    /// the first version skipped to the first `}` of a nested block, so a
    /// selector after a media query was glued to its stray brace and dropped.
    /// A family defined only inside a media query would have been invisible.
    #[test]
    fn the_class_selector_walk_sees_rules_nested_in_media_queries() {
        let css = "@media (max-width: 40em) {\n  .btn-evil, .btn-primary { color: red; }\n}\n.card { padding: 0; }";
        let found = standalone_class_selectors(css);
        for want in [".btn-evil", ".btn-primary", ".card"] {
            assert!(found.iter().any(|s| s.as_str() == want), "{want} missing from {found:?}");
        }
    }

    /// The button language is four families plus a size and a shape modifier.
    /// A family is a standalone `.btn-*` rule, so this walks selectors rather
    /// than grepping names: a new `.btn-whatever` block fails the moment it is
    /// written. `.btn-card-action` is the one alias kept on purpose (a rename
    /// would touch thirty sites); it is pinned here by name so it cannot
    /// quietly grow into a family of its own.
    #[test]
    fn the_button_language_is_four_families() {
        let css = include_str!("web/static/style.css");
        const FAMILIES: [&str; 4] = ["btn-primary", "btn-secondary", "btn-ghost", "btn-danger"];
        const MODIFIERS: [&str; 3] = ["btn-small", "btn-circle", "btn-pill"];
        const ALIASES: [&str; 1] = ["btn-card-action"];
        let mut found: Vec<String> = standalone_class_selectors(css)
            .into_iter()
            .filter_map(|s| s.strip_prefix('.').map(str::to_string))
            .filter(|s| s.starts_with("btn-"))
            .collect();
        found.sort();
        found.dedup();
        for family in FAMILIES {
            assert!(
                found.iter().any(|f| f == family),
                "the `.{family}` family has no rule of its own"
            );
        }
        for name in &found {
            assert!(
                FAMILIES.contains(&name.as_str())
                    || MODIFIERS.contains(&name.as_str())
                    || ALIASES.contains(&name.as_str()),
                "`.{name}` is a fifth button family - fold it into the four"
            );
        }
    }

    /// One card, one section head, one list row. `.card` is defined exactly
    /// once and its two variants hang off it; the markup that was migrated
    /// carries the recipe, so the classes cannot survive only in the CSS.
    #[test]
    fn the_card_head_and_row_recipes_exist_once() {
        let css = include_str!("web/static/style.css");
        let html = include_str!("web/static/index.html");
        let selectors = standalone_class_selectors(css);
        assert_eq!(
            selectors.iter().filter(|s| s.as_str() == ".card").count(),
            1,
            "`.card` must be defined exactly once"
        );
        assert!(css.contains(".card.compact {"), "the compact card variant is missing");
        assert!(css.contains(".card.danger {"), "the danger card variant is missing");
        assert!(selectors.iter().any(|s| s.as_str() == ".card-head"), "the section header recipe is missing");
        assert!(selectors.iter().any(|s| s.as_str() == ".list-row"), "the list row recipe is missing");
        for marker in [
            "class=\"card compact search-provider-card",
            "class=\"card search-settings-card",
            "class=\"card search-tester-card",
            "class=\"card-head inspector-section-head",
            "class=\"card-head sp-card-header",
            "class=\"card-head rsi-panel-head",
        ] {
            assert!(html.contains(marker), "index.html lost `{marker}`");
        }
    }

    /// The provider detail pane is the form the page exists for: every field
    /// it shows is an id in the markup AND a binding in app.js. The base URL
    /// must be a wrapping field - the one-line input is what clipped
    /// "https://integrate.api.nvidi...".
    #[test]
    fn the_provider_detail_fields_are_declared_and_bound() {
        let html = include_str!("web/static/index.html");
        let js = include_str!("web/static/app.js");
        for id in [
            "edit-provider-name",
            "edit-provider-id",
            "edit-provider-base",
            "edit-provider-key",
            "edit-provider-model",
            "provider-detail-title",
            "provider-detail-id",
            "provider-detail-in-use",
            "provider-models-list",
            "provider-models-status",
            "btn-edit-provider-fetch-models",
            "btn-test-provider-connection",
            "btn-save-custom-provider",
            "btn-delete-selected-provider",
        ] {
            assert!(html.contains(&format!("id=\"{id}\"")), "index.html is missing #{id}");
            assert!(
                js.contains(&format!("getElementById('{id}')")),
                "app.js never binds #{id} - the element is dead"
            );
        }
        let base = html
            .lines()
            .find(|l| l.contains("id=\"edit-provider-base\""))
            .expect("no #edit-provider-base");
        assert!(
            base.trim_start().starts_with("<textarea"),
            "the base URL field clips instead of wrapping: {base}"
        );
    }

    /// The provider page's buttons are the shared chip family, never a new
    /// one: the card footer, the detail action row and the add card.
    #[test]
    fn the_provider_actions_are_one_button_family() {
        let html = include_str!("web/static/index.html");
        let js = include_str!("web/static/app.js");
        // The action row keeps every named control, and Delete is the danger.
        for marker in [
            "class=\"btn-card-action\" id=\"btn-edit-provider-fetch-models\"",
            "class=\"btn-card-action\" id=\"btn-test-provider-connection\"",
            "class=\"btn-card-action danger\" id=\"btn-delete-selected-provider\"",
            "class=\"btn-card-action primary\" id=\"btn-save-custom-provider\"",
        ] {
            assert!(html.contains(marker), "index.html lost `{marker}`");
        }
        for action in ["test", "edit"] {
            assert!(
                js.contains(&format!("class=\"btn-card-action\" data-provider-action=\"{action}\"")),
                "the provider card's {action} action left the chip family"
            );
        }
        assert!(
            js.contains("class=\"btn-card-action danger\" data-provider-action=\"delete\""),
            "the provider card's delete action is not the danger chip"
        );

        // Every `btn-*` class the provider page applies is a known name: a
        // fifth family fails here the moment it is written.
        const KNOWN: [&str; 8] = [
            "btn-card-action", "btn-primary", "btn-secondary", "btn-ghost",
            "btn-danger", "btn-small", "btn-circle", "btn-pill",
        ];
        let menu = html
            .split_once("id=\"provider-menu\"")
            .and_then(|(_, rest)| rest.split_once("</section>"))
            .map(|(menu, _)| menu)
            .expect("the provider page is not one section");
        let mut rest = menu;
        while let Some(i) = rest.find("class=\"") {
            let after = &rest[i + "class=\"".len()..];
            let Some(end) = after.find('"') else { break };
            for token in after[..end].split_whitespace().filter(|t| t.starts_with("btn-")) {
                assert!(
                    KNOWN.contains(&token),
                    "the provider page grew `{token}`, a fifth button family"
                );
            }
            rest = &after[end + 1..];
        }
    }

    /// The provider models list shows only models that can hold a turn. The
    /// server classifies each id with the same rule the turn path uses
    /// (`kind`), and the list reads that answer instead of keeping a second
    /// heuristic that could disagree with it.
    #[test]
    fn the_provider_model_list_filters_to_chat_models() {
        let js = include_str!("web/static/app.js");
        let list = js_function(js, "renderProviderModels");
        assert!(list.contains("isChatModel"), "the provider model list no longer filters");
        let filter = js_function(js, "isChatModel");
        assert!(filter.contains("kind"), "the filter ignores the server's classification");
        assert!(filter.contains("auxiliary"), "the filter does not drop auxiliary models");

        // A sample list: by the server's own rule the embedding is not a chat
        // model (so the filter drops it) and the chat id is not auxiliary.
        // `kind` is serialised snake_case, the string the filter compares to.
        use crate::models::capabilities::{classify_model_kind, ModelKind};
        let embedding = classify_model_kind("nvidia/nv-embed-v1", None);
        assert_eq!(embedding, ModelKind::Auxiliary, "nv-embed is no longer auxiliary");
        assert_eq!(
            serde_json::to_value(embedding).unwrap(),
            serde_json::json!("auxiliary"),
            "the serialised kind is not the string the list filters on"
        );
        assert_ne!(
            classify_model_kind("nvidia/llama-3.1-nemotron-70b-instruct", None),
            ModelKind::Auxiliary,
            "a chat model is now classified auxiliary"
        );
    }

    /// The composer picker filters by the server's `kind` like every other
    /// surface, keeps the selected model visible, and prefers a row's own
    /// window over the id-keyed cache so one provider cannot lend another
    /// provider's same-id model its window.
    #[test]
    fn the_composer_picker_filters_auxiliary_keeps_selected_and_prefers_row_ctx() {
        let js = include_str!("web/static/app.js");
        let picker = js_function(js, "renderFilteredModels");
        assert!(
            picker.contains("!isChatModel(m)"),
            "the composer picker renders every model kind a provider returns"
        );
        assert!(
            picker.contains("m.id === activeModelId"),
            "the picker filter has no keep-selected carve-out"
        );
        let own_ctx = picker
            .find("m.max_context_tokens")
            .expect("a picker row never reads its own window");
        let cached_ctx = picker
            .find("knownModelContextWindow(m.id)")
            .expect("a picker row never falls back to the cache");
        assert!(
            own_ctx < cached_ctx,
            "a row's own window must be preferred over the id-keyed cache"
        );
    }

    /// Both onboarding fetch paths offer chat models only (keeping a typed
    /// id), and the Test-key path adopts the first CHAT model, not whatever
    /// sorts first.
    #[test]
    fn onboarding_choices_are_filtered_on_both_paths() {
        let js = include_str!("web/static/app.js");
        for name in ["loadOnboardingModelChoices", "onboardingTestKey"] {
            let body = js_function(js, name);
            assert!(
                body.contains("isChatModel(m)"),
                "{name} offers non-chat models in the combobox"
            );
        }
        let test_key = js_function(js, "onboardingTestKey");
        assert!(
            test_key.contains("onboardingModelChoices[0].id"),
            "onboarding adopts a default from the unfiltered list"
        );
        assert!(
            !test_key.contains("models[0].id"),
            "onboarding still defaults to models[0], chat or not"
        );
    }

    /// The edit-provider Test path filters its choices like the refresh
    /// path beside it, and the add-provider Test path defaults to the
    /// first chat model rather than the first model of any kind.
    #[test]
    fn provider_test_paths_filter_choices_and_default_to_a_chat_model() {
        let js = include_str!("web/static/app.js");
        let edit_test = js_function(js, "testProviderConnection");
        assert!(
            edit_test.contains("isChatModel(m)"),
            "edit-provider Test stores unfiltered models as editor choices"
        );
        assert!(
            edit_test.contains("models[0].id"),
            "edit-provider Test no longer defaults an empty model field"
        );
        let add_test = js_function(js, "testNewProvider");
        assert!(
            add_test.contains("isChatModel"),
            "add-provider Test never looks at the server kind"
        );
        assert!(
            !add_test.contains("models[0].id"),
            "add-provider still defaults to models[0], chat or not"
        );
        assert!(
            add_test.contains("chatModels[0].id"),
            "add-provider does not default to the first chat model"
        );
    }

    /// The reasoning response's known window may enter the display cache;
    /// the estimate field keeps its inferred-only handling, and the
    /// owning provider is passed to the endpoint when known.
    #[test]
    fn a_known_reasoning_window_enters_the_display_cache() {
        let js = include_str!("web/static/app.js");
        for name in ["resolveModelContextWindow", "resolveModelReasoningSpec"] {
            let body = js_function(js, name);
            assert!(
                body.contains("known_max_context_tokens"),
                "{name} ignores the known window in the reasoning response"
            );
            assert!(
                body.contains("modelContextCache.set(id, spec.known_max_context_tokens)"),
                "{name} does not put the known window in the display cache"
            );
            assert!(
                body.contains("inferredContextCache.set(id, spec.max_context_tokens)"),
                "{name} stopped keeping the estimate out of the display cache"
            );
            assert!(
                body.contains("reasoningEndpointUrl(id, providerIdOverride)"),
                "{name} does not route through the provider-aware endpoint URL"
            );
        }
        let url = js_function(js, "reasoningEndpointUrl");
        assert!(
            url.contains("provider_id="),
            "the reasoning URL does not pass the owning provider"
        );
    }

    /// The models list's two columns: the id takes the room and ellipsises, the
    /// context badge has a fixed right-aligned column, and the scroll area has
    /// a styled bar so a long list is visibly scrollable.
    #[test]
    fn the_provider_models_list_aligns_ctx_and_scrolls_visibly() {
        let css = include_str!("web/static/style.css");
        let row = rule_block(css, ".provider-model-row {");
        assert!(
            row.contains("grid-template-columns: minmax(0, 1fr) 7ch"),
            "the context badge has no fixed column"
        );
        let ctx = rule_block(css, ".provider-model-row-ctx {");
        assert!(ctx.contains("text-align: right"), "the context badge is not right-aligned");
        let list = rule_block(css, ".provider-models-list {");
        assert!(list.contains("overflow-y: auto"), "the model list does not scroll");
        assert!(list.contains("scrollbar-width: thin"), "the scrollbar is not styled");
        let thumb = rule_block(css, ".provider-models-list::-webkit-scrollbar-thumb {");
        assert!(
            thumb.contains("background: var(--border-strong)"),
            "the scrollbar thumb is invisible"
        );
    }

    /// No page markup still names a button family this wave removed: the list
    /// is the rename map, and every name on it now resolves to one of the
    /// four. Only CLASS lists are read - `id="btn-browser-audit"` is an
    /// element id that was never a family and must keep working - and a token
    /// match, not a substring one, so `btn-small` cannot read as a longer
    /// removed name.
    #[test]
    fn no_page_markup_uses_a_removed_button_family() {
        let html = include_str!("web/static/index.html");
        let js = include_str!("web/static/app.js");
        const REMOVED: [&str; 27] = [
            "btn-mini-ghost", "btn-mini-action", "btn-tree-action", "btn-inline-close",
            "btn-inline-tree-toggle", "btn-inline-cancel", "btn-inline-submit",
            "btn-text-action", "btn-text-link", "btn-action-inline", "btn-action-pill",
            "btn-browser-action", "btn-browser-audit", "btn-swarm-send", "btn-send-circle",
            "btn-stop-circle", "btn-scroll-bottom", "btn-top-stop", "close-btn",
            "close-icon-small", "password-toggle-btn", "msg-action-btn", "queue-item-btn",
            "perm-btn", "danger-btn", "preset-chip-btn", "subagent-stop-btn",
        ];
        fn class_lists(text: &str) -> Vec<&str> {
            let mut out = Vec::new();
            for marker in ["class=\"", "className = '", "className = `"] {
                let mut rest = text;
                while let Some(i) = rest.find(marker) {
                    let after = &rest[i + marker.len()..];
                    let quote = marker.chars().last().expect("a marker ends in its quote");
                    let Some(end) = after.find(quote) else { break };
                    out.push(&after[..end]);
                    rest = &after[end + 1..];
                }
            }
            out
        }
        fn names(list: &str, name: &str) -> bool {
            list.split_whitespace().any(|t| t == name)
        }
        for name in REMOVED {
            for (file, text) in [("index.html", html), ("app.js", js)] {
                assert!(
                    !class_lists(text).iter().any(|l| names(l, name)),
                    "{file} still applies the removed `{name}`"
                );
            }
        }
        for family in ["btn-primary", "btn-secondary", "btn-ghost", "btn-danger"] {
            assert!(
                class_lists(html).iter().chain(class_lists(js).iter()).any(|l| names(l, family)),
                "no markup applies the `{family}` family"
            );
        }
    }

    /// The danger family is a FILL with the fill's ink, not a red-tinted
    /// ghost: a destructive action must read as one thing, and the label must
    /// stay legible on the red in every theme.
    #[test]
    fn the_danger_family_is_a_solid_fill_with_the_fill_ink() {
        let css = include_str!("web/static/style.css");
        let rule = rule_block(css, ".btn-danger {");
        assert!(rule.contains("background: var(--accent-red)"), "danger is not a solid accent fill");
        assert!(rule.contains("color: var(--ink-on-accent)"), "danger does not take the fill ink");
    }

    /// A running tool's own line is INSIDE its activity group, not a second
    /// row above it: the group owns the steps, the live row is one of them,
    /// and the summary counts it once (a live row and its card are the same
    /// step).
    #[test]
    fn the_running_tool_line_folds_into_its_group() {
        let js = include_str!("web/static/app.js");
        let owner = js_function(js, "currentActivityGroup");
        assert!(owner.contains(".ag-activity-group"), "the owner never looks for an activity group");
        assert!(owner.contains("activeActivityGroup"), "the owner ignores the live group");

        let row = js_function(js, "renderProgressRow");
        assert!(row.contains("currentActivityGroup()"), "the running row never looks for its group");
        assert!(
            row.contains(".ag-activity-steps"),
            "the running row is not placed inside the group's steps"
        );
        let owner_at = row.find("currentActivityGroup()").expect("no group owner");
        let place = row.find("home.appendChild(row)").expect("the row is never placed");
        assert!(owner_at < place, "the row is placed before its owner is chosen");

        let summary = js_function(js, "refreshActivityGroupSummary");
        assert!(summary.contains(".msg-progress"), "the summary does not see the folded live row");
        assert!(summary.contains("unownedLive"), "the live row is counted blindly");
        assert!(summary.contains("stepCount"), "the summary still counts cards only");
    }

    /// The approval ask is DOCKED above the composer, not buried in the
    /// transcript, and every contract the old in-stream card carried still
    /// holds: one card per prompt id, an alert role, the pending badge, the
    /// three action families, and a plain transcript record of the outcome
    /// instead of the card itself.
    #[test]
    fn the_permission_request_is_docked_above_the_composer() {
        let html = include_str!("web/static/index.html");
        let js = include_str!("web/static/app.js");
        let css = include_str!("web/static/style.css");

        // The dock sits inside the composer dock, before the prompt card: it is
        // between the transcript and the input, not floating somewhere else.
        let dock = html
            .find("id=\"permission-dock\"")
            .expect("index.html has no permission dock");
        let prompt_card = html
            .find("id=\"prompt-card\"")
            .expect("index.html has no prompt card");
        assert!(dock < prompt_card, "the permission dock must sit above the composer");
        assert!(
            html[..dock].rfind("class=\"prompt-dock-container\"").is_some(),
            "the dock must live in the floating prompt dock, or it is not the composer's neighbour"
        );

        let render = js_function(js, "renderPermissionPrompt");
        assert!(
            render.contains("permissionDockCards.prepend(card)"),
            "a new ask must stack newest-first in the dock"
        );
        assert!(
            !render.contains("streamContainer.appendChild(card)"),
            "the ask must not be appended to the transcript"
        );
        // One card per prompt id still reconciles through the DOM id.
        assert!(
            render.contains("document.getElementById(`perm-${permId}`)"),
            "the prompt-id reconciliation is gone - a replayed ask could duplicate"
        );
        // The announced alert and the pending marker the badge jumps to.
        assert!(render.contains("setAttribute('role', 'alert')"), "the ask is no longer announced");
        assert!(
            render.contains("setAttribute('data-pending', '1')"),
            "the pending marker is gone"
        );
        assert!(
            render.contains("markPendingPermission(permId, tool)"),
            "the pending badge is no longer re-armed"
        );
        for family in ["btn-danger", "btn-primary", "btn-secondary"] {
            assert!(render.contains(family), "the ask lost its {family} action");
        }
        assert!(
            render.contains("data-perm-always=\"1\""),
            "the always-allow action is gone"
        );

        // The decision still POSTs and the timeout label still names the
        // engine's wait, from the one constant the page was configured with.
        assert!(
            js.contains("/api/permissions/${permId}/decision"),
            "the decision POST is gone"
        );
        let decision = js_function(js, "updatePermissionPromptDecision");
        assert!(
            decision.contains("clearPendingPermission(permId)"),
            "answering must clear the pending count"
        );
        assert!(
            decision.contains("recordPermissionOutcome("),
            "the outcome must reach the transcript"
        );
        let record = js_function(js, "recordPermissionOutcome");
        assert!(
            record.contains("permissionOutcomeLabel("),
            "the outcome no longer comes from the shared label helper"
        );
        assert!(
            record.contains("buildPermissionRecordLine("),
            "the transcript record no longer uses the shared record builder"
        );
        let outcome_label = js_function(js, "permissionOutcomeLabel");
        assert!(
            outcome_label.contains("permissionTimeoutSecs"),
            "the timeout label must name the engine's wait, not a hardcoded number"
        );

        // The ask is ONE row: the action, the payload chevron and the three
        // decisions share the head container - no hint line above them.
        assert!(
            render.contains("Agent request"),
            "the ask does not name itself as an agent request"
        );
        assert!(
            !render.contains("Request permission for"),
            "the old request-permission wording survived"
        );
        assert!(
            !render.contains("permission-card-hint"),
            "the hint line is back - the action already names the call"
        );
        assert!(
            !html.contains("Waiting for approval") && !js.contains("Waiting for approval"),
            "the dock headline is back"
        );
        assert!(
            render.contains("permissionActionText(tool, args)"),
            "the action is not derived from the tool and its argument"
        );
        let head = render.find("<div class=\"permission-card-head\">").expect("no ask row");
        let actions = render.find("permission-card-actions").expect("no decisions");
        let args_pre = render.find("permission-card-args").expect("no payload box");
        assert!(
            head < actions && actions < args_pre,
            "the decisions left the ask row"
        );
        assert!(
            !render.contains("the agent is paused"),
            "the pause clause is back on the card"
        );
        // The payload is one chevron away - collapsed by default, escaped,
        // pretty-printed, and still the full box.
        assert!(
            render.contains("class=\"permission-card-expander\" aria-expanded=\"false\""),
            "the payload has no collapsed chevron"
        );
        assert!(
            render.contains("aria-controls=\"perm-args-${permId}\""),
            "the chevron controls nothing"
        );
        assert!(
            render.contains("JSON.stringify(argsObject, null, 2)"),
            "the disclosure is not the pretty-printed payload"
        );
        assert!(
            render.contains("escapeHtml(prettyJson)"),
            "the payload is injected unescaped"
        );
        assert!(
            render.find("escapeHtml(prettyJson)").unwrap_or(0) > args_pre,
            "the escaped payload is not the one inside the args box"
        );
        assert!(
            !render.contains("formatBytes("),
            "the arguments byte count is back"
        );
        // One decision per action: each of the three buttons names this card's
        // own perm id once, so answering one answers one.
        assert_eq!(
            render.matches("data-perm-id=\"${permId}\"").count(),
            3,
            "the card no longer carries exactly one decision per action"
        );
        let actions_rule = rule_block(css, ".permission-card-actions {");
        assert!(
            actions_rule.contains("margin-left: auto"),
            "the decisions are not right-aligned on the ask row"
        );
        let expander = rule_block(css, ".permission-card-expander {");
        assert!(
            expander.contains("cursor: pointer") && expander.contains("background: none"),
            "the payload chevron is not a small inline toggle"
        );
        let args_box = rule_block(css, ".permission-card-args {");
        for needle in ["white-space: pre-wrap", "overflow-wrap: anywhere", "overflow: auto", "max-height"] {
            assert!(
                args_box.contains(needle),
                "the full-payload box cannot wrap/scroll: it is missing `{needle}`"
            );
        }

        // The stylesheet still bounds the dock so it cannot cover the
        // composer it sits on.
        let dock_rule = rule_block(css, ".permission-dock {");
        assert!(dock_rule.contains("max-height"), "the dock is unbounded");
        assert!(
            dock_rule.contains("overflow-y: auto"),
            "the dock cannot scroll itself, so it would grow over the composer"
        );
    }

    /// A routed skill is thinking, not an announcement: the SystemCommand path
    /// folds it into the activity group as ONE line (updated in place) and
    /// never paints a banner row. An explicit /slash command keeps its banner.
    #[test]
    fn a_routed_skill_folds_into_the_activity_group() {
        let js = include_str!("web/static/app.js");

        let auto = js_function(js, "isAutoRoutedSkill");
        assert!(
            auto.contains("AUTO_ROUTED_SKILL_MARKER"),
            "the router marker is not read from the args"
        );
        assert!(
            !auto.contains("startsWith('auto')"),
            "the marker is still guessed from free text - an explicit /code auto ... would fold"
        );
        assert!(
            !auto.contains("icon"),
            "the marker is still inferred from the icon, which an explicit skill command also carries"
        );
        // The web's copy of the token is the same one the router writes.
        assert!(
            js.contains(&format!(
                "const AUTO_ROUTED_SKILL_MARKER = '{}';",
                crate::state::AUTO_ROUTED_SKILL_MARKER
            )),
            "app.js and AUTO_ROUTED_SKILL_MARKER disagree about the router token"
        );

        let line = js_function(js, "renderRoutedSkillLine");
        assert!(line.contains("ensureActivityGroup("), "the routed line has no activity group");
        assert!(line.contains(".ag-activity-steps"), "the routed line is not inside the group's steps");
        let lookup = line
            .find("querySelector('.ag-skill-line')")
            .expect("the routed line is never looked up");
        let create = line.find("createElement('div')").expect("the routed line is never created");
        assert!(
            lookup < create,
            "a second row is minted per skill instead of updating the one line"
        );
        assert!(
            line.contains("refreshActivityGroupSummary("),
            "the group summary never counts the routed line"
        );

        let route = js_function(js, "renderSystemCommandEvent");
        let routed = route.find("renderRoutedSkillLine(").expect("the routed branch is gone");
        let banner = route.find("renderSystemCommandBanner(").expect("the explicit branch is gone");
        assert!(routed < banner, "a routed skill still falls through to a banner");

        // The handler is the only caller and seals the group only when a
        // banner was really painted.
        assert!(
            js.contains("if (renderSystemCommandEvent(data, isReplay)) sealActivityGroup(isReplay);"),
            "the SystemCommand path seals the group a routed skill just folded into"
        );
    }

    /// The skills dry run read `activeSessionId`, which is declared nowhere
    /// (the session variable is `currentSessionId`), so every Test
    /// Auto-Apply click threw a ReferenceError before the fetch and surfaced
    /// as "Routing check failed". The dry run now passes the active session
    /// and says a match is OFFERED, not applied - the router hints and the
    /// model reads via `read_skill`.
    #[test]
    fn the_skill_route_dry_run_uses_the_declared_session_variable() {
        let js = include_str!("web/static/app.js");
        assert!(
            !js.contains("activeSessionId"),
            "app.js still reads the undeclared activeSessionId"
        );
        let dry_run = js_function(js, "runSkillRouteDryRun");
        assert!(
            dry_run.contains("session_id: currentSessionId || undefined"),
            "the dry run must scope itself to the active session: {dry_run}"
        );
        assert!(
            dry_run.contains("reads it via read_skill if it fits"),
            "the result text must say the match is offered, not auto-applied: {dry_run}"
        );
        assert!(
            !dry_run.contains("Will auto-apply"),
            "the old auto-apply wording survived: {dry_run}"
        );
    }

    /// A worker is openable from every place it appears, and the panel it
    /// opens carries the whole conversation: header, task, timeline, result
    /// and one message box that posts to that worker.
    #[test]
    fn the_worker_conversation_is_reachable_and_complete() {
        let js = include_str!("web/static/app.js");
        let html = include_str!("web/static/index.html");
        let css = include_str!("web/static/style.css");

        // Every member row is a real button, and it opens the worker.
        let rows = js_function(js, "appendSwarmMemberRow");
        assert!(
            rows.contains("document.createElement('button')"),
            "member rows are still divs with a click handler"
        );
        assert!(rows.contains("openWorkerConversation("), "a member row does not open the conversation");

        // Graph nodes carry the keyboard contract too.
        assert!(js.contains("tabindex=\"0\" role=\"button\""), "graph nodes are not keyboard reachable");

        // Opening hits the endpoint for that worker.
        let open = js_function(js, "openWorkerConversation");
        assert!(open.contains("loadWorkerConversation("), "opening does not load the conversation");
        let load = js_function(js, "loadWorkerConversation");
        assert!(load.contains("/subagents/"), "the panel does not read the worker endpoint");

        // Closing hands focus back.
        let close = js_function(js, "closeWorkerConversation");
        assert!(close.contains("target.focus()"), "closing does not return focus");

        // The state ladder covers the required states.
        let state = js_function(js, "workerConversationState");
        for word in ["Blocked", "Failed", "Done", "Running"] {
            assert!(state.contains(word), "the worker states have no {word}");
        }

        // The message box posts to the worker, not to the whole board.
        let send = js_function(js, "sendWorkerPanelMessage");
        assert!(send.contains("/swarm/post"), "the message box does not post to the board");
        assert!(send.contains("target: subId"), "the message is not addressed to the worker");

        // Live: both event paths append while it is open.
        let update = js_function(js, "handleSubagentUpdate");
        assert!(update.contains("appendWorkerPanelUpdate("), "updates do not reach the open panel");
        let board = js_function(js, "addSwarmBoardMessage");
        assert!(board.contains("appendWorkerPanelBoardMessage("), "board posts do not reach the open panel");

        // The markup exists, with every id the JS binds.
        for id in [
            "worker-panel-modal",
            "worker-panel-title",
            "worker-panel-subtitle",
            "worker-panel-status",
            "worker-panel-task",
            "worker-panel-timeline",
            "worker-panel-result",
            "worker-panel-footer",
            "worker-panel-input",
            "btn-worker-panel-send",
            "btn-worker-panel-close",
            "swarm-task-strip",
        ] {
            assert!(html.contains(&format!("id=\"{id}\"")), "index.html has no #{id}");
        }

        // The panel is styled from the token scale, and its timeline scrolls.
        assert!(rule_block(css, ".swarm-member-open {").contains("background: none"));
        assert!(rule_block(css, ".worker-panel-timeline {").contains("overflow-y: auto"));
    }

    /// The specialist layer is gone from Orchestrator settings: the profiles
    /// editor wrote `subagent_profiles` (and the removed `subagent_mode`) back
    /// to server fields that no longer exist, so the page must not render,
    /// draft or save them. The controls that remain - enable, models, RSI
    /// toggle, stall monitor, webhook, prompt - are still bound: removing the
    /// editor must not take them with it.
    #[test]
    fn the_orchestrator_page_keeps_its_controls_and_drops_the_profiles_editor() {
        let js = include_str!("web/static/app.js");
        let html = include_str!("web/static/index.html");

        // `subagent_model` is a different, live key whose text starts with
        // the removed `subagent_mode`, so the mode is matched with a guard.
        let names_removed_mode = |text: &str| {
            text.match_indices("subagent_mode")
                .any(|(i, _)| !text[i..].starts_with("subagent_model"))
        };
        assert!(!names_removed_mode(js), "app.js still wires the removed subagent_mode");
        assert!(!names_removed_mode(html), "index.html still renders the removed subagent_mode");
        for gone in [
            "subagent_profiles",
            "data-subagent-mode",
            "btn-add-subagent-profile",
            "subagent-profiles-container",
            "subagent-profile-card",
            "renderSubagentProfiles",
            "addSubagentProfile",
            "syncSubagentStrategyVisibility",
        ] {
            assert!(!js.contains(gone), "app.js still wires the removed profiles editor ({gone})");
        }
        for gone in [
            "subagent_profiles",
            "data-subagent-mode",
            "btn-add-subagent-profile",
            "subagent-profiles-container",
            "orch-multi-subagent-panel",
        ] {
            assert!(!html.contains(gone), "index.html still renders the removed profiles editor ({gone})");
        }

        let save = js_function(js, "saveOrchestratorConfig");
        assert!(!save.contains("subagent_profiles"), "the save still writes subagent_profiles back");
        assert!(!save.contains("subagent_mode:"), "the save still writes the removed subagent_mode");
        for kept in [
            "subagent_model",
            "subagent_provider_id",
            "subagent_thinking_effort",
            "subagent_server_id",
            "system_prompt",
        ] {
            assert!(save.contains(kept), "the save dropped the remaining subagent default ({kept})");
        }

        let sync = js_function(js, "syncOrchestratorControls");
        for kept in [
            "orchEnabled",
            "orchRsiAutoSwarm",
            "stallMonitorEnabled",
            "stallMonitorModel",
            "cfgDiscordWebhook",
            "orchSystemPrompt",
            "orchSubagentServer",
        ] {
            assert!(sync.contains(kept), "syncOrchestratorControls no longer binds {kept}");
        }

        // Every remaining control still exists in the markup the JS binds.
        for id in [
            "orch-enabled",
            "btn-orch-model-picker",
            "btn-subagent-model-picker",
            "orch-subagent-effort",
            "orch-subagent-server",
            "orch-rsi-auto-swarm",
            "stall-monitor-enabled",
            "stall-monitor-model",
            "cfg-discord-webhook",
            "orch-system-prompt",
            "btn-save-orchestrator",
        ] {
            assert!(html.contains(&format!("id=\"{id}\"")), "index.html has no #{id}");
        }
    }

    /// The specialist layer is gone from the swarm surfaces: a worker is a row
    /// of role/status/model and the board carries job tags, so no render path
    /// may still read a specialist field. The positive halves pin what the
    /// rows and the worker subtitle must keep showing.
    #[test]
    fn swarm_surfaces_render_workers_by_role_not_specialist() {
        let js = include_str!("web/static/app.js");
        let html = include_str!("web/static/index.html");
        let css = include_str!("web/static/style.css");

        assert!(!js.contains("sessionSwarmSpecialists"), "the specialists store is back");
        assert!(!js.contains("data.specialists"), "the state loader still reads a specialists list");
        for builder in [
            "fetchSessionSwarmState",
            "renderInspectorSwarmTags",
            "buildMemberRowHtml",
            "renderInspectorSwarm",
            "renderWorkerPanel",
            "renderInspectorBoard",
            "handleSubagentSpawned",
            "handleSubagentUpdate",
            "handleSubagentCompleted",
        ] {
            let body = js_function(js, builder);
            assert!(!body.contains("specialist"), "{builder} still renders a specialist");
        }

        let row = js_function(js, "buildMemberRowHtml");
        for kept in ["member.role", "member.task", "modelShort", "member.job_tag"] {
            assert!(row.contains(kept), "the member row dropped {kept}");
        }
        let panel = js_function(js, "renderWorkerPanel");
        for kept in ["info.role", "info.model", "info.job_tag"] {
            assert!(panel.contains(kept), "the worker subtitle dropped {kept}");
        }

        assert!(!html.contains("inspector-swarm-specialists"), "index.html still has the specialists strip");
        assert!(!html.contains(">Specialists<"), "index.html still labels a specialists list");
        assert!(!css.contains(".specialist"), "style.css still styles a specialist tag");
        assert!(!css.contains("subagent-profile"), "style.css still styles the profiles editor");
    }

    /// The progress row pulses with ONE dot - the same single dot the
    /// reasoning accordion and status pill already used - not a row of
    /// three that read as an oversized ellipsis box.
    #[test]
    fn the_progress_row_pulses_with_one_dot() {
        let js = include_str!("web/static/app.js");
        let row = js_function(js, "renderProgressRow");
        assert_eq!(
            row.matches("pulse-dot").count(),
            1,
            "the progress row must emit exactly one pulse dot: {row}"
        );
        let css = include_str!("web/static/style.css");
        assert!(
            !css.contains(".msg-progress .pulse-dot:nth-child"),
            "the row still staggers dots that no longer exist"
        );
        assert!(
            rule_block(css, ".pulse-dot {").contains("width: 6px"),
            "the single dot is not the standard pulse dot"
        );
    }

    /// The worker panel renders its recorded event log with the main
    /// viewer's components - the SAME builders, factored out of the main
    /// renderers - and falls back to the labeled digest timeline when a
    /// worker has no log.
    #[test]
    fn the_worker_panel_renders_the_recorded_event_log_like_the_main_viewer() {
        let js = include_str!("web/static/app.js");
        let css = include_str!("web/static/style.css");

        // Loading keeps the additive log beside the digest messages.
        let load = js_function(js, "loadWorkerConversation");
        assert!(load.contains("data.events"), "the panel never reads the recorded log");
        assert!(load.contains("mergeWorkerEventTimeline("), "the log is never merged with board posts");
        assert!(load.contains("eventsMode"), "the panel never records which timeline it shows");

        // Board posts interleave by their seq anchors, consumed once.
        let merge = js_function(js, "mergeWorkerEventTimeline");
        assert!(merge.contains("SwarmBoardMessage"), "board anchors are not found in the log");
        assert!(merge.contains("consumed"), "anchored board posts would render twice");

        // The event timeline is built from the shared main-viewer builders.
        let render = js_function(js, "renderWorkerEventTimeline");
        for builder in [
            "buildUserMessageBubble(",
            "buildReasoningAccordion(",
            "buildToolCardElement(",
            "applyToolCallResultToCard(",
            "buildAssistantMessageBubble(",
            "setAssistantBubbleRaw(",
            "buildSystemNoticeCard(",
            "buildPermissionRecordLine(",
            "buildWorkerMsgElement(",
        ] {
            assert!(render.contains(builder), "the worker timeline does not use {builder}");
        }
        for event_type in [
            "'UserMessage'",
            "'ThoughtDelta'",
            "'MessageDelta'",
            "'ToolCallStarted'",
            "'ToolCallFinished'",
            "'Warning'",
            "'Error'",
        ] {
            assert!(render.contains(event_type), "the worker timeline never renders {event_type}");
        }

        // And the main renderers really use those same builders: one
        // renderer, factored - not a drifting second copy.
        assert!(js_function(js, "appendUserMessage").contains("buildUserMessageBubble("));
        assert!(js_function(js, "appendReasoningDelta").contains("buildReasoningAccordion("));
        assert!(js_function(js, "appendMessageDelta").contains("buildAssistantMessageBubble("));
        assert!(js_function(js, "appendToolCall").contains("buildToolCardElement("));
        assert!(js_function(js, "updateToolCallResult").contains("applyToolCallResultToCard("));
        assert!(js_function(js, "appendSystemError").contains("buildSystemNoticeCard("));
        assert!(js_function(js, "recordPermissionOutcome").contains("buildPermissionRecordLine("));

        // Escaping follows the main viewer everywhere worker/peer text lands.
        assert!(js_function(js, "buildUserMessageBubble").contains("escapeHtml(text)"));
        assert!(js_function(js, "buildSystemNoticeCard").contains("escapeHtml(msg)"));
        assert!(
            js_function(js, "buildWorkerMsgElement").contains("formatSwarmBoardHtml("),
            "board posts are not escaped/formatted as board HTML"
        );
        assert!(js_function(js, "setAssistantBubbleRaw").contains("renderMarkdown("));

        // Fallback honesty: no log means the digest timeline, labeled.
        let panel = js_function(js, "renderWorkerPanel");
        assert!(panel.contains("eventsMode"), "the panel has no events branch");
        assert!(panel.contains("activity digest"), "the fallback is not labeled");
        assert!(panel.contains("recorded event log"), "the events mode is not labeled");
        assert!(panel.contains("buildWorkerMsgElement("), "the digest fallback lost its rows");
        assert!(css.contains(".worker-panel-mode"), "the mode label has no style");
    }

    /// Live digest chunks merge into the open thought/message block -
    /// the forwarder's 180-char flush is not a new row - and tool
    /// start/done open and complete one card by order.
    #[test]
    fn live_worker_chunks_merge_into_the_open_block() {
        let js = include_str!("web/static/app.js");
        let append = js_function(js, "appendWorkerPanelUpdate");
        assert!(append.contains("eventsMode"), "live updates ignore the events timeline");
        assert!(append.contains("appendWorkerLiveUpdate("), "live updates do not merge into the timeline");

        let live = js_function(js, "appendWorkerLiveUpdate");
        assert!(
            live.contains("lastEvent.data.delta += content"),
            "chunks still mint a row per flush"
        );
        assert!(live.contains("'thought'") && live.contains("'message'"), "a chunk kind lost its merge");
        assert!(live.contains("kind: 'live-tool'"), "tool starts open no live card");
        assert!(live.contains("!item.done"), "tool_done does not find the open card");
        assert!(live.contains("open.done = true"), "tool_done does not complete the card");
        assert!(
            live.contains("parseLiveToolStart(") && live.contains("parseLiveToolDone("),
            "digest lines are not parsed"
        );
    }

    /// One composer button, and its glyph is the state: a square while a turn
    /// runs with an empty composer. The second circular button it replaced is
    /// gone from the markup, but the stop handler survives behind the one
    /// click dispatch.
    #[test]
    fn the_composer_button_is_a_square_while_a_turn_runs() {
        let html = include_str!("web/static/index.html");
        let js = include_str!("web/static/app.js");
        assert_eq!(
            html.matches("id=\"btn-submit\"").count(),
            1,
            "the composer must carry exactly one action button"
        );
        assert!(
            !html.contains("id=\"btn-stop-prompt\""),
            "the separate stop button is back - the composer is one control"
        );
        let state = js_function(js, "composerActionIsStop");
        assert!(state.contains("isMainSessionRunning"), "the square ignores whether a turn runs");
        assert!(state.contains("composerHasDraft"), "the square ignores the draft");
        let draft = js_function(js, "composerHasDraft");
        assert!(draft.contains("taskInput.value.trim()"), "typing does not count as a draft");
        assert!(draft.contains("stagedAttachments.length"), "a staged file does not count as a draft");
        let paint = js_function(js, "paintComposerActionButton");
        assert!(paint.contains("COMPOSER_STOP_GLYPH"), "the running state paints no square");
        assert!(paint.contains("'Stop the turn'"), "the running state has no accessible name");
        assert!(paint.contains("'btn-danger'"), "the square is not the danger fill");
    }

    /// Typing during a turn replaces Stop with the Steer/Queue pill: the
    /// input listener repaints it, so a queued or steered message is never
    /// hidden behind the stop square - and clearing the draft brings the
    /// square back, because Stop is gated on the empty composer.
    #[test]
    fn typing_during_a_turn_puts_the_button_in_steer_queue_state() {
        let js = include_str!("web/static/app.js");
        let at = js
            .find("taskInput.addEventListener('input'")
            .expect("app.js has no input listener");
        let rest = &js[at..];
        let end = rest.find("});").map(|i| i + 3).unwrap_or(rest.len());
        let listener = &rest[..end];
        assert!(
            listener.contains("updateSubmitButtonState()"),
            "typing does not repaint the button: {listener}"
        );
        let paint = js_function(js, "paintComposerActionButton");
        assert!(paint.contains("composerActionIsSteerQueue()"), "the draft state is not a state of its own");
        assert!(
            paint.contains("stop ? 'stop' : steerQueue"),
            "an empty composer while running must fall back to Stop, not the pill"
        );
        let steer_queue = js_function(js, "composerActionIsSteerQueue");
        assert!(
            steer_queue.contains("isMainSessionRunning && composerHasDraft()"),
            "the pill must need a running turn AND a draft"
        );
        let stop = js_function(js, "composerActionIsStop");
        assert!(stop.contains("!composerHasDraft()"), "clearing the draft must restore Stop");
        assert!(paint.contains("COMPOSER_SEND_GLYPH"), "the draft state has no arrow");
        assert!(paint.contains("composer-action-label"), "the draft state has no word");
        assert!(paint.contains("'Steer running agent'"), "steer has no accessible name");
        assert!(paint.contains("'Queue prompt for next turn'"), "queue has no accessible name");
    }

    /// Idle is the arrow: the square needs a running turn, so an idle composer
    /// always shows Send.
    #[test]
    fn an_idle_composer_shows_the_send_arrow() {
        let js = include_str!("web/static/app.js");
        let state = js_function(js, "composerActionIsStop");
        let running = state.find("isMainSessionRunning").expect("no running check");
        let draft = state.find("composerHasDraft").expect("no draft check");
        assert!(running < draft, "the square must be gated on the turn first");
        assert!(state.contains("&&"), "the square must need BOTH conditions");
        assert!(
            !state.contains("||"),
            "idle or empty alone must never paint the square"
        );
    }

    /// The one click dispatches by state: Stop while the square shows, and
    /// the shared submit path otherwise - idle Send and the mid-turn
    /// Steer/Queue pill both reach handlePromptSubmit, which honours the
    /// send mode. The paint names all three states, and only Stop may
    /// escape the readiness gate.
    #[test]
    fn the_composer_button_dispatches_stop_or_send_by_state() {
        let js = include_str!("web/static/app.js");
        let click = js_function(js, "handleComposerActionClick");
        let stop = click.find("stopActiveSession()").expect("the square never stops the turn");
        let send = click.find("handlePromptSubmit()").expect("the arrow never sends");
        assert!(stop < send, "the stop branch must come first");
        assert!(click.contains("composerActionIsStop()"), "the dispatch guesses the state");
        assert!(
            js.contains("btnSubmit.addEventListener('click', handleComposerActionClick)"),
            "the dispatch is not bound to the button"
        );
        let paint = js_function(js, "paintComposerActionButton");
        assert!(paint.contains("'stop'"), "the Stop state has no dataset action");
        assert!(paint.contains("'steerqueue'"), "the Steer/Queue state has no dataset action");
        assert!(paint.contains("'send'"), "the Send state has no dataset action");
        assert!(
            paint.contains("btnSubmit.disabled = !stop && !ready"),
            "Stop must never be disabled, and the send states must stay readiness-gated"
        );
        // Both old handlers are still defined and intact.
        assert!(js.contains("async function stopActiveSession()"));
        assert!(js.contains("async function handlePromptSubmit()"));
    }

    /// Running with an empty composer never shows a Steer/Queue word: the
    /// only labelled content in the paint is inside the steerQueue branch,
    /// and that branch needs a draft the stop state has already excluded.
    #[test]
    fn a_running_empty_composer_shows_no_steer_or_queue_label() {
        let js = include_str!("web/static/app.js");
        let paint = js_function(js, "paintComposerActionButton");
        assert_eq!(
            paint.matches("composer-action-label").count(),
            1,
            "the label must exist in exactly one branch"
        );
        let label = paint.find("composer-action-label").expect("no label branch");
        let branch = paint.find("steerQueue\n").expect("no steerQueue branch");
        assert!(branch < label, "the label sits outside the steerQueue branch");
        let stop_glyph = paint.find("COMPOSER_STOP_GLYPH").expect("no stop glyph");
        assert!(stop_glyph < label, "the square must be painted before the pill branch");
    }

    /// The pill's word follows the send mode: Steer in steer mode, Queue in
    /// queue mode - in the visible label, the accessible name and the title
    /// (which keeps the Esc escape hatch). Toggling the mode mid-draft must
    /// repaint, so the painted key carries the mode even though the dataset
    /// action stays "steerqueue".
    #[test]
    fn steer_mode_labels_the_button_steer_and_queue_mode_labels_it_queue() {
        let js = include_str!("web/static/app.js");
        let css = include_str!("web/static/style.css");
        let paint = js_function(js, "paintComposerActionButton");
        assert!(
            paint.contains("activeSendMode === 'steer' ? 'Steer' : 'Queue'"),
            "the visible word does not follow the send mode"
        );
        assert!(paint.contains("'Steer running agent'"), "steer has no accessible name");
        assert!(paint.contains("'Queue prompt for next turn'"), "queue has no accessible name");
        assert!(
            paint.contains("(Enter) · Esc stops the turn"),
            "the pill title must keep the Esc escape hatch"
        );
        assert!(
            paint.contains("composerPaintedAction !== paintedKey") && paint.contains("activeSendMode"),
            "toggling the mode mid-draft must repaint the word"
        );
        assert!(paint.contains("'btn-pill'"), "the pill must take the pill radius, not stay a circle");
        let pill = rule_block(css, "#btn-submit.composer-steerqueue {");
        assert!(pill.contains("width: auto"), "the pill must size to its word");
        assert!(pill.contains("height: 30px"), "the pill must keep the circle's height");
    }

    /// Idle with a draft is still Send, not the pill: the Steer/Queue state
    /// needs a running turn, so the dataset falls through to "send".
    #[test]
    fn an_idle_composer_with_a_draft_is_send_not_steerqueue() {
        let js = include_str!("web/static/app.js");
        let steer_queue = js_function(js, "composerActionIsSteerQueue");
        assert!(
            steer_queue.contains("isMainSessionRunning && composerHasDraft()"),
            "the pill must not fire while idle"
        );
        let paint = js_function(js, "paintComposerActionButton");
        assert!(
            paint.contains("steerQueue ? 'steerqueue' : 'send'"),
            "idle must fall through to the send action"
        );
    }

    /// With a draft the single button is the Steer/Queue pill - a steer must
    /// be sendable - so a running turn keeps a second stop affordance that
    /// does not depend on the draft: Esc in the composer.
    #[test]
    fn escape_stops_a_running_turn_without_discarding_the_draft() {
        let js = include_str!("web/static/app.js");
        let keys = js_function(js, "handleTaskInputKeydown");
        let esc = keys
            .find("e.key === 'Escape' && isMainSessionRunning")
            .expect("Esc is not a stop while a turn runs");
        let arm = &keys[esc..];
        assert!(
            arm.find("stopActiveSession()").is_some(),
            "Esc does not reach the stop path"
        );
        assert!(
            !arm.contains("taskInput.value = ''"),
            "the Esc stop discards the draft it should preserve"
        );
        // The button still sends the draft: the stop is the second path, not a
        // reversal of the send state.
        let state = js_function(js, "composerActionIsStop");
        assert!(
            state.contains("isMainSessionRunning && !composerHasDraft()"),
            "the button no longer lets a mid-turn draft send"
        );
    }

    /// The Working row names the attachments the turn carries, using the same
    /// @ names the mention picker offers, bounded to two plus "+N", and clears
    /// with the row.
    #[test]
    fn the_working_row_names_the_turn_attachments() {
        let js = include_str!("web/static/app.js");
        let names = js_function(js, "stagedAttachmentMentionNames");
        assert!(
            names.contains("getStagedAttachmentMentionOptions()"),
            "the row invented a second attachment naming rule"
        );
        let bounded = js_function(js, "formatTurnAttachmentNames");
        assert!(bounded.contains("slice(0, max)"), "the names are not bounded");
        assert!(
            bounded.contains("+${unique.length - max}"),
            "the overflow is not counted as +N"
        );
        let row = js_function(js, "renderProgressRow");
        assert!(row.contains("activeTurnAttachmentNames"), "the row ignores the turn's files");
        assert!(row.contains("msg-progress-attachments"), "the names have no place in the row");
        let remember = js_function(js, "setActiveTurnAttachments");
        assert!(remember.contains("renderProgressRow()"), "a steer does not repaint the row");
        // A steer ADDS to the turn's names; an empty steer must not erase them.
        let append = js_function(js, "appendActiveTurnAttachments");
        assert!(
            append.contains("activeTurnAttachmentNames, ...add"),
            "a steer replaces the turn's names instead of appending"
        );
        assert!(append.contains("add.length === 0"), "an empty steer still rewrites the set");
        assert!(
            js.contains("appendActiveTurnAttachments(attachmentMentionNames)"),
            "the steer path does not append its names"
        );
        // The row is not the owner: the first reasoning/message delta clears the
        // row (modelOutputStarted) while the turn continues, so the names must
        // not be cleared there. Only the real boundaries clear them.
        let clear = js_function(js, "clearProgressIndicator");
        assert!(
            !clear.contains("activeTurnAttachmentNames = []"),
            "the first output delta clears the turn's names"
        );
        let boundary = js_function(js, "clearActiveTurnAttachments");
        assert!(boundary.contains("activeTurnAttachmentNames = []"), "nothing clears the names");
        for end in ["finishSession", "replayHistoryEvents", "finalizeOrphanedStreamStates"] {
            assert!(
                js_function(js, end).contains("clearActiveTurnAttachments()"),
                "{end} is a turn boundary but keeps the names"
            );
        }
        assert!(
            js_function(js, "stopActiveSession").contains("clearActiveTurnAttachments()"),
            "a stop keeps the names"
        );
        // A queued prompt that later starts gets its names from the server's
        // own UserMessage, not from the composer that queued it.
        assert!(
            js.contains("setActiveTurnAttachments(atts.map(a => a && a.name).filter(Boolean))"),
            "the UserMessage event does not set the turn's names"
        );
        // The names are captured before the composer is cleared.
        let submit = js_function(js, "submitPromptText");
        let capture = submit.find("attachmentMentionNames").expect("the send never captures names");
        let clear_input = submit
            .find("clearStagedAttachments()")
            .expect("the send never clears the composer");
        assert!(capture < clear_input, "the names are read after the staged set is gone");
    }

    /// Every split is one separator with the full keyboard/ARIA contract, and
    /// the stored value round-trips through localStorage and is clamped on
    /// read.
    #[test]
    fn resize_splits_persist_and_clamp() {
        let html = include_str!("web/static/index.html");
        let js = include_str!("web/static/app.js");
        let css = include_str!("web/static/style.css");

        for (id, orientation) in [
            ("sidebar-resize-handle", "vertical"),
            ("inspector-resize-handle", "vertical"),
            ("files-resize-handle", "horizontal"),
            ("composer-resize-handle", "horizontal"),
        ] {
            let at = html
                .find(&format!("id=\"{id}\""))
                .unwrap_or_else(|| panic!("index.html has no #{id}"));
            let open = html[..at].rfind('<').expect("a tag opens");
            let close = at + html[at..].find('>').expect("the tag closes");
            let tag = &html[open..=close];
            assert!(tag.contains("role=\"separator\""), "#{id} is not a separator");
            assert!(
                tag.contains(&format!("aria-orientation=\"{orientation}\"")),
                "#{id} has the wrong orientation"
            );
            assert!(tag.contains("tabindex=\"0\""), "#{id} cannot take keyboard focus");
        }

        let reader = js_function(js, "readStoredResize");
        assert!(reader.contains("localStorage.getItem(key)"), "sizes are not read back");
        let writer = js_function(js, "writeStoredResize");
        assert!(writer.contains("localStorage.setItem(key"), "sizes are never persisted");
        let clamp = js_function(js, "clampResizeValue");
        assert!(
            clamp.contains("Math.min(max") && clamp.contains("Math.max(min"),
            "values are not clamped"
        );
        let maker = js_function(js, "makeResizableSplit");
        assert!(
            maker.contains("clampResizeValue(stored === null ? resolveDefaultValue() : stored, min, maxValue())"),
            "a stored value is not clamped on read"
        );
        assert!(
            maker.contains("typeof defaultValue === 'function'"),
            "a tiered default (the sidebar) cannot be resolved"
        );
        assert!(maker.contains("writeStoredResize(key, value)"), "a drag is not persisted");
        assert!(
            maker.contains("handle.addEventListener('keydown'"),
            "the separator ignores the keyboard"
        );
        assert!(
            maker.contains("'ArrowLeft'") && maker.contains("'ArrowRight'"),
            "the arrows do not move it"
        );
        assert!(
            maker.contains("handle.addEventListener('dblclick'"),
            "double-click does not reset"
        );
        assert!(maker.contains("setValue(resolveDefaultValue(), true)"), "double-click does not reset to the default");
        // No stored value: the separator starts from the pane's MEASURED size.
        // The stylesheet tiers the inspector (380/420/460), so a fixed default
        // made aria-valuenow and the first drag disagree with the screen.
        assert!(
            maker.contains("typeof measure"),
            "the split never measures the pane it controls"
        );
        assert!(
            maker.contains("setValue(size, false)"),
            "the measured seed does not go through the clamp"
        );
        let pointer_at = maker
            .find("handle.addEventListener('pointerdown'")
            .expect("no pointerdown");
        let pointer = &maker[pointer_at..];
        let seed_at = pointer.find("seedFromMeasurement();").expect("a drag never seeds");
        let baseline = pointer.find("dragValue = value;").expect("no drag baseline");
        assert!(
            seed_at < baseline,
            "the drag baseline is taken before the measured seed, so the first move jumps"
        );
        let init = js_function(js, "initResizablePanels");
        assert!(
            init.contains("getBoundingClientRect().width"),
            "the inspector width is never measured"
        );
        assert!(
            init.contains("seedFromMeasurement"),
            "the open transition never re-seeds a pane that was collapsed at boot"
        );
        for key in [
            "harness.resize.sidebarWidth",
            "harness.resize.inspectorWidth",
            "harness.resize.filesTree",
            "harness.resize.composerHeight",
        ] {
            assert!(js.contains(key), "no persistence key for {key}");
        }

        let horizontal = rule_block(css, ".resize-handle-h {");
        assert!(horizontal.contains("height: 6px"), "the horizontal hit area is not 6px");
        let vertical = rule_block(css, ".resize-handle-v {");
        assert!(vertical.contains("width: 6px"), "the vertical hit area is not 6px");
        assert!(css.contains(".resize-handle:hover"), "the handle has no hover affordance");
        assert!(css.contains(".resize-handle:focus-visible"), "the handle has no focus affordance");
    }

    /// The overlay layout keeps its own width: at 1024px (and on a phone) the
    /// inspector is a fixed sheet and its handle steps aside, while the base
    /// column reads the persisted variable.
    #[test]
    fn resize_handles_stay_usable_at_1024_and_phone_width() {
        let css = include_str!("web/static/style.css");
        let base = rule_block(css, ".inspector-pane {");
        assert!(base.contains("width: 420px"), "the column lost its base width");
        assert!(
            css.contains("flex-basis: var(--inspector-width, auto)"),
            "the column ignores the stored width"
        );
        let overlay = css_block(css, "@media (max-width: 64em) {");
        assert!(
            overlay.contains(".inspector-pane:not(.collapsed)"),
            "the overlay tier lost its pane rule"
        );
        assert!(
            overlay.contains("width: min(400px, 96vw)"),
            "the overlay sheet no longer caps itself to the viewport"
        );
        assert!(
            overlay.contains(".resize-handle-inspector") && overlay.contains("display: none"),
            "the width handle still fights the overlay sheet at 1024px"
        );
        let phone = css_block(css, "@media (max-width: 52em) {");
        assert!(
            phone.contains("width: 100vw"),
            "the phone tier no longer takes the full width"
        );
    }

    /// The sidebar is the fourth split: same separator contract, persisted
    /// under its own key, clamped 200..420, and its double-click reset is the
    /// CURRENT tier (280/264/236) rather than one frozen number. In CSS the
    /// tiers are only fallbacks, collapsed still wins, and the drawer tier
    /// never reads the variable.
    #[test]
    fn sidebar_width_split_is_draggable_on_desktop_and_tiered_in_css() {
        let html = include_str!("web/static/index.html");
        let js = include_str!("web/static/app.js");
        let css = include_str!("web/static/style.css");

        assert!(
            js.contains("const sidebarResizeHandle = document.getElementById('sidebar-resize-handle')"),
            "the sidebar handle is never captured"
        );
        let handle_at = html.find("id=\"sidebar-resize-handle\"").expect("no sidebar handle in index.html");
        let handle_open = html[..handle_at].rfind('<').expect("the handle tag opens");
        let handle_close = handle_at + html[handle_at..].find('>').expect("the handle tag closes");
        let handle_tag = &html[handle_open..=handle_close];
        for needle in [
            "role=\"separator\"",
            "aria-orientation=\"vertical\"",
            "aria-valuemin=\"200\"",
            "aria-valuemax=\"420\"",
            "aria-valuenow=\"264\"",
            "tabindex=\"0\"",
        ] {
            assert!(handle_tag.contains(needle), "the sidebar handle lacks ({needle}): {handle_tag}");
        }
        let init = js_function(js, "initResizablePanels");
        for needle in [
            "harness.resize.sidebarWidth",
            "min: 200",
            "max: 420",
            "defaultValue: sidebarTierDefault",
            "sidebar.style.setProperty('--sidebar-width'",
            "sidebar.classList.contains('collapsed')",
        ] {
            assert!(init.contains(needle), "the sidebar split lacks ({needle})");
        }
        // The reset follows the viewport tier, exactly as the CSS tiers do.
        for needle in ["(min-width: 120em)", "return 280;", "(max-width: 80em)", "return 236;", "return 264;"] {
            assert!(init.contains(needle), "the sidebar tier default lacks ({needle})");
        }

        let base = rule_block(css, ".sidebar {");
        assert!(
            base.contains("width: var(--sidebar-width, 264px)"),
            "the base tier is not the variable's fallback: {base}"
        );
        assert!(css.contains("width: var(--sidebar-width, 280px)"), "the large tier lost its fallback");
        assert!(css.contains("width: var(--sidebar-width, 236px)"), "the narrow tier lost its fallback");
        let collapsed = rule_block(css, ".sidebar.collapsed:not(.open) {");
        assert!(collapsed.contains("width: 0"), "collapsed no longer wins over the stored width");
        let handle = rule_block(css, ".resize-handle-sidebar {");
        assert!(handle.contains("right: 0"), "the sidebar handle is not on the inner edge");
        let drawer = css_block(css, "@media (max-width: 64em) {");
        assert!(
            drawer.contains("width: min(280px, 86vw)"),
            "the drawer lost its own width"
        );
        assert!(
            !drawer.contains("--sidebar-width"),
            "the drawer tier reads the dragged width"
        );
        assert!(
            drawer.contains(".resize-handle-sidebar"),
            "the sidebar handle still shows in the drawer tier"
        );
    }

    /// Shell heights track the visible viewport (dvh) with vh first for
    /// engines that do not know it, and the shell is 100% wide - 100vw
    /// includes the classic scrollbar and overflows by exactly that much.
    #[test]
    fn shell_heights_use_dvh_with_vh_fallback_and_no_100vw_on_shell() {
        let css = include_str!("web/static/style.css");
        for selector in ["body.dark-theme {", ".app-layout {", ".workspace-shell {", ".modal-backdrop {"] {
            let block = rule_block(css, selector);
            let vh = block.find("height: 100vh;").unwrap_or_else(|| panic!("{selector} lost its vh fallback"));
            let dvh = block.find("height: 100dvh;").unwrap_or_else(|| panic!("{selector} has no dvh line"));
            assert!(vh < dvh, "{selector} declares dvh before its vh fallback");
        }
        for selector in ["body.dark-theme {", ".app-layout {"] {
            let block = rule_block(css, selector);
            assert!(!block.contains("width: 100vw"), "{selector} is still 100vw wide");
            assert!(block.contains("width: 100%;"), "{selector} is not 100% wide");
        }
        let drawer = css_block(css, "@media (max-width: 64em) {");
        let at = drawer.find(".sidebar {").expect("the drawer tier lost its sidebar rule");
        let sidebar = &drawer[at..];
        let vh = sidebar.find("height: 100vh;").expect("the drawer lost its vh fallback");
        let dvh = sidebar.find("height: 100dvh;").expect("the drawer has no dvh line");
        assert!(vh < dvh, "the drawer declares dvh before its vh fallback");
    }

    /// No popover or modal may be wider than the phone it opens on: the
    /// model picker was 348px on a 320px viewport, sidebar clamp or not.
    #[test]
    fn popovers_and_modals_are_capped_to_the_viewport() {
        let css = include_str!("web/static/style.css");
        for selector in [
            ".popover-menu {",
            ".model-picker-popover {",
            ".thinking-effort-submenu {",
            ".ctx-breakdown-popover {",
            ".process-popover {",
            ".attach-menu-popover {",
            ".token-analytics-popover {",
            ".reasoning-popover {",
            ".autocomplete-popover {",
            ".cb-effort-submenu {",
            ".ui-combobox-menu {",
        ] {
            let block = rule_block(css, selector);
            assert!(
                block.contains("calc(100vw - 16px)"),
                "{selector} has no viewport cap: {block}"
            );
        }
        for selector in [
            ".modal-card {",
            ".modal-large {",
            ".settings-hub-card {",
            ".tools-modal-card {",
            ".command-palette-card {",
            ".file-browser-card {",
            ".ui-dialog-card {",
            ".worker-panel-card {",
            ".lightbox-card {",
        ] {
            let block = rule_block(css, selector);
            assert!(
                block.contains("calc(100vw - 32px)"),
                "{selector} has no viewport cap: {block}"
            );
        }
        // The px caps themselves, so a cap that only exists in one tier
        // cannot pass for the whole family.
        for needle in [
            "min(600px, calc(100vw - 32px))",
            "min(640px, calc(100vw - 32px))",
            "min(840px, calc(100vw - 32px))",
            "min(900px, calc(100vw - 32px))",
            "min(940px, calc(100vw - 32px))",
            "min(620px, calc(100vw - 32px))",
            "min(780px, calc(100vw - 32px))",
            "min(440px, calc(100vw - 32px))",
            "min(720px, calc(100vw - 32px))",
        ] {
            assert!(css.contains(needle), "no modal keeps its px cap under ({needle})");
        }
    }

    /// The late phone-audit block is the one that lands at <=64em: the grids
    /// it stacks sit below the first breakpoint block in the file, so only
    /// a rule written after them can win. Tabs scroll sideways, panels
    /// scroll vertically, and wide tables scroll inside their pane.
    #[test]
    fn phone_audit_rules_keep_narrow_viewports_inside_their_panes() {
        let css = include_str!("web/static/style.css");
        let tabs = rule_block(css, ".inspector-tabs {");
        assert!(tabs.contains("overflow-x: auto"), "the inspector tabs clip instead of scrolling");
        let tab = rule_block(css, ".inspector-tab {");
        assert!(tab.contains("flex-shrink: 0"), "a tab squashes instead of scrolling out");
        let panel = rule_block(css, ".inspector-tab-panel {");
        assert!(
            panel.contains("overflow-y: auto") && panel.contains("overscroll-behavior: contain"),
            "the inspector sheet does not scroll internally"
        );
        let at = css.rfind("RESPONSIVE phone audit").expect("the phone audit block is gone");
        let audit = &css[at..];
        for needle in [
            ".runtime-telemetry-strip",
            ".settings-toggles-row",
            ".tools-builder-meta-grid",
            ".ct-http-grid",
            ".ct-field-row",
            ".contract-table-wrap",
            ".browser-split-body",
            ".browser-sidebar",
            ".bc-active",
            ".task-running-indicator",
            ".permission-badge",
            ".top-nav .btn-ghost",
            "min-width: 40px",
            ".toolbar-right",
            ".model-name",
            ".prompt-toolbar .btn-circle",
            ".settings-hub-card",
            ".tools-search-wrap",
            ".browser-table-head .col-date",
            ".standing-goal-banner",
            ".swarm-target-input",
            "#skill-route-test-input",
            "#btn-test-skill-route",
        ] {
            assert!(audit.contains(needle), "the phone audit lacks ({needle})");
        }
    }

    /// Skills route by hint now; nothing applies them. The test button and
    /// its placeholder said otherwise, under the id the handler still uses.
    #[test]
    fn skill_route_test_is_named_for_routing_not_auto_apply() {
        let html = include_str!("web/static/index.html");
        assert!(html.contains(">Test Routing</button>"), "the button is not named for routing");
        assert!(html.contains("Test skill routing:"), "the placeholder still promises auto-apply");
        assert!(html.contains("id=\"btn-test-skill-route\""), "the handler's id changed");
        for gone in ["Test Auto-Apply", "auto-apply:", "Auto-Apply Triggers"] {
            assert!(!html.contains(gone), "the auto-apply wording survived ({gone})");
        }
    }

    /// A pasted or dropped file names itself in the prompt: `stageFiles`
    /// reports exactly the names that landed, generic clipboard names are
    /// uniquified (`image.png` -> `image-1.png`, `image-2.png`, ...) while a
    /// real picker filename is untouched, and the handlers insert
    /// `@<name> ` for the landed names at the caret.
    #[test]
    fn pasted_files_insert_a_mention_at_the_caret_under_a_unique_name() {
        let js = include_str!("web/static/app.js");

        let unique = js_function(js, "uniqueStagedAttachmentName");
        assert!(
            unique.contains("genericStems") && unique.contains("'attachment'") && unique.contains("'image'"),
            "the generic clipboard names are not recognised: {unique}"
        );
        assert!(
            unique.contains("taken.has(original.toLowerCase())"),
            "an already-staged name is not de-duplicated: {unique}"
        );
        assert!(
            unique.contains("`${prefix}-${n}${ext}`"),
            "the deduplicated name is not kind-prefix + counter + extension: {unique}"
        );

        let stage = js_function(js, "stageFiles");
        assert!(
            stage.contains("landed.push(name)"),
            "stageFiles does not report which names landed"
        );
        assert!(stage.contains("return landed;"), "stageFiles returns no landed names");
        assert!(
            stage.contains("stagedAttachments.length > stagedBefore"),
            "a skipped file would still be reported as landed"
        );

        let insert = js_function(js, "insertAttachmentMentions");
        assert!(
            insert.contains("names.map(name => `@${name}`)"),
            "the inserted text is not `@<name>` per landed file: {insert}"
        );
        assert!(
            insert.contains(r"!/\s/.test(before)"),
            "no separating space is added after a non-whitespace character"
        );
        assert!(
            insert.contains("value.slice(0, from)") && insert.contains("value.slice(to)"),
            "the mention does not replace the caret range: {insert}"
        );
        assert!(
            insert.contains("taskInput.selectionStart = caret")
                && insert.contains("taskInput.selectionEnd = caret"),
            "the caret is not left after the inserted mention"
        );

        let paste_at = js
            .find("taskInput.addEventListener('paste'")
            .expect("there is no paste handler");
        let paste = &js[paste_at..(paste_at + 700).min(js.len())];
        assert!(
            paste.contains("insertAttachmentMentions(landed, caretStart, caretEnd)"),
            "the paste handler does not insert at the captured caret range: {paste}"
        );

        let drop_at = js
            .find("promptCard.addEventListener('drop'")
            .expect("there is no drop handler");
        let drop = &js[drop_at..(drop_at + 800).min(js.len())];
        assert!(
            drop.contains("insertAttachmentMentions(landed, taskInput.selectionStart, taskInput.selectionEnd)"),
            "a drop on the focused composer does not insert at the caret: {drop}"
        );
        assert!(
            drop.contains("insertAttachmentMentions(landed)"),
            "a drop away from the composer does not insert at the end: {drop}"
        );
    }

    /// The composer belongs to its conversation: leaving one stashes text,
    /// attachments and the slash chip under its session id (or `__new__`),
    /// returning restores them, a send clears the slot it sent from, and
    /// switching model or provider touches none of it.
    #[test]
    fn the_composer_draft_belongs_to_its_conversation() {
        let js = include_str!("web/static/app.js");

        let key = js_function(js, "composerStashKey");
        assert!(key.contains("'__new__'"), "the not-yet-created slot is not `__new__`: {key}");

        let stash = js_function(js, "stashComposerDraft");
        for needle in [
            "composerDraftStash.set(composerStashKey(currentSessionId)",
            "taskInput.value",
            "stagedAttachments.map(a => ({ ...a }))",
            "selectedSlashCommand ? { ...selectedSlashCommand } : null",
        ] {
            assert!(stash.contains(needle), "the stash does not snapshot ({needle}): {stash}");
        }

        let restore = js_function(js, "restoreComposerDraft");
        for needle in [
            "composerDraftStash.get(composerStashKey(sessionId))",
            "slot ? (slot.text || '') : ''",
            "setComposerSlashCommand(slot.slashCommand.command, slot.slashCommand)",
            "clearComposerSlashCommand()",
            "renderComposerAttachments()",
        ] {
            assert!(restore.contains(needle), "the restore lacks ({needle}): {restore}");
        }

        // New: stash under the outgoing conversation, restore `__new__`,
        // and never blanket-clear the composer on the way.
        let fresh = js_function(js, "startNewConversation");
        let stash_at = fresh.find("stashComposerDraft()").expect("New does not stash the outgoing draft");
        let restore_at = fresh
            .find("restoreComposerDraft('__new__')")
            .expect("New does not restore the `__new__` slot");
        assert!(stash_at < restore_at, "New restores before it has stashed");
        for gone in ["clearStagedAttachments()", "clearComposerSlashCommand()", "taskInput.value = ''"] {
            assert!(!fresh.contains(gone), "New still blanket-clears the composer ({gone})");
        }

        // An existing conversation: stash, move the session id, restore.
        let load = js_function(js, "loadHistoricalSession");
        let stash_at = load.find("stashComposerDraft()").expect("loading does not stash the outgoing draft");
        let move_at = load.find("currentSessionId = id;").expect("loading never sets the session id");
        let restore_at = load.find("restoreComposerDraft(id);").expect("loading does not restore the draft");
        assert!(
            stash_at < move_at && move_at < restore_at,
            "the draft is filed after (or restored before) the session id moves"
        );

        // A send forgets the slot it sent from, on both send paths.
        assert_eq!(
            js.matches("clearComposerStash(currentSessionId);").count(),
            2,
            "a send path does not clear the sent draft's stash slot"
        );

        // Model and provider switches repaint around the draft; they must
        // never clear text, attachments, or the slash chip.
        let model = js_function(js, "selectModel");
        let conversation = js_function(js, "applyConversationConfig");
        for (name, body) in [("selectModel", model), ("applyConversationConfig", conversation)] {
            for gone in [
                "clearStagedAttachments()",
                "clearComposerSlashCommand()",
                "taskInput.value",
                "stashComposerDraft()",
                "restoreComposerDraft(",
            ] {
                assert!(
                    !body.contains(gone),
                    "{name} touches the composer draft ({gone}) - a model/provider switch must not"
                );
            }
        }
        assert!(
            model.contains("renderComposerAttachments()"),
            "selectModel no longer repaints the staged chips in place"
        );
    }

    /// Hovering a conversation row must not resize it: the time label and
    /// the row actions occupy the same grid cell and trade places by
    /// visibility (hover, focus-within, and active alike), and the row top
    /// carries a reserved height.
    #[test]
    fn conversation_rows_do_not_grow_on_hover() {
        let css = include_str!("web/static/style.css");

        let top = rule_block(css, ".conv-row-top {");
        assert!(top.contains("display: grid"), "the row top is not the shared-cell grid");
        assert!(
            top.contains("min-height:") && top.contains("var(--space-"),
            "the row top lost its reserved height: {top}"
        );

        let actions = rule_block(css, ".conv-row-actions {");
        assert!(actions.contains("display: flex"), "the actions lost their box");
        assert!(
            actions.contains("visibility: hidden"),
            "the actions are hidden by removal instead of visibility: {actions}"
        );
        assert!(
            actions.contains("grid-column: 2") && actions.contains("grid-row: 1"),
            "the actions do not share the time label's cell: {actions}"
        );

        let time = rule_block(css, ".conv-row-top .session-sidebar-time {");
        assert!(
            time.contains("visibility: visible") && time.contains("grid-column: 2"),
            "the time label does not keep its box in the shared cell: {time}"
        );

        let shown = rule_block(css, ".conv-row-item:hover .conv-row-actions,");
        assert!(shown.contains("visibility: visible"), "hover does not show the actions: {shown}");
        assert!(!shown.contains("display"), "hover still swaps display on the actions: {shown}");
        assert!(
            css.contains(":focus-within .conv-row-actions"),
            "keyboard focus does not reveal the actions by the same rule"
        );

        let hidden = rule_block(css, ".conv-row-item:hover .session-sidebar-time,");
        assert!(hidden.contains("visibility: hidden"), "hover does not hide the time: {hidden}");
        assert!(!hidden.contains("display"), "hover still swaps display on the time: {hidden}");
        assert!(
            css.contains(":focus-within .session-sidebar-time"),
            "keyboard focus does not hide the time by the same rule"
        );
    }

    /// API-key and token fields are not logins: Chrome offers to "save the
    /// password" for a password input with no autocomplete attribution, so
    /// every non-login password field says `autocomplete="off"`, while the
    /// real login/account fields keep their values.
    #[test]
    fn api_key_password_fields_are_not_login_passwords() {
        let html = include_str!("web/static/index.html");
        let line_for = |id: &str| {
            html.lines()
                .find(|l| l.contains(&format!("id=\"{id}\"")))
                .unwrap_or_else(|| panic!("index.html has no #{id}"))
        };

        for line in html.lines().filter(|l| l.contains("type=\"password\"")) {
            assert!(
                line.contains("autocomplete="),
                "a password field has no autocomplete attribution (Chrome reads it as a login): {line}"
            );
        }

        for id in [
            "cfg-api-key",
            "edit-provider-key",
            "add-provider-key",
            "onboarding-api-key",
            "edit-server-token",
            "google-mcp-api-key",
            "cfg-search-api-key",
        ] {
            let line = line_for(id);
            assert!(
                line.contains("autocomplete=\"off\""),
                "#{id} is not marked autocomplete=\"off\": {line}"
            );
        }

        for (id, value) in [
            ("auth-password", "current-password"),
            ("acct-cur-password", "current-password"),
            ("acct-new-password", "new-password"),
            ("acct-confirm-password", "new-password"),
            ("acct-add-password", "new-password"),
            ("acct-new-confirm", "new-password"),
        ] {
            let line = line_for(id);
            assert!(
                line.contains(&format!("autocomplete=\"{value}\"")),
                "the login field #{id} lost its autocomplete=\"{value}\": {line}"
            );
        }
    }

    /// A streamed answer used to be re-parsed and rebuilt per token chunk
    /// (O(n^2)). The delta path now only buffers into `data-raw` and schedules
    /// one render per frame; the frame renderer is the one place that parses,
    /// and everything that needs final HTML or DOM order flushes first.
    #[test]
    fn streamed_markdown_renders_once_per_frame_and_flushes_before_order_sensitive_appends() {
        let js = include_str!("web/static/app.js");

        let delta = js_function(js, "appendMessageDelta");
        assert!(!delta.contains("renderMarkdown("), "the delta path still re-renders the whole bubble");
        assert!(
            delta.contains("content.setAttribute('data-raw', raw)"),
            "the raw buffer is no longer written eagerly, so copy would read stale text"
        );
        assert!(
            delta.contains("scheduleMarkdownRender(activeMessageBox)"),
            "the delta does not schedule the frame render"
        );

        let schedule = js_function(js, "scheduleMarkdownRender");
        assert!(
            schedule.contains("requestAnimationFrame(renderPendingMarkdown)"),
            "the render is not coalesced to a frame"
        );
        assert!(
            schedule.contains("if (markdownRenderFrame) return"),
            "a second delta in the same frame is not coalesced"
        );

        let render = js_function(js, "renderPendingMarkdown");
        assert!(render.contains("renderMarkdown(raw)"), "the frame renderer never renders");
        assert!(render.contains("ingestRsiReportBlocks(raw)"), "the rsi ingest does not ride the render");

        let flush = js_function(js, "flushPendingMarkdown");
        assert!(
            flush.contains("cancelAnimationFrame(markdownRenderFrame)"),
            "a flush leaves the frame queued"
        );
        assert!(flush.contains("renderPendingMarkdown()"), "a flush does not paint");

        // Call sites that must not run ahead of the bubble's final HTML.
        for (name, why) in [
            ("sealActivityGroup", "a seal reads the group's final contents"),
            ("appendToolCall", "the card is ordered after the bubble"),
            ("finishSession", "the footer is ordered after the bubble"),
            ("finishSessionWithError", "the error footer is ordered after the bubble"),
            ("wireAssistantBubbleActions", "copy reads the final text"),
            ("scrollToBottom", "a forced scroll must reach the real bottom"),
        ] {
            assert!(
                js_function(js, name).contains("flushPendingMarkdown()"),
                "{name} does not flush the pending markdown ({why})"
            );
        }
    }

    /// The rsi ingest walks the whole message; it must bail on a cheap fence
    /// check before that walk, so an ordinary answer pays one `includes`.
    #[test]
    fn rsi_report_ingest_is_gated_on_the_fence_marker() {
        let js = include_str!("web/static/app.js");
        let ingest = js_function(js, "ingestRsiReportBlocks");
        let gate = ingest
            .find(".includes('```rsi-report')")
            .expect("no cheap fence gate before the extract");
        let extract = ingest
            .find("extractRsiReportBlocks(")
            .expect("the ingest never extracts");
        assert!(gate < extract, "the gate runs after the extract");
    }

    /// The pull-down bug: a progress repaint or an arriving image re-pinned
    /// auto-scroll with force. Force now belongs to explicit navigation only -
    /// submit, session load / replay, and the jump-to-latest click.
    #[test]
    fn scroll_force_survives_only_at_user_navigation_and_session_load() {
        let js = include_str!("web/static/app.js");
        assert_eq!(
            js.matches("scrollToBottom(true)").count(),
            4,
            "a force caller appeared or disappeared"
        );

        let progress = js_function(js, "renderProgressRow");
        assert!(!progress.contains("scrollToBottom(true)"), "a progress repaint still re-pins");
        assert!(progress.contains("scrollToBottom()"), "the progress row no longer follows the flag");

        let artifact = js_function(js, "handleArtifactCreated");
        assert!(!artifact.contains("scrollToBottom(true)"), "an arriving image still re-pins");
        assert!(artifact.contains("scrollToBottom()"), "the image card no longer follows the flag");

        assert!(
            js_function(js, "submitPromptText").contains("scrollToBottom(true)"),
            "submit lost its force"
        );
        assert!(
            js_function(js, "replayHistoryEvents").contains("scrollToBottom(true)"),
            "replay lost its force"
        );
        assert!(
            js_function(js, "loadHistoricalSession").contains("scrollToBottom(true)"),
            "session load lost its force"
        );
    }

    /// The auto-scroll comment promised a jump-to-bottom pill that never
    /// existed. The pill is markup + binding + the flag that shows it only
    /// when content arrives under a scrolled-up reader.
    #[test]
    fn the_jump_to_latest_pill_exists_and_follows_the_auto_scroll_flag() {
        let html = include_str!("web/static/index.html");
        let js = include_str!("web/static/app.js");
        let css = include_str!("web/static/style.css");

        assert!(html.contains("id=\"jump-to-latest\""), "index.html has no pill");
        assert!(
            html.contains("aria-label=\"Jump to the latest message\""),
            "the pill has no accessible name"
        );
        assert!(
            html.find("id=\"jump-to-latest\"").unwrap() < html.find("id=\"prompt-card\"").unwrap(),
            "the pill does not sit above the composer"
        );
        assert!(js.contains("getElementById('jump-to-latest')"), "the pill is never bound");

        let scroll = js_function(js, "scrollToBottom");
        let away = scroll
            .find("if (force === false && !shouldAutoScroll)")
            .expect("no scrolled-away branch");
        assert!(
            scroll[away..].contains("setJumpToLatestVisible(true)"),
            "content under a scrolled-up reader does not offer the way back"
        );
        assert!(scroll.contains("flushPendingMarkdown()"), "a forced scroll does not paint first");

        let flag = js_function(js, "syncShouldAutoScrollFlag");
        assert!(flag.contains("setJumpToLatestVisible(false)"), "re-pinning does not hide the pill");

        let at = js
            .find("jumpToLatestBtn.addEventListener('click'")
            .expect("the pill is not clickable");
        let click = &js[at..(at + 260).min(js.len())];
        assert!(click.contains("scrollToBottom(true)"), "clicking the pill does not pin");
        assert!(click.contains("setJumpToLatestVisible(false)"), "clicking the pill leaves it up");

        let pill = rule_block(css, ".jump-to-latest {");
        assert!(pill.contains("var(--"), "the pill paints without theme tokens");
        assert!(pill.contains("position: absolute"), "the pill does not ride above the dock");
    }

    /// Off-screen transcript weight is skipped only for COMPLETED items: a
    /// running group or an unfinished card is what the operator is watching,
    /// so it must never be skipped.
    #[test]
    fn content_visibility_skips_only_completed_transcript_items() {
        let css = include_str!("web/static/style.css");

        let card = rule_block(css, ".tool-card[data-success] {");
        assert!(
            card.contains("content-visibility: auto"),
            "a finished tool card is still painted off-screen"
        );
        assert!(
            card.contains("contain-intrinsic-size: auto"),
            "no remembered/fallback size, so the scrollbar jumps"
        );

        let group = rule_block(css, ".ag-activity-group:not(.is-running) {");
        assert!(
            group.contains("content-visibility: auto"),
            "a sealed activity group is still painted off-screen"
        );
        assert!(
            group.contains("contain-intrinsic-size: auto"),
            "no remembered/fallback size, so the scrollbar jumps"
        );

        assert!(
            !rule_block(css, ".tool-card {").contains("content-visibility"),
            "the base card skips, so a running one would too"
        );
        assert!(
            !rule_block(css, ".ag-activity-group {").contains("content-visibility"),
            "the base group skips, so a running one would too"
        );
        assert_eq!(
            css.matches("content-visibility: auto").count(),
            2,
            "content-visibility leaked onto a third selector"
        );
    }

    /// The blur audit: only small fixed surfaces keep frosted glass. `.card`
    /// is the generic panel primitive and loses its blur; the dock, popover,
    /// modal and drawer keep theirs.
    #[test]
    fn backdrop_blur_stays_on_small_fixed_surfaces_only() {
        let css = include_str!("web/static/style.css");
        assert!(
            !rule_block(css, ".card {").contains("backdrop-filter"),
            "the generic card primitive still blurs"
        );
        for selector in [
            ".sidebar {",
            ".prompt-card {",
            ".popover-menu {",
            ".modal-card {",
            ".queued-prompts-tray {",
        ] {
            assert!(
                rule_block(css, selector).contains("backdrop-filter"),
                "{selector} lost its frosted surface"
            );
        }
        // The drawer's first `.update-drawer {` is a narrow-width override;
        // the frosted base rule is the one after the section comment.
        let drawer_at = css.find("/* Automatic update drawer").expect("no drawer section");
        assert!(
            rule_block(&css[drawer_at..], ".update-drawer {").contains("backdrop-filter"),
            "the update drawer lost its frosted surface"
        );
    }

    /// Every `btn*` identifier app.js references must be DECLARED somewhere.
    ///
    /// A removed button left its listener behind twice now - the inspector
    /// close button (1.8.1) and the projects sort toggle (1.9.0). The
    /// `if (btnX)` guard reads as safe, but referencing an UNDECLARED
    /// identifier throws a ReferenceError on load before the guard is ever
    /// evaluated; guards only protect declared-but-null elements. This is the
    /// cheap static stand-in for the browser boot check that caught them.
    #[test]
    fn every_btn_identifier_app_js_references_is_declared() {
        let js = include_str!("web/static/app.js");
        let referenced: std::collections::BTreeSet<&str> = js
            .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
            .filter(|w| {
                w.starts_with("btn") && w.len() > 3 && w.as_bytes()[3].is_ascii_uppercase()
            })
            .collect();
        assert!(referenced.len() > 20, "the scan found no btn identifiers at all");
        let undeclared: Vec<&&str> = referenced
            .iter()
            .filter(|name| {
                !["const", "let", "var"].iter().any(|kw| {
                    js.contains(&format!("{kw} {name} ="))
                        || js.contains(&format!("{kw} {name}="))
                        || js.contains(&format!("{kw} {name},"))
                })
            })
            .collect();
        assert!(
            undeclared.is_empty(),
            "app.js references btn identifiers it never declares (a removed element's \
             listener throws a ReferenceError on load): {undeclared:?}"
        );
    }
}
