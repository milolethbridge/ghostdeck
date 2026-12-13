//! Dark-first minimalist theme (Linear / Zed / Ghostty aesthetic).

use egui::{Color32, CornerRadius, FontData, FontDefinitions, FontFamily, Stroke, Style, Visuals};

pub const BG_CANVAS: Color32 = Color32::from_rgb(0x0B, 0x0D, 0x11);
pub const BG_SIDEBAR: Color32 = Color32::from_rgb(0x0E, 0x11, 0x17);
pub const BG_ELEVATED: Color32 = Color32::from_rgb(0x14, 0x18, 0x22);
pub const BG_INPUT: Color32 = Color32::from_rgb(0x10, 0x13, 0x1B);
pub const BG_HOVER: Color32 = Color32::from_rgb(0x1B, 0x20, 0x2D);
pub const BG_SELECTED: Color32 = Color32::from_rgb(0x1F, 0x27, 0x3B);
pub const CLOSE_HOVER_BG: Color32 = Color32::from_rgb(0xC4, 0x2B, 0x1C);

pub const BORDER_SUBTLE: Color32 = Color32::from_rgb(0x21, 0x26, 0x34);
pub const BORDER_STRONG: Color32 = Color32::from_rgb(0x31, 0x38, 0x4C);

pub const TEXT_PRIMARY: Color32 = Color32::from_rgb(0xF3, 0xF5, 0xFA);
pub const TEXT_SECONDARY: Color32 = Color32::from_rgb(0xD0, 0xD7, 0xE5);
pub const TEXT_MUTED: Color32 = Color32::from_rgb(0x9B, 0xA5, 0xBA);

pub const ACCENT: Color32 = Color32::from_rgb(0x6E, 0x8B, 0xFF);
pub const ACCENT_SOFT: Color32 = Color32::from_rgb(0x23, 0x2D, 0x4B);

pub const STATUS_GREEN: Color32 = Color32::from_rgb(0x34, 0xD3, 0x99);
pub const STATUS_AMBER: Color32 = Color32::from_rgb(0xFB, 0xBF, 0x24);
pub const STATUS_RED: Color32 = Color32::from_rgb(0xF8, 0x71, 0x71);
pub const STATUS_CYAN: Color32 = Color32::from_rgb(0x38, 0xBD, 0xF8);

pub const TAG_SWATCHES: &[(&str, &str)] = &[
    ("Slate", "#64748B"),
    ("Sky", "#38BDF8"),
    ("Indigo", "#818CF8"),
    ("Emerald", "#34D399"),
    ("Amber", "#FBBF24"),
    ("Rose", "#FB7185"),
    ("Violet", "#C084FC"),
];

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

pub fn apply_theme(ctx: &egui::Context) {
    load_windows_fonts(ctx);

    let mut style = Style::default();
    let mut visuals = Visuals::dark();

    visuals.dark_mode = true;
    // Clean dark-mode typography: light vertical hinting + 1/4-px subpixel binning for smooth
    // kerning on Inter, paired with tight Gamma(0.66) so small 12-14px text stays open and crisp.
    visuals.text_options.font_hinting = true;
    visuals.text_options.subpixel_binning = true;
    visuals.text_options.color_transfer_function =
        egui::epaint::FontColorTransferFunction::Gamma(0.66);
    visuals.override_text_color = Some(TEXT_PRIMARY);
    visuals.panel_fill = BG_CANVAS;
    visuals.window_fill = BG_ELEVATED;
    visuals.faint_bg_color = BG_SIDEBAR;
    visuals.extreme_bg_color = BG_INPUT;
    visuals.window_stroke = Stroke::new(1.0, BORDER_STRONG);
    visuals.window_corner_radius = CornerRadius::same(8);
    visuals.menu_corner_radius = CornerRadius::same(6);
    visuals.selection.bg_fill = ACCENT_SOFT;
    visuals.selection.stroke = Stroke::new(1.0, ACCENT);
    visuals.hyperlink_color = STATUS_CYAN;

    visuals.widgets.noninteractive.bg_fill = BG_ELEVATED;
    visuals.widgets.noninteractive.weak_bg_fill = BG_SIDEBAR;
    visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0, BORDER_SUBTLE);
    visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0, TEXT_SECONDARY);
    visuals.widgets.noninteractive.corner_radius = CornerRadius::same(5);

    visuals.widgets.inactive.bg_fill = BG_ELEVATED;
    visuals.widgets.inactive.weak_bg_fill = Color32::TRANSPARENT;
    visuals.widgets.inactive.bg_stroke = Stroke::new(1.0, BORDER_SUBTLE);
    visuals.widgets.inactive.fg_stroke = Stroke::new(1.0, TEXT_PRIMARY);
    visuals.widgets.inactive.corner_radius = CornerRadius::same(5);

    visuals.widgets.hovered.bg_fill = BG_HOVER;
    visuals.widgets.hovered.weak_bg_fill = BG_HOVER;
    visuals.widgets.hovered.bg_stroke = Stroke::new(1.0, BORDER_STRONG);
    visuals.widgets.hovered.fg_stroke = Stroke::new(1.0, TEXT_PRIMARY);
    visuals.widgets.hovered.corner_radius = CornerRadius::same(5);

    visuals.widgets.active.bg_fill = BG_SELECTED;
    visuals.widgets.active.weak_bg_fill = BG_SELECTED;
    visuals.widgets.active.bg_stroke = Stroke::new(1.0, ACCENT);
    visuals.widgets.active.fg_stroke = Stroke::new(1.0, TEXT_PRIMARY);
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

    ctx.set_theme(egui::Theme::Dark);
    ctx.set_style_of(egui::Theme::Dark, style);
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

    // Light vertical-only hinting preserves Inter & JetBrains Mono's clean geometric curves
    // without distorting small bowls (a, e, s, o) while snapping baselines cleanly.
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

    // Embedded Inter (Regular 400 Text + SemiBold 600 Display) — crisp dark-mode UI sans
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

    // Embedded JetBrains Mono (Regular + Bold) — clean tall x-height monospace for badges & terminal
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
