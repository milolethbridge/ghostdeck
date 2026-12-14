//! Theme system featuring GhostDeck Obsidian Dark (default) plus 12 Omarchy-inspired themes.
//! Switching themes updates both the entire egui UI chrome and every live `libghostty-vt` terminal palette.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use egui::{Color32, CornerRadius, FontData, FontDefinitions, FontFamily, Stroke, Style, Visuals};
use serde::{Deserialize, Serialize};

pub const CLOSE_HOVER_BG: Color32 = Color32::from_rgb(0xC4, 0x2B, 0x1C);

pub const TAG_SWATCHES: &[(&str, &str)] = &[
    ("Slate", "#64748B"),
    ("Sky", "#38BDF8"),
    ("Indigo", "#818CF8"),
    ("Emerald", "#34D399"),
    ("Amber", "#FBBF24"),
    ("Rose", "#FB7185"),
    ("Violet", "#C084FC"),
];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThemeId {
    #[default]
    GhostDeck,
    TokyoNight,
    Catppuccin,
    CatppuccinLatte,
    Ethereal,
    Gruvbox,
    Nord,
    Kanagawa,
    Everforest,
    RosePine,
    FlexokiLight,
    MatteBlack,
    OsakaJade,
    Ristretto,
    Hackerman,
    MiamiVice,
    Cobalt2,
}

impl ThemeId {
    pub const ALL: &'static [ThemeId] = &[
        ThemeId::GhostDeck,
        ThemeId::TokyoNight,
        ThemeId::Catppuccin,
        ThemeId::CatppuccinLatte,
        ThemeId::Ethereal,
        ThemeId::Gruvbox,
        ThemeId::Nord,
        ThemeId::Kanagawa,
        ThemeId::Everforest,
        ThemeId::RosePine,
        ThemeId::FlexokiLight,
        ThemeId::MatteBlack,
        ThemeId::OsakaJade,
        ThemeId::Ristretto,
        ThemeId::Hackerman,
        ThemeId::MiamiVice,
        ThemeId::Cobalt2,
    ];

    pub const fn index(self) -> usize {
        match self {
            ThemeId::GhostDeck => 0,
            ThemeId::TokyoNight => 1,
            ThemeId::Catppuccin => 2,
            ThemeId::CatppuccinLatte => 3,
            ThemeId::Ethereal => 4,
            ThemeId::Gruvbox => 5,
            ThemeId::Nord => 6,
            ThemeId::Kanagawa => 7,
            ThemeId::Everforest => 8,
            ThemeId::RosePine => 9,
            ThemeId::FlexokiLight => 10,
            ThemeId::MatteBlack => 11,
            ThemeId::OsakaJade => 12,
            ThemeId::Ristretto => 13,
            ThemeId::Hackerman => 14,
            ThemeId::MiamiVice => 15,
            ThemeId::Cobalt2 => 16,
        }
    }

    pub const fn from_index(idx: usize) -> Self {
        if idx < Self::ALL.len() {
            Self::ALL[idx]
        } else {
            ThemeId::GhostDeck
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            ThemeId::GhostDeck => "GhostDeck (Default)",
            ThemeId::TokyoNight => "Tokyo Night",
            ThemeId::Catppuccin => "Catppuccin",
            ThemeId::CatppuccinLatte => "Catppuccin Latte",
            ThemeId::Ethereal => "Ethereal",
            ThemeId::Gruvbox => "Gruvbox",
            ThemeId::Nord => "Nord",
            ThemeId::Kanagawa => "Kanagawa",
            ThemeId::Everforest => "Everforest",
            ThemeId::RosePine => "Rosé Pine",
            ThemeId::FlexokiLight => "Flexoki Light",
            ThemeId::MatteBlack => "Matte Black",
            ThemeId::OsakaJade => "Osaka Jade",
            ThemeId::Ristretto => "Ristretto",
            ThemeId::Hackerman => "Hackerman",
            ThemeId::MiamiVice => "Miami Vice",
            ThemeId::Cobalt2 => "Cobalt2",
        }
    }

    pub const fn subtitle(self) -> &'static str {
        match self {
            ThemeId::GhostDeck => "Obsidian dark · indigo & cyan",
            ThemeId::TokyoNight => "Omarchy · midnight indigo & violet",
            ThemeId::Catppuccin => "Omarchy · mocha dark pastel",
            ThemeId::CatppuccinLatte => "Omarchy · crisp light pastel",
            ThemeId::Ethereal => "Omarchy · deep twilight indigo & peach",
            ThemeId::Gruvbox => "Omarchy · warm gruvbox material",
            ThemeId::Nord => "Omarchy · arctic frost blue",
            ThemeId::Kanagawa => "Omarchy · sumi ink & parchment",
            ThemeId::Everforest => "Omarchy · mossy forest dark",
            ThemeId::RosePine => "Omarchy · light dawn rose & pine",
            ThemeId::FlexokiLight => "Omarchy · warm paper & ink",
            ThemeId::MatteBlack => "Omarchy · stealth black & amber",
            ThemeId::OsakaJade => "Omarchy · deep emerald jade",
            ThemeId::Ristretto => "Omarchy · warm espresso roast",
            ThemeId::Hackerman => "Omarchy · neon mint & cyber ice",
            ThemeId::MiamiVice => "Synthwave · neon pink & electric cyan",
            ThemeId::Cobalt2 => "Omarchy · deep ocean blue & gold",
        }
    }

    pub const fn palette(self) -> &'static ThemePalette {
        &PALETTES[self.index()]
    }
}

