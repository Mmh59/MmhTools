use egui::{Color32, CursorIcon, Response, Rounding, Stroke, Ui, Vec2, WidgetText};

/// Animation douce de transition de couleur (lerp RGBA)
pub fn lerp_color(a: Color32, b: Color32, t: f32) -> Color32 {
    let t = t.clamp(0.0, 1.0);
    Color32::from_rgba_premultiplied(
        (a.r() as f32 * (1.0 - t) + b.r() as f32 * t).round() as u8,
        (a.g() as f32 * (1.0 - t) + b.g() as f32 * t).round() as u8,
        (a.b() as f32 * (1.0 - t) + b.b() as f32 * t).round() as u8,
        (a.a() as f32 * (1.0 - t) + b.a() as f32 * t).round() as u8,
    )
}

pub struct AnimatedButton {
    text: WidgetText,
    idle_bg: Color32,
    hover_bg: Color32,
    idle_text_color: Color32,
    hover_text_color: Color32,
    stroke: Stroke,
    rounding: Rounding,
    min_size: Vec2,
}

impl AnimatedButton {
    pub fn new(text: impl Into<WidgetText>) -> Self {
        Self {
            text: text.into(),
            idle_bg: Color32::from_rgb(32, 32, 36),
            hover_bg: Color32::from_rgb(46, 46, 54),
            idle_text_color: Color32::from_rgb(228, 228, 231),
            hover_text_color: Color32::WHITE,
            stroke: Stroke::NONE,
            rounding: Rounding::same(4.0),
            min_size: Vec2::new(0.0, 26.0),
        }
    }

    pub fn primary(text: impl Into<WidgetText>) -> Self {
        Self {
            text: text.into(),
            idle_bg: Color32::from_rgb(59, 130, 246),
            hover_bg: Color32::from_rgb(79, 145, 255),
            idle_text_color: Color32::WHITE,
            hover_text_color: Color32::WHITE,
            stroke: Stroke::NONE,
            rounding: Rounding::same(4.0),
            min_size: Vec2::new(0.0, 28.0),
        }
    }

    pub fn subtle(text: impl Into<WidgetText>) -> Self {
        Self {
            text: text.into(),
            idle_bg: Color32::TRANSPARENT,
            hover_bg: Color32::from_rgb(39, 39, 44),
            idle_text_color: Color32::from_rgb(161, 161, 170),
            hover_text_color: Color32::from_rgb(244, 244, 245),
            stroke: Stroke::NONE,
            rounding: Rounding::same(4.0),
            min_size: Vec2::new(0.0, 26.0),
        }
    }

    pub fn bg(mut self, idle: Color32, hover: Color32) -> Self {
        self.idle_bg = idle;
        self.hover_bg = hover;
        self
    }

    pub fn text_color(mut self, idle: Color32, hover: Color32) -> Self {
        self.idle_text_color = idle;
        self.hover_text_color = hover;
        self
    }

    pub fn stroke(mut self, stroke: Stroke) -> Self {
        self.stroke = stroke;
        self
    }

    #[allow(dead_code)]
    pub fn rounding(mut self, rounding: Rounding) -> Self {
        self.rounding = rounding;
        self
    }

    pub fn min_size(mut self, size: Vec2) -> Self {
        self.min_size = size;
        self
    }

    pub fn show(self, ui: &mut Ui) -> Response {
        let padding = ui.spacing().button_padding;
        let wrap_width = ui.available_width();
        let text = self.text.into_galley(ui, None, wrap_width, egui::TextStyle::Button);
        let desired_size = text.size() + padding * 2.0;
        let size = desired_size.max(self.min_size);

        let (rect, response) = ui.allocate_exact_size(size, egui::Sense::click());

        if response.hovered() {
            ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
        }

        let hover_anim = ui.ctx().animate_bool_with_time(response.id, response.hovered(), 0.12);

        if ui.is_rect_visible(rect) {
            let bg_color = lerp_color(self.idle_bg, self.hover_bg, hover_anim);
            let text_color = lerp_color(self.idle_text_color, self.hover_text_color, hover_anim);

            ui.painter().rect(rect, self.rounding, bg_color, self.stroke);

            let text_pos = ui
                .layout()
                .align_size_within_rect(text.size(), rect.shrink2(padding))
                .min;

            ui.painter().galley(text_pos, text, text_color);
        }

        response
    }
}
