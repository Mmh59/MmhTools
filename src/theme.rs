use crate::settings::ThemeMode;
use egui::{Color32, Margin, Rounding, Shadow, Stroke, Visuals};

pub struct Palette;

impl Palette {
    pub const BORDER_HOVER: Color32 = Color32::from_rgb(72, 72, 82);
    pub const ACCENT: Color32 = Color32::from_rgb(59, 130, 246);
    pub const ACCENT_SOFT: Color32 = Color32::from_rgb(30, 42, 62);
    pub const SUCCESS: Color32 = Color32::from_rgb(34, 197, 94);
    pub const SUCCESS_SOFT: Color32 = Color32::from_rgb(22, 45, 34);
    pub const WARNING: Color32 = Color32::from_rgb(234, 179, 8);
    pub const DANGER: Color32 = Color32::from_rgb(239, 68, 68);
    pub const DANGER_SOFT: Color32 = Color32::from_rgb(48, 24, 24);

    // Textes
    pub const TEXT_PRIMARY: Color32 = Color32::from_rgb(244, 244, 245);
    pub const TEXT_SECONDARY: Color32 = Color32::from_rgb(161, 161, 170);
    pub const TEXT_MUTED: Color32 = Color32::from_rgb(113, 113, 122);

    // Couleurs configurables dynamiquement selon le thème
    pub const BG_BASE: Color32 = Color32::from_rgb(24, 24, 27);
    #[allow(dead_code)]
    pub const BG_SIDEBAR: Color32 = Color32::from_rgb(20, 20, 22);
    pub const BG_SURFACE: Color32 = Color32::from_rgb(32, 32, 36);
    pub const BG_ELEVATED: Color32 = Color32::from_rgb(39, 39, 44);
    pub const BG_INPUT: Color32 = Color32::from_rgb(18, 18, 20);
    pub const BORDER: Color32 = Color32::from_rgb(46, 46, 52);
}

pub struct ThemeColors {
    pub bg_base: Color32,
    pub bg_sidebar: Color32,
    pub bg_surface: Color32,
    pub bg_elevated: Color32,
    pub bg_input: Color32,
    pub border: Color32,
}

impl ThemeColors {
    pub fn for_mode(mode: ThemeMode) -> Self {
        match mode {
            ThemeMode::DarkZinc => Self {
                bg_base: Color32::from_rgb(24, 24, 27),
                bg_sidebar: Color32::from_rgb(20, 20, 22),
                bg_surface: Color32::from_rgb(32, 32, 36),
                bg_elevated: Color32::from_rgb(39, 39, 44),
                bg_input: Color32::from_rgb(18, 18, 20),
                border: Color32::from_rgb(46, 46, 52),
            },
            ThemeMode::DarkSlate => Self {
                bg_base: Color32::from_rgb(15, 23, 42),
                bg_sidebar: Color32::from_rgb(11, 17, 32),
                bg_surface: Color32::from_rgb(30, 41, 59),
                bg_elevated: Color32::from_rgb(51, 65, 85),
                bg_input: Color32::from_rgb(15, 23, 42),
                border: Color32::from_rgb(51, 65, 85),
            },
            ThemeMode::DarkTrueBlack => Self {
                bg_base: Color32::from_rgb(0, 0, 0),
                bg_sidebar: Color32::from_rgb(8, 8, 8),
                bg_surface: Color32::from_rgb(18, 18, 18),
                bg_elevated: Color32::from_rgb(28, 28, 28),
                bg_input: Color32::from_rgb(12, 12, 12),
                border: Color32::from_rgb(38, 38, 38),
            },
        }
    }
}

