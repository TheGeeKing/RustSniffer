//! Buttons of the toolbar: a drawn icon, with its name below or on hover.

use eframe::egui::{
    self, Align2, Color32, Context, FontDefinitions, FontFamily, FontId, Role, Sense, TextStyle,
    Ui, WidgetInfo, vec2,
};

pub use egui_phosphor::fill as icons;

const FONT: &str = "icons";
const ICON_SIZE: f32 = 20.0;

pub const BLUE: Color32 = Color32::from_rgb(0x6d, 0xb3, 0xf2);
pub const YELLOW: Color32 = Color32::from_rgb(0xf2, 0xc0, 0x63);
pub const GREEN: Color32 = Color32::from_rgb(0x7f, 0xc9, 0x7f);
pub const RED: Color32 = Color32::from_rgb(0xf0, 0x7a, 0x6c);
pub const ORANGE: Color32 = Color32::from_rgb(0xf0, 0x9a, 0x5c);
pub const PURPLE: Color32 = Color32::from_rgb(0xc3, 0xa6, 0xf0);

/// Makes the icons available, in a family of their own. Another `version` makes
/// egui draw all letters again, for a graphics card that has none of them.
pub fn install_icons(ctx: &Context, version: u32) {
    let mut fonts = FontDefinitions::default();
    let data = egui::FontData::from_static(egui_phosphor::Variant::Fill.font_bytes());
    fonts.font_data.insert(FONT.into(), data.into());
    fonts.families.insert(FontFamily::Name(FONT.into()), vec![FONT.into()]);
    fonts.families.insert(FontFamily::Name(format!("{FONT} {version}").into()), vec![FONT.into()]);
    ctx.set_fonts(fonts);
}

pub struct Tool {
    pub icon: &'static str,
    pub label: &'static str,
    pub hint: &'static str,
    pub color: Color32,
    pub enabled: bool,
    /// State of a button that stays down, or `None` for a simple action.
    pub on: Option<bool>,
}

/// Height of a row of buttons.
pub fn height(labels: bool) -> f32 {
    if labels { 44.0 } else { 30.0 }
}

impl Tool {
    /// Shows the button. Returns true if it was clicked.
    pub fn show(self, ui: &mut Ui, labels: bool) -> bool {
        let font = FontId::proportional(11.0);
        let text = |ui: &Ui, color| {
            ui.painter().layout_no_wrap(self.label.to_owned(), font.clone(), color)
        };
        let width =
            if labels { (text(ui, Color32::WHITE).size().x + 10.0).max(42.0) } else { 32.0 };
        let sense = if self.enabled { Sense::click() } else { Sense::hover() };
        let (rect, response) = ui.allocate_exact_size(vec2(width, height(labels)), sense);
        response.widget_info(|| match self.on {
            Some(on) => WidgetInfo::selected(Role::Button, self.enabled, on, self.label),
            None => WidgetInfo::labeled(Role::Button, self.enabled, self.label),
        });

        let visuals = ui.visuals();
        let hovered = self.enabled && (response.hovered() || response.has_focus());
        let fill = if self.on == Some(true) {
            visuals.selection.bg_fill.gamma_multiply(if hovered { 1.0 } else { 0.8 })
        } else if hovered {
            visuals.widgets.hovered.weak_bg_fill
        } else {
            Color32::TRANSPARENT
        };
        let (icon_color, text_color) = if self.enabled {
            (self.color, visuals.widgets.inactive.text_color())
        } else {
            let gray = visuals.weak_text_color().gamma_multiply(0.6);
            (gray, gray)
        };
        ui.painter().rect_filled(rect, 5.0, fill);
        let shift = if response.is_pointer_button_down_on() { 1.0 } else { 0.0 };
        let center = if labels { rect.center_top() + vec2(0.0, 16.0) } else { rect.center() };
        let icon_font = FontId::new(ICON_SIZE, FontFamily::Name(FONT.into()));
        let center = center + vec2(0.0, shift);
        ui.painter().text(center, Align2::CENTER_CENTER, self.icon, icon_font, icon_color);
        if labels {
            let galley = text(ui, text_color);
            let left = rect.center().x - galley.size().x / 2.0;
            let top = rect.bottom() - 3.0 - galley.size().y + shift;
            ui.painter().galley(egui::pos2(left, top), galley, text_color);
        }

        let clicked = response.clicked();
        // Without labels, the name is only in the hint.
        if labels {
            response.on_hover_text(self.hint);
        } else {
            response.on_hover_ui(|ui| {
                ui.strong(self.label);
                ui.label(self.hint);
            });
        }
        clicked
    }
}

/// Line between two groups of buttons.
pub fn separator(ui: &mut Ui, labels: bool) {
    let (rect, _) = ui.allocate_exact_size(vec2(9.0, height(labels)), Sense::hover());
    let stroke = ui.visuals().widgets.noninteractive.bg_stroke;
    ui.painter().vline(rect.center().x, rect.shrink2(vec2(0.0, 5.0)).y_range(), stroke);
}

/// Number between two buttons.
pub fn number(ui: &mut Ui, value: u16, hint: &str, labels: bool) {
    let (rect, response) = ui.allocate_exact_size(vec2(18.0, height(labels)), Sense::hover());
    let font = TextStyle::Body.resolve(ui.style());
    let color = ui.visuals().text_color();
    ui.painter().text(rect.center(), Align2::CENTER_CENTER, value, font, color);
    response.on_hover_text(hint);
}