#[derive(Clone, Copy)]
pub struct ThemePalette {
    pub is_light: bool,
    pub bg_canvas: Color32,
    pub bg_sidebar: Color32,
    pub bg_elevated: Color32,
    pub bg_input: Color32,
    pub bg_hover: Color32,
    pub bg_selected: Color32,
    pub border_subtle: Color32,
    pub border_strong: Color32,
    pub text_primary: Color32,
    pub text_secondary: Color32,
    pub text_muted: Color32,
    pub accent: Color32,
    pub accent_soft: Color32,
    pub status_green: Color32,
    pub status_amber: Color32,
    pub status_red: Color32,
    pub status_cyan: Color32,
    pub term_bg: (u8, u8, u8),
    pub term_fg: (u8, u8, u8),
    pub term_cursor: (u8, u8, u8),
    pub term_ansi16: [(u8, u8, u8); 16],
}

const fn c(r: u8, g: u8, b: u8) -> Color32 {
    Color32::from_rgb(r, g, b)
}

const fn rgb(hex: u32) -> (u8, u8, u8) {
    (((hex >> 16) & 0xFF) as u8, ((hex >> 8) & 0xFF) as u8, (hex & 0xFF) as u8)
}

const fn hex_c(hex: u32) -> Color32 {
    let (r, g, b) = rgb(hex);
    Color32::from_rgb(r, g, b)
}

const fn mix(a: Color32, b: Color32, num: u16, den: u16) -> Color32 {
    let inv = den - num;
    let r = ((a.r() as u16 * inv + b.r() as u16 * num) / den) as u8;
    let g = ((a.g() as u16 * inv + b.g() as u16 * num) / den) as u8;
    let bl = ((a.b() as u16 * inv + b.b() as u16 * num) / den) as u8;
    Color32::from_rgb(r, g, bl)
}

/// Exact `colors.toml` schema from `basecamp/omarchy/themes/<name>/colors.toml`,
/// mapped onto GhostDeck UI chrome + `default/themed/ghostty.conf.tpl` ANSI palette.
struct OmarchySpec {
    is_light: bool,
    accent: u32,
    selection: u32,
    muted: u32,
    background: u32,
    dark_background: u32,
    darker_background: u32,
    lighter_background: u32,
    foreground: u32,
    dark_foreground: u32,
    light_foreground: u32,
    bright_foreground: u32,
    red: u32,
    yellow: u32,
    green: u32,
    cyan: u32,
    blue: u32,
    magenta: u32,
    bright_red: u32,
    bright_yellow: u32,
    bright_green: u32,
    bright_cyan: u32,
    bright_blue: u32,
    bright_magenta: u32,
}

const fn from_omarchy(s: OmarchySpec) -> ThemePalette {
    let bg = hex_c(s.background);
    let dark_bg = hex_c(s.dark_background);
    let darker_bg = hex_c(s.darker_background);
    let lighter_bg = hex_c(s.lighter_background);
    let sel = hex_c(s.selection);
    let muted = hex_c(s.muted);
    let acc = hex_c(s.accent);
    let dark_fg = hex_c(s.dark_foreground);
    let light_fg = hex_c(s.light_foreground);

    // Keep Omarchy's exact hue for muted text while nudging slightly toward light_foreground
    // so small sidebar captions stay legible on low-contrast dark_foreground themes.
    let text_muted = mix(dark_fg, light_fg, 35, 100);

    let (bg_elevated, bg_input, bg_hover) = if s.is_light {
        (lighter_bg, bg, darker_bg)
    } else {
        (lighter_bg, darker_bg, mix(lighter_bg, sel, 50, 100))
    };

    ThemePalette {
        is_light: s.is_light,
        bg_canvas: bg,
        bg_sidebar: dark_bg,
        bg_elevated,
        bg_input,
        bg_hover,
        bg_selected: sel,
        border_subtle: sel,
        border_strong: muted,
        text_primary: hex_c(s.bright_foreground),
        text_secondary: light_fg,
        text_muted,
        accent: acc,
        accent_soft: mix(bg, acc, 22, 100),
        status_green: hex_c(s.green),
        status_amber: hex_c(s.yellow),
        status_red: hex_c(s.red),
        status_cyan: hex_c(s.cyan),
        // Exact mapping from `basecamp/omarchy/default/themed/ghostty.conf.tpl`:
        term_bg: rgb(s.background),
        term_fg: rgb(s.foreground),
        term_cursor: rgb(s.bright_foreground),
        term_ansi16: [
            rgb(s.background),
            rgb(s.red),
            rgb(s.green),
            rgb(s.yellow),
            rgb(s.blue),
            rgb(s.magenta),
            rgb(s.cyan),
            rgb(s.foreground),
            rgb(s.muted),
            rgb(s.bright_red),
            rgb(s.bright_green),
            rgb(s.bright_yellow),
            rgb(s.bright_blue),
            rgb(s.bright_magenta),
            rgb(s.bright_cyan),
            rgb(s.bright_foreground),
        ],
    }
}