pub fn setup_fonts(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();

    #[cfg(windows)]
    {
        if let Ok(font_data) = std::fs::read("C:\\Windows\\Fonts\\segoeui.ttf") {
            fonts.font_data.insert(
                "segoe_ui".to_owned(),
                std::sync::Arc::new(egui::FontData::from_owned(font_data)),
            );
            fonts
                .families
                .entry(egui::FontFamily::Proportional)
                .or_default()
                .insert(0, "segoe_ui".to_owned());
        }

        if let Ok(emoji_data) = std::fs::read("C:\\Windows\\Fonts\\seguiemj.ttf") {
            fonts.font_data.insert(
                "segoe_emoji".to_owned(),
                std::sync::Arc::new(egui::FontData::from_owned(emoji_data)),
            );
            fonts
                .families
                .entry(egui::FontFamily::Proportional)
                .or_default()
                .push("segoe_emoji".to_owned());
        }
    }

    ctx.set_fonts(fonts);
}

pub fn apply_theme(ctx: &egui::Context, mode: ThemeMode) {
    setup_fonts(ctx);
    let colors = ThemeColors::for_mode(mode);
    let mut style = (*ctx.style()).clone();

    style.visuals = Visuals::dark();
    style.visuals.panel_fill = colors.bg_base;
    style.visuals.window_fill = colors.bg_surface;
    style.visuals.extreme_bg_color = colors.bg_input;
    style.visuals.faint_bg_color = colors.bg_surface;

    style.visuals.widgets.noninteractive.bg_fill = colors.bg_surface;
    style.visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, colors.border);
    style.visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, Palette::TEXT_SECONDARY);
    style.visuals.widgets.noninteractive.rounding = Rounding::same(6.0);

    style.visuals.widgets.inactive.bg_fill = colors.bg_surface;
    style.visuals.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, colors.border);
    style.visuals.widgets.inactive.fg_stroke = Stroke::new(1.0_f32, Palette::TEXT_PRIMARY);
    style.visuals.widgets.inactive.rounding = Rounding::same(6.0);

    style.visuals.widgets.hovered.bg_fill = colors.bg_elevated;
    style.visuals.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, Palette::BORDER_HOVER);
    style.visuals.widgets.hovered.fg_stroke = Stroke::new(1.0_f32, Palette::TEXT_PRIMARY);
    style.visuals.widgets.hovered.rounding = Rounding::same(6.0);

    style.visuals.widgets.active.bg_fill = colors.bg_elevated;
    style.visuals.widgets.active.bg_stroke = Stroke::new(1.0_f32, Palette::ACCENT);
    style.visuals.widgets.active.fg_stroke = Stroke::new(1.0_f32, Palette::TEXT_PRIMARY);
    style.visuals.widgets.active.rounding = Rounding::same(6.0);

    // Curseur pointeur automatique pour tous les éléments interactifs
    style.visuals.interact_cursor = Some(egui::CursorIcon::PointingHand);

    style.visuals.selection.bg_fill = Palette::ACCENT;
    style.visuals.selection.stroke = Stroke::new(1.0_f32, Palette::TEXT_PRIMARY);

    style.visuals.window_rounding = Rounding::same(8.0);
    style.visuals.window_shadow = Shadow {
        offset: egui::vec2(0.0, 4.0),
        blur: 16.0,
        spread: 0.0,
        color: Color32::from_black_alpha(80),
    };

    style.spacing.item_spacing = egui::vec2(8.0, 8.0);
    style.spacing.button_padding = egui::vec2(12.0, 6.0);
    style.spacing.window_margin = Margin::same(14.0);

    ctx.set_style(style);
}

pub fn card_frame() -> egui::Frame {
    egui::Frame::none()
        .fill(Palette::BG_SURFACE)
        .stroke(Stroke::new(1.0_f32, Palette::BORDER))
        .rounding(Rounding::same(8.0))
        .inner_margin(Margin::same(14.0))
}

pub fn status_tag(ui: &mut egui::Ui, text: &str, fg: Color32, bg: Color32) {
    egui::Frame::none()
        .fill(bg)
        .rounding(Rounding::same(4.0))
        .inner_margin(Margin::symmetric(7.0, 2.5))
        .show(ui, |ui| {
            ui.label(
                egui::RichText::new(text)
                    .size(11.0)
                    .color(fg),
            );
        });
}