const PALETTES: [ThemePalette; 17] = [
    // 0: GhostDeck (Original Default — Obsidian Dark)
    ThemePalette {
        is_light: false,
        bg_canvas: c(0x0B, 0x0D, 0x11),
        bg_sidebar: c(0x0E, 0x11, 0x17),
        bg_elevated: c(0x14, 0x18, 0x22),
        bg_input: c(0x10, 0x13, 0x1B),
        bg_hover: c(0x1B, 0x20, 0x2D),
        bg_selected: c(0x1F, 0x27, 0x3B),
        border_subtle: c(0x21, 0x26, 0x34),
        border_strong: c(0x31, 0x38, 0x4C),
        text_primary: c(0xF3, 0xF5, 0xFA),
        text_secondary: c(0xD0, 0xD7, 0xE5),
        text_muted: c(0x9B, 0xA5, 0xBA),
        accent: c(0x6E, 0x8B, 0xFF),
        accent_soft: c(0x23, 0x2D, 0x4B),
        status_green: c(0x34, 0xD3, 0x99),
        status_amber: c(0xFB, 0xBF, 0x24),
        status_red: c(0xF8, 0x71, 0x71),
        status_cyan: c(0x38, 0xBD, 0xF8),
        term_bg: (0x0B, 0x0D, 0x11),
        term_fg: (0xE2, 0xE6, 0xF0),
        term_cursor: (0x7C, 0x9C, 0xFF),
        term_ansi16: [
            (0x18, 0x1B, 0x24), (0xF8, 0x71, 0x71), (0x4A, 0xDE, 0x80), (0xFB, 0xBF, 0x24),
            (0x60, 0xA5, 0xFA), (0xC0, 0x84, 0xFC), (0x22, 0xD3, 0xEE), (0xCB, 0xD5, 0xE1),
            (0x52, 0x5B, 0x70), (0xFC, 0xA5, 0xA5), (0x86, 0xEF, 0xAC), (0xFD, 0xE0, 0x47),
            (0x93, 0xC5, 0xFD), (0xD8, 0xB4, 0xFE), (0x67, 0xE8, 0xF9), (0xF8, 0xFA, 0xFC),
        ],
    },
    // 1: Tokyo Night (basecamp/omarchy themes/tokyo-night/colors.toml)
    from_omarchy(OmarchySpec {
        is_light: false,
        accent: 0x7AA2F7,
        selection: 0x292E42,
        muted: 0x414868,
        background: 0x1A1B26,
        dark_background: 0x13141C,
        darker_background: 0x0E0E14,
        lighter_background: 0x24283B,
        foreground: 0xA9B1D6,
        dark_foreground: 0x565F89,
        light_foreground: 0xB4BEE6,
        bright_foreground: 0xC0CAF5,
        red: 0xF7768E,
        yellow: 0xE0AF68,
        green: 0x9ECE6A,
        cyan: 0x449DAB,
        blue: 0x7AA2F7,
        magenta: 0xAD8EE6,
        bright_red: 0xFF7A93,
        bright_yellow: 0xFF9E64,
        bright_green: 0xB9F27C,
        bright_cyan: 0x0DB9D7,
        bright_blue: 0x7DA6FF,
        bright_magenta: 0xBB9AF7,
    }),
    // 2: Catppuccin (basecamp/omarchy themes/catppuccin/colors.toml)
    from_omarchy(OmarchySpec {
        is_light: false,
        accent: 0x89B4FA,
        selection: 0x45475A,
        muted: 0x585B70,
        background: 0x1E1E2E,
        dark_background: 0x161622,
        darker_background: 0x101019,
        lighter_background: 0x313244,
        foreground: 0xCDD6F4,
        dark_foreground: 0x6C7086,
        light_foreground: 0xBAC2DE,
        bright_foreground: 0xCDD6F4,
        red: 0xF38BA8,
        yellow: 0xF9E2AF,
        green: 0xA6E3A1,
        cyan: 0x94E2D5,
        blue: 0x89B4FA,
        magenta: 0xF5C2E7,
        bright_red: 0xF38BA8,
        bright_yellow: 0xF9E2AF,
        bright_green: 0xA6E3A1,
        bright_cyan: 0x94E2D5,
        bright_blue: 0x89B4FA,
        bright_magenta: 0xF5C2E7,
    }),
    // 3: Catppuccin Latte (basecamp/omarchy themes/catppuccin-latte/colors.toml)
    from_omarchy(OmarchySpec {
        is_light: true,
        accent: 0x1E66F5,
        selection: 0xCCD0DA,
        muted: 0xACB0BE,
        background: 0xEFF1F5,
        dark_background: 0xE3E4E8,
        darker_background: 0xD7D8DC,
        lighter_background: 0xDCE0E8,
        foreground: 0x4C4F69,
        dark_foreground: 0x9CA0B0,
        light_foreground: 0x5C5F77,
        bright_foreground: 0x4C4F69,
        red: 0xD20F39,
        yellow: 0xDF8E1D,
        green: 0x40A02B,
        cyan: 0x179299,
        blue: 0x1E66F5,
        magenta: 0xEA76CB,
        bright_red: 0xD20F39,
        bright_yellow: 0xDF8E1D,
        bright_green: 0x40A02B,
        bright_cyan: 0x179299,
        bright_blue: 0x1E66F5,
        bright_magenta: 0xEA76CB,
    }),
    // 4: Ethereal (basecamp/omarchy themes/ethereal/colors.toml)
    from_omarchy(OmarchySpec {
        is_light: false,
        accent: 0x7D82D9,
        selection: 0x252E56,
        muted: 0x6D7DB6,
        background: 0x060B1E,
        dark_background: 0x040816,
        darker_background: 0x030610,
        lighter_background: 0x131A3A,
        foreground: 0xFFCEAD,
        dark_foreground: 0x6D7DB6,
        light_foreground: 0xC9B8A6,
        bright_foreground: 0xFFCEAD,
        red: 0xED5B5A,
        yellow: 0xE9BB4F,
        green: 0x92A593,
        cyan: 0xA3BFD1,
        blue: 0x7D82D9,
        magenta: 0xC89DC1,
        bright_red: 0xFAAAA9,
        bright_yellow: 0xF7DC9C,
        bright_green: 0xC4CFC4,
        bright_cyan: 0xDFEAF0,
        bright_blue: 0xC2C4F0,
        bright_magenta: 0xEAD7E7,
    }),
    // 5: Gruvbox (basecamp/omarchy themes/gruvbox/colors.toml — Gruvbox Material)
    from_omarchy(OmarchySpec {
        is_light: false,
        accent: 0x7DAEA3,
        selection: 0x504945,
        muted: 0x665C54,
        background: 0x282828,
        dark_background: 0x1E1E1E,
        darker_background: 0x161616,
        lighter_background: 0x3C3836,
        foreground: 0xD4BE98,
        dark_foreground: 0x7C6F64,
        light_foreground: 0xBDAE93,
        bright_foreground: 0xD4BE98,
        red: 0xEA6962,
        yellow: 0xD8A657,
        green: 0xA9B665,
        cyan: 0x89B482,
        blue: 0x7DAEA3,
        magenta: 0xD3869B,
        bright_red: 0xEA6962,
        bright_yellow: 0xD8A657,
        bright_green: 0xA9B665,
        bright_cyan: 0x89B482,
        bright_blue: 0x7DAEA3,
        bright_magenta: 0xD3869B,
    }),
    // 6: Nord (basecamp/omarchy themes/nord/colors.toml)
    from_omarchy(OmarchySpec {
        is_light: false,
        accent: 0x81A1C1,
        selection: 0x434C5E,
        muted: 0x4C566A,
        background: 0x2E3440,
        dark_background: 0x222730,
        darker_background: 0x191C23,
        lighter_background: 0x3B4252,
        foreground: 0xD8DEE9,
        dark_foreground: 0x667080,
        light_foreground: 0xADB5C4,
        bright_foreground: 0xD8DEE9,
        red: 0xBF616A,
        yellow: 0xEBCB8B,
        green: 0xA3BE8C,
        cyan: 0x88C0D0,
        blue: 0x81A1C1,
        magenta: 0xB48EAD,
        bright_red: 0xBF616A,
        bright_yellow: 0xEBCB8B,
        bright_green: 0xA3BE8C,
        bright_cyan: 0x8FBCBB,
        bright_blue: 0x81A1C1,
        bright_magenta: 0xB48EAD,
    }),
    // 7: Kanagawa (basecamp/omarchy themes/kanagawa/colors.toml)
    from_omarchy(OmarchySpec {
        is_light: false,
        accent: 0xDCD7BA,
        selection: 0x363646,
        muted: 0x54546D,
        background: 0x1F1F28,
        dark_background: 0x17171E,
        darker_background: 0x111116,
        lighter_background: 0x223249,
        foreground: 0xDCD7BA,
        dark_foreground: 0x727169,
        light_foreground: 0xC8C093,
        bright_foreground: 0xDCD7BA,
        red: 0xC34043,
        yellow: 0xC0A36E,
        green: 0x76946A,
        cyan: 0x6A9589,
        blue: 0x7E9CD8,
        magenta: 0x957FB8,
        bright_red: 0xE82424,
        bright_yellow: 0xE6C384,
        bright_green: 0x98BB6C,
        bright_cyan: 0x7AA89F,
        bright_blue: 0x7FB4CA,
        bright_magenta: 0x938AA9,
    }),
    // 8: Everforest (basecamp/omarchy themes/everforest/colors.toml)
    from_omarchy(OmarchySpec {
        is_light: false,
        accent: 0x7FBBB3,
        selection: 0x3D484D,
        muted: 0x475258,
        background: 0x2D353B,
        dark_background: 0x21272C,
        darker_background: 0x181D20,
        lighter_background: 0x343F44,
        foreground: 0xD3C6AA,
        dark_foreground: 0x4F585E,
        light_foreground: 0x9DA9A0,
        bright_foreground: 0xD3C6AA,
        red: 0xE67E80,
        yellow: 0xDBBC7F,
        green: 0xA7C080,
        cyan: 0x83C092,
        blue: 0x7FBBB3,
        magenta: 0xD699B6,
        bright_red: 0xE67E80,
        bright_yellow: 0xDBBC7F,
        bright_green: 0xA7C080,
        bright_cyan: 0x83C092,
        bright_blue: 0x7FBBB3,
        bright_magenta: 0xD699B6,
    }),
    // 9: Rosé Pine (basecamp/omarchy themes/rose-pine/colors.toml — Light Dawn)
    from_omarchy(OmarchySpec {
        is_light: true,
        accent: 0x56949F,
        selection: 0xDFDAD9,
        muted: 0xCECACD,
        background: 0xFAF4ED,
        dark_background: 0xEDE7E1,
        darker_background: 0xE1DBD5,
        lighter_background: 0xF2E9E1,
        foreground: 0x575279,
        dark_foreground: 0x9893A5,
        light_foreground: 0x6E6A86,
        bright_foreground: 0x575279,
        red: 0xB4637A,
        yellow: 0xEA9D34,
        green: 0x286983,
        cyan: 0xD7827E,
        blue: 0x56949F,
        magenta: 0x907AA9,
        bright_red: 0xB4637A,
        bright_yellow: 0xEA9D34,
        bright_green: 0x286983,
        bright_cyan: 0xD7827E,
        bright_blue: 0x56949F,
        bright_magenta: 0x907AA9,
    }),
    // 10: Flexoki Light (basecamp/omarchy themes/flexoki-light/colors.toml)
    from_omarchy(OmarchySpec {
        is_light: true,
        accent: 0x205EA6,
        selection: 0xCECDC3,
        muted: 0xB7B5AC,
        background: 0xFFFCF0,
        dark_background: 0xF2EFE4,
        darker_background: 0xE5E2D8,
        lighter_background: 0xE6E4D9,
        foreground: 0x100F0F,
        dark_foreground: 0x878580,
        light_foreground: 0x403E3C,
        bright_foreground: 0x100F0F,
        red: 0xD14D41,
        yellow: 0xD0A215,
        green: 0x879A39,
        cyan: 0x3AA99F,
        blue: 0x205EA6,
        magenta: 0xCE5D97,
        bright_red: 0xD14D41,
        bright_yellow: 0xD0A215,
        bright_green: 0x879A39,
        bright_cyan: 0x3AA99F,
        bright_blue: 0x4385BE,
        bright_magenta: 0xCE5D97,
    }),
    // 11: Matte Black (basecamp/omarchy themes/matte-black/colors.toml)
    from_omarchy(OmarchySpec {
        is_light: false,
        accent: 0xE68E0D,
        selection: 0x2A2A2A,
        muted: 0x333333,
        background: 0x121212,
        dark_background: 0x0D0D0D,
        darker_background: 0x090909,
        lighter_background: 0x1E1E1E,
        foreground: 0xBEBEBE,
        dark_foreground: 0x555555,
        light_foreground: 0x8A8A8D,
        bright_foreground: 0xBEBEBE,
        red: 0xD35F5F,
        yellow: 0xB91C1C,
        green: 0xFFC107,
        cyan: 0xBEBEBE,
        blue: 0xE68E0D,
        magenta: 0xD35F5F,
        bright_red: 0xB91C1C,
        bright_yellow: 0xB90A0A,
        bright_green: 0xFFC107,
        bright_cyan: 0xEAEAEA,
        bright_blue: 0xF59E0B,
        bright_magenta: 0xB91C1C,
    }),
    // 12: Osaka Jade (basecamp/omarchy themes/osaka-jade/colors.toml)
    from_omarchy(OmarchySpec {
        is_light: false,
        accent: 0x509475,
        selection: 0x32473B,
        muted: 0x53685B,
        background: 0x111C18,
        dark_background: 0x0C1512,
        darker_background: 0x090F0D,
        lighter_background: 0x23372B,
        foreground: 0xC1C497,
        dark_foreground: 0x81B8A8,
        light_foreground: 0xD6D5BC,
        bright_foreground: 0xF7E8B2,
        red: 0xFF5345,
        yellow: 0x459451,
        green: 0x549E6A,
        cyan: 0x2DD5B7,
        blue: 0x509475,
        magenta: 0xD2689C,
        bright_red: 0xDB9F9C,
        bright_yellow: 0xE5C736,
        bright_green: 0x63B07A,
        bright_cyan: 0x8CD3CB,
        bright_blue: 0xACD4CF,
        bright_magenta: 0x75BBB3,
    }),
    // 13: Ristretto (basecamp/omarchy themes/ristretto/colors.toml)
    from_omarchy(OmarchySpec {
        is_light: false,
        accent: 0xF38D70,
        selection: 0x403E41,
        muted: 0x72696A,
        background: 0x2C2525,
        dark_background: 0x211B1B,
        darker_background: 0x181414,
        lighter_background: 0x3D2F2A,
        foreground: 0xE6D9DB,
        dark_foreground: 0x72696A,
        light_foreground: 0xC3B7B8,
        bright_foreground: 0xE6D9DB,
        red: 0xFD6883,
        yellow: 0xF9CC6C,
        green: 0xADDA78,
        cyan: 0x85DACC,
        blue: 0xF38D70,
        magenta: 0xA8A9EB,
        bright_red: 0xFF8297,
        bright_yellow: 0xFCD675,
        bright_green: 0xC8E292,
        bright_cyan: 0x9BF1E1,
        bright_blue: 0xF8A788,
        bright_magenta: 0xBEBFFD,
    }),
    // 14: Hackerman (basecamp/omarchy themes/hackerman/colors.toml)
    from_omarchy(OmarchySpec {
        is_light: false,
        accent: 0x82FB9C,
        selection: 0x1F253A,
        muted: 0x2D3450,
        background: 0x0B0C16,
        dark_background: 0x080910,
        darker_background: 0x06060C,
        lighter_background: 0x151828,
        foreground: 0xDDF7FF,
        dark_foreground: 0x6A6E95,
        light_foreground: 0xB5C5DB,
        bright_foreground: 0xDDF7FF,
        red: 0x50F872,
        yellow: 0x50F7D4,
        green: 0x4FE88F,
        cyan: 0x7CF8F7,
        blue: 0x829DD4,
        magenta: 0x86A7DF,
        bright_red: 0x85FF9D,
        bright_yellow: 0xA4FFEC,
        bright_green: 0x9CF7C2,
        bright_cyan: 0xD1FFFE,
        bright_blue: 0xC4D2ED,
        bright_magenta: 0xCDDBF4,
    }),
    // 15: Miami Vice (80s Neon Synthwave — Hot Pink, Electric Cyan & Deep Midnight Violet)
    ThemePalette {
        is_light: false,
        bg_canvas: c(0x12, 0x0A, 0x1E),
        bg_sidebar: c(0x0B, 0x06, 0x14),
        bg_elevated: c(0x1D, 0x11, 0x30),
        bg_input: c(0x08, 0x04, 0x0F),
        bg_hover: c(0x26, 0x16, 0x3F),
        bg_selected: c(0x31, 0x1A, 0x52),
        border_subtle: c(0x2D, 0x19, 0x4A),
        border_strong: c(0x4D, 0x2B, 0x7A),
        text_primary: c(0xF7, 0xF1, 0xFF),
        text_secondary: c(0xD5, 0xC8, 0xEC),
        text_muted: c(0x95, 0x80, 0xB8),
        accent: c(0xFF, 0x2A, 0x85),
        accent_soft: c(0x3D, 0x12, 0x36),
        status_green: c(0x2C, 0xEA, 0xA3),
        status_amber: c(0xFF, 0xD3, 0x19),
        status_red: c(0xFF, 0x38, 0x64),
        status_cyan: c(0x00, 0xF0, 0xFF),
        term_bg: (0x12, 0x0A, 0x1E),
        term_fg: (0xF0, 0xE7, 0xFF),
        term_cursor: (0xFF, 0x2A, 0x85),
        term_ansi16: [
            (0x1D, 0x11, 0x30), (0xFF, 0x38, 0x64), (0x2C, 0xEA, 0xA3), (0xFF, 0xD3, 0x19),
            (0x36, 0xA3, 0xFF), (0xFF, 0x2A, 0x85), (0x00, 0xF0, 0xFF), (0xE4, 0xD7, 0xFA),
            (0x5B, 0x42, 0x82), (0xFF, 0x6B, 0x97), (0x6B, 0xFF, 0xC8), (0xFF, 0xE6, 0x6D),
            (0x75, 0xC3, 0xFF), (0xC0, 0x7B, 0xFF), (0x72, 0xF7, 0xFF), (0xFF, 0xFF, 0xFF),
        ],
    },
    // 16: Cobalt (Cobalt2 — hoblin/omarchy-cobalt2-theme & Wes Bos Cobalt2)
    ThemePalette {
        is_light: false,
        bg_canvas: c(0x12, 0x27, 0x38),
        bg_sidebar: c(0x0E, 0x1D, 0x2A),
        bg_elevated: c(0x19, 0x35, 0x49),
        bg_input: c(0x09, 0x14, 0x1C),
        bg_hover: c(0x1F, 0x46, 0x62),
        bg_selected: c(0x00, 0x50, 0xA4),
        border_subtle: c(0x1F, 0x46, 0x62),
        border_strong: c(0x2A, 0x5F, 0x88),
        text_primary: c(0xFF, 0xFF, 0xFF),
        text_secondary: c(0xE1, 0xEF, 0xFF),
        text_muted: c(0x88, 0xA6, 0xC0),
        accent: c(0xFF, 0xC6, 0x00),
        accent_soft: c(0x3B, 0x43, 0x2B),
        status_green: c(0x3A, 0xD9, 0x00),
        status_amber: c(0xFF, 0xC6, 0x00),
        status_red: c(0xFF, 0x62, 0x8C),
        status_cyan: c(0x80, 0xFC, 0xFF),
        term_bg: (0x12, 0x27, 0x38),
        term_fg: (0xFF, 0xFF, 0xFF),
        term_cursor: (0xFF, 0xC6, 0x00),
        term_ansi16: [
            (0x12, 0x27, 0x38), (0xFF, 0x62, 0x8C), (0x3A, 0xD9, 0x00), (0xFF, 0xC6, 0x00),
            (0x00, 0x88, 0xFF), (0xFB, 0x94, 0xFF), (0x80, 0xFC, 0xFF), (0xFF, 0xFF, 0xFF),
            (0x00, 0x50, 0xA4), (0xFF, 0x62, 0x8C), (0x3A, 0xD9, 0x00), (0xFF, 0xC6, 0x00),
            (0x00, 0x88, 0xFF), (0xFB, 0x94, 0xFF), (0x80, 0xFC, 0xFF), (0xFF, 0xFF, 0xFF),
        ],
    },
];

static ACTIVE_THEME: AtomicUsize = AtomicUsize::new(0);
static FONTS_LOADED: AtomicBool = AtomicBool::new(false);

#[inline]
pub fn current_id() -> ThemeId {
    ThemeId::from_index(ACTIVE_THEME.load(Ordering::Acquire))
}

#[inline]
pub fn current() -> &'static ThemePalette {
    current_id().palette()
}

#[inline]
pub fn egui_theme() -> egui::Theme {
    if current().is_light {
        egui::Theme::Light
    } else {
        egui::Theme::Dark
    }
}

#[inline]
pub fn bg_canvas() -> Color32 { current().bg_canvas }
#[inline]
pub fn bg_sidebar() -> Color32 { current().bg_sidebar }
#[inline]
pub fn bg_elevated() -> Color32 { current().bg_elevated }
#[inline]
pub fn bg_input() -> Color32 { current().bg_input }
#[inline]
pub fn bg_hover() -> Color32 { current().bg_hover }
#[inline]
pub fn bg_selected() -> Color32 { current().bg_selected }
#[inline]
pub fn border_subtle() -> Color32 { current().border_subtle }
#[inline]
pub fn border_strong() -> Color32 { current().border_strong }
#[inline]
pub fn text_primary() -> Color32 { current().text_primary }
#[inline]
pub fn text_secondary() -> Color32 { current().text_secondary }
#[inline]
pub fn text_muted() -> Color32 { current().text_muted }
#[inline]
pub fn accent() -> Color32 { current().accent }
#[inline]
pub fn accent_soft() -> Color32 { current().accent_soft }
#[inline]
pub fn status_green() -> Color32 { current().status_green }
#[inline]
pub fn status_amber() -> Color32 { current().status_amber }
#[inline]
pub fn status_red() -> Color32 { current().status_red }
#[inline]
pub fn status_cyan() -> Color32 { current().status_cyan }

pub fn parse_hex_color(hex: &str) -> Option<Color32> {
    let s = hex.trim().trim_start_matches('#');
    if s.len() != 6 {
        return None;
    }
    let r = u8::from_str_radix(&s[0..2], 16).ok()?;
    let g = u8::from_str_radix(&s[2..4], 16).ok()?;
    let b = u8::from_str_radix(&s[4..6], 16).ok()?;
    Some(Color32::from_rgb(r, g, b))
}

pub fn apply_theme(ctx: &egui::Context, id: ThemeId) {
    ACTIVE_THEME.store(id.index(), Ordering::Release);
    if !FONTS_LOADED.swap(true, Ordering::AcqRel) {
        load_windows_fonts(ctx);
    }

    let p = id.palette();
    let mut style = Style::default();
    let mut visuals = if p.is_light {
        Visuals::light()
    } else {
        Visuals::dark()
    };

    visuals.dark_mode = !p.is_light;
    // Clean typography: light vertical hinting + 1/4-px subpixel binning for smooth kerning on Inter,
    // paired with Gamma(0.66) for dark themes and linear Gamma(1.0) for light themes.
    visuals.text_options.font_hinting = true;
    visuals.text_options.subpixel_binning = true;
    visuals.text_options.color_transfer_function =
        egui::epaint::FontColorTransferFunction::Gamma(if p.is_light { 1.0 } else { 0.66 });
    visuals.override_text_color = Some(p.text_primary);
    visuals.panel_fill = p.bg_canvas;
    visuals.window_fill = p.bg_elevated;
    visuals.faint_bg_color = p.bg_sidebar;
    visuals.extreme_bg_color = p.bg_input;
    visuals.window_stroke = Stroke::new(1.0, p.border_strong);
    visuals.window_corner_radius = CornerRadius::same(8);
    visuals.menu_corner_radius = CornerRadius::same(6);
    visuals.selection.bg_fill = p.accent_soft;
    visuals.selection.stroke = Stroke::new(1.0, p.accent);
    visuals.hyperlink_color = p.status_cyan;

    visuals.widgets.noninteractive.bg_fill = p.bg_elevated;
    visuals.widgets.noninteractive.weak_bg_fill = p.bg_sidebar;
    visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0, p.border_subtle);
    visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0, p.text_secondary);
    visuals.widgets.noninteractive.corner_radius = CornerRadius::same(5);

    visuals.widgets.inactive.bg_fill = p.bg_elevated;
    visuals.widgets.inactive.weak_bg_fill = Color32::TRANSPARENT;
    visuals.widgets.inactive.bg_stroke = Stroke::new(1.0, p.border_subtle);
    visuals.widgets.inactive.fg_stroke = Stroke::new(1.0, p.text_primary);
    visuals.widgets.inactive.corner_radius = CornerRadius::same(5);

    visuals.widgets.hovered.bg_fill = p.bg_hover;
    visuals.widgets.hovered.weak_bg_fill = p.bg_hover;
    visuals.widgets.hovered.bg_stroke = Stroke::new(1.0, p.border_strong);
    visuals.widgets.hovered.fg_stroke = Stroke::new(1.0, p.text_primary);
    visuals.widgets.hovered.corner_radius = CornerRadius::same(5);

    visuals.widgets.active.bg_fill = p.bg_selected;
    visuals.widgets.active.weak_bg_fill = p.bg_selected;
    visuals.widgets.active.bg_stroke = Stroke::new(1.0, p.accent);
    visuals.widgets.active.fg_stroke = Stroke::new(1.0, p.text_primary);
    visuals.widgets.active.corner_radius = CornerRadius::same(5);

    style.visuals = visuals;
    style.text_styles.insert(
        egui::TextStyle::Body,
        egui::FontId::new(14.0, FontFamily::Proportional),
    );
    style.text_styles.insert(
        egui::TextStyle::Button,
        egui::FontId::new(14.0, FontFamily::Proportional),
    );
    style.text_styles.insert(
        egui::TextStyle::Small,
        egui::FontId::new(12.0, FontFamily::Proportional),
    );
    style.text_styles.insert(
        egui::TextStyle::Monospace,
        egui::FontId::new(14.0, FontFamily::Monospace),
    );
    style.text_styles.insert(
        egui::TextStyle::Heading,
        egui::FontId::new(20.0, FontFamily::Proportional),
    );
    style.spacing.item_spacing = egui::vec2(6.0, 6.0);
    style.spacing.button_padding = egui::vec2(10.0, 5.0);
    style.spacing.indent = 14.0;
    style.spacing.scroll.bar_width = 6.0;
    style.spacing.scroll.floating = true;

    let egui_t = if p.is_light {
        egui::Theme::Light
    } else {
        egui::Theme::Dark
    };
    ctx.set_theme(egui_t);
    ctx.set_style_of(egui_t, style);
    ctx.tessellation_options_mut(|o| {
        o.round_text_to_pixels = true;
    });
}

fn load_windows_fonts(ctx: &egui::Context) {
    static INTER_VAR_TTF: &[u8] = include_bytes!("../../assets/fonts/Inter-Variable.ttf");
    static JETBRAINS_MONO_REGULAR_TTF: &[u8] =
        include_bytes!("../../assets/fonts/JetBrainsMono-Regular.ttf");
    static JETBRAINS_MONO_BOLD_TTF: &[u8] =
        include_bytes!("../../assets/fonts/JetBrainsMono-Bold.ttf");

    let mut fonts = FontDefinitions::default();

    let light_hinting = egui::epaint::text::HintingTarget::Smooth(
        egui::epaint::text::SmoothHinting {
            light: true,
            symmetric_rendering: true,
            preserve_linear_metrics: true,
        },
    );

    let ui_tweak = egui::FontTweak {
        hinting: Some(true),
        hinting_target: light_hinting,
        subpixel_binning: Some(true),
        coords: egui::epaint::text::VariationCoords::new([
            (b"wght", 400.0),
            (b"opsz", 14.0),
        ]),
        ..Default::default()
    };

    let ui_semibold_tweak = egui::FontTweak {
        hinting: Some(true),
        hinting_target: light_hinting,
        subpixel_binning: Some(true),
        coords: egui::epaint::text::VariationCoords::new([
            (b"wght", 600.0),
            (b"opsz", 28.0),
        ]),
        ..Default::default()
    };

    let mono_tweak = egui::FontTweak {
        hinting: Some(true),
        hinting_target: light_hinting,
        subpixel_binning: Some(false),
        ..Default::default()
    };

    let mut ui_data = FontData::from_static(INTER_VAR_TTF);
    ui_data.tweak = ui_tweak;
    fonts
        .font_data
        .insert("ghostdeck_ui".to_owned(), ui_data.into());
    fonts
        .families
        .entry(FontFamily::Proportional)
        .or_default()
        .insert(0, "ghostdeck_ui".to_owned());

    let mut ui_sb_data = FontData::from_static(INTER_VAR_TTF);
    ui_sb_data.tweak = ui_semibold_tweak;
    fonts
        .font_data
        .insert("ghostdeck_ui_semibold".to_owned(), ui_sb_data.into());
    fonts.families.insert(
        FontFamily::Name("ui_semibold".into()),
        vec!["ghostdeck_ui_semibold".to_owned()],
    );

    let mut mono_data = FontData::from_static(JETBRAINS_MONO_REGULAR_TTF);
    mono_data.tweak = mono_tweak.clone();
    fonts
        .font_data
        .insert("ghostdeck_mono".to_owned(), mono_data.into());
    fonts
        .families
        .entry(FontFamily::Monospace)
        .or_default()
        .insert(0, "ghostdeck_mono".to_owned());

    let mut mono_bold_data = FontData::from_static(JETBRAINS_MONO_BOLD_TTF);
    mono_bold_data.tweak = mono_tweak;
    fonts
        .font_data
        .insert("ghostdeck_mono_bold".to_owned(), mono_bold_data.into());
    fonts.families.insert(
        FontFamily::Name("mono_bold".into()),
        vec!["ghostdeck_mono_bold".to_owned()],
    );

    ctx.set_fonts(fonts);
}
