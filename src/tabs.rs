//! The tab strip. Tabs can be dragged to reorder them, or off the strip to
//! give them a window of their own.

use std::f32::consts::TAU;

use eframe::egui::text::{LayoutJob, TextFormat, TextWrapping};
use eframe::egui::{
    self, Align2, Color32, CornerRadius, CursorIcon, FontId, Id, Pos2, Rect, Role, Sense, Stroke,
    Ui, WidgetInfo, pos2, vec2,
};

const HEIGHT: f32 = 34.0;
const MIN_WIDTH: f32 = 80.0;
const MAX_WIDTH: f32 = 210.0;
const GAP: f32 = 2.0;
/// How far from the strip a tab has to be dropped to leave it.
const TEAR_DISTANCE: f32 = 40.0;

/// What the scan behind a view is doing.
#[derive(Clone, Copy, PartialEq)]
pub enum Activity {
    Idle,
    /// Working, without knowing how much is left.
    Busy,
    /// Share that is done, from 0 to 1.
    Progress(f32),
}

pub struct Tab {
    pub id: u64,
    pub icon: &'static str,
    pub title: String,
    pub hint: String,
    pub activity: Activity,
}

#[derive(Debug, PartialEq)]
pub enum Action {
    New,
    Select(u64),
    Close(u64),
    CloseOthers(u64),
    /// Moves a tab to a position in the strip.
    Move(u64, usize),
    /// Opens a tab in its own window, at a position on the screen if known.
    Detach(u64, Option<Pos2>),
}

pub fn show(ui: &mut Ui, tabs: &[Tab], active: u64) -> Option<Action> {
    let mut action = None;
    let strip = ui.available_rect_before_wrap();
    let strip = Rect::from_min_size(strip.min, vec2(strip.width(), HEIGHT));
    ui.painter().rect_filled(strip, 0.0, strip_color(ui));
    let room = strip.width() - HEIGHT - 8.0;
    let width = (room / tabs.len().max(1) as f32 - GAP).clamp(MIN_WIDTH, MAX_WIDTH);
    let builder = egui::UiBuilder::new().max_rect(strip);
    ui.scope_builder(builder, |ui| {
        ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
        egui::ScrollArea::horizontal()
            .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
            .show(ui, |ui| {
                let size = vec2((width + GAP) * tabs.len() as f32 + HEIGHT + 8.0, HEIGHT);
                let (area, _) = ui.allocate_exact_size(size, Sense::hover());
                let start = area.min + vec2(6.0, 4.0);
                let slot = |i: usize| {
                    let left = start.x + (width + GAP) * i as f32;
                    Rect::from_min_size(pos2(left, start.y), vec2(width, HEIGHT - 4.0))
                };
                for (i, tab) in tabs.iter().enumerate() {
                    let new = one_tab(ui, tab, slot(i), tab.id == active, strip, &|x| {
                        let place = (x - start.x) / (width + GAP);
                        (place.max(0.0) as usize).min(tabs.len() - 1)
                    });
                    match new {
                        Some(Action::Move(_, to)) if to == i => {}
                        Some(new) => action = Some(new),
                        None => {}
                    }
                }
                if add_button(ui, slot(tabs.len()).left_top()) {
                    action = Some(Action::New);
                }
                keep_active_in_view(ui, tabs, active, slot);
            });
    });
    ui.advance_cursor_after_rect(strip);
    action
}

fn one_tab(
    ui: &mut Ui,
    tab: &Tab,
    slot: Rect,
    is_active: bool,
    strip: Rect,
    place_at: &dyn Fn(f32) -> usize,
) -> Option<Action> {
    let id = Id::unique(("tab", tab.id));
    let mut action = None;
    let response = ui.interact(slot, id, Sense::click_and_drag());
    let close_rect =
        Rect::from_center_size(slot.right_center() - vec2(15.0, 0.0), vec2(18.0, 18.0));
    let close = ui.interact(close_rect, id.with("close"), Sense::click());
    response.widget_info(|| WidgetInfo::selected(Role::Tab, true, is_active, &tab.title));
    close.widget_info(|| WidgetInfo::labeled(Role::Button, true, format!("Close {}", tab.title)));

    if response.clicked() || response.drag_started() {
        action = Some(Action::Select(tab.id));
    }
    if close.clicked() || response.middle_clicked() {
        action = Some(Action::Close(tab.id));
    }

    let mut rect = slot;
    let pointer = ui.input(|i| i.pointer.latest_pos());
    if (response.dragged() || response.drag_stopped())
        && let Some(pointer) = pointer
    {
        // Where on the tab it was picked up. Kept, since the slot moves along.
        let grabbed = id.with("grabbed");
        if response.drag_started() {
            let origin = ui.input(|i| i.pointer.press_origin()).unwrap_or(pointer);
            ui.data_mut(|data| data.insert_temp(grabbed, origin.x - slot.left()));
        }
        let offset = ui.data(|data| data.get_temp(grabbed)).unwrap_or(0.0);
        let torn = !strip.expand(TEAR_DISTANCE).contains(pointer);
        if response.drag_stopped() {
            if torn {
                let window = ui.input(|i| i.viewport().inner_rect);
                let grip = vec2(offset, HEIGHT / 2.0);
                action =
                    Some(Action::Detach(tab.id, window.map(|w| w.min + pointer.to_vec2() - grip)));
            }
        } else {
            rect = Rect::from_min_size(pos2(pointer.x - offset, slot.top()), slot.size());
            if torn {
                tear_hint(ui, pointer);
            } else if !response.drag_started() {
                action = Some(Action::Move(tab.id, place_at(rect.center().x)));
            }
            ui.ctx().set_cursor_icon(CursorIcon::Grabbing);
        }
    }

    let hovered = response.hovered() || close.hovered();
    // The dragged tab floats above its neighbors.
    let painter = if response.dragged() {
        ui.ctx().layer_painter(egui::LayerId::new(egui::Order::Foreground, id.with("floating")))
    } else {
        ui.painter().clone()
    };
    paint(ui, &painter, tab, rect, is_active, hovered);
    if (is_active || hovered) && !response.dragged() {
        paint_close(ui, &painter, close_rect, close.hovered());
    }

    response.context_menu(|ui| {
        if ui.button("Open in its own window").clicked() {
            action = Some(Action::Detach(tab.id, None));
            ui.close();
        }
        ui.separator();
        if ui.button("Close").clicked() {
            action = Some(Action::Close(tab.id));
            ui.close();
        }
        if ui.button("Close others").clicked() {
            action = Some(Action::CloseOthers(tab.id));
            ui.close();
        }
    });
    if !response.dragged() {
        response.on_hover_text(&tab.hint);
    }
    action
}

fn paint(ui: &Ui, painter: &egui::Painter, tab: &Tab, rect: Rect, is_active: bool, hovered: bool) {
    let visuals = ui.visuals();
    let fill = if is_active {
        visuals.panel_fill
    } else if hovered {
        strip_color(ui).lerp_to_gamma(visuals.panel_fill, 0.6)
    } else {
        strip_color(ui)
    };
    let corners = CornerRadius { nw: 8, ne: 8, sw: 0, se: 0 };
    painter.rect_filled(rect, corners, fill);
    let accent = visuals.selection.bg_fill.lerp_to_gamma(Color32::WHITE, 0.25);
    if !is_active && !hovered {
        let line = Stroke::new(1.0, visuals.widgets.noninteractive.bg_stroke.color);
        painter.vline(rect.right() + GAP / 2.0, rect.shrink2(vec2(0.0, 8.0)).y_range(), line);
    }

    let icon_center = rect.left_center() + vec2(17.0, 0.0);
    let color = if is_active { visuals.strong_text_color() } else { visuals.text_color() };
    match tab.activity {
        Activity::Idle => {
            painter.text(
                icon_center,
                Align2::CENTER_CENTER,
                tab.icon,
                FontId::proportional(14.0),
                color,
            );
        }
        // The app redraws while scanning, which keeps this turning.
        activity => {
            let (start, share) = match activity {
                Activity::Progress(share) => (-TAU / 4.0, share.clamp(0.03, 1.0)),
                _ => (ui.input(|i| i.time) as f32 * 5.0, 0.3),
            };
            let ring = visuals.widgets.noninteractive.bg_stroke.color;
            painter.circle_stroke(icon_center, 6.0, Stroke::new(2.0, ring));
            let points = (0..=24).map(|i| {
                let angle = start + TAU * share * i as f32 / 24.0;
                icon_center + vec2(angle.cos(), angle.sin()) * 6.0
            });
            painter.add(egui::Shape::line(points.collect(), Stroke::new(2.0, accent)));
        }
    }

    let format = TextFormat::simple(FontId::proportional(13.0), color);
    let mut job = LayoutJob::single_section(tab.title.clone(), format);
    // Kept clear of the close button, so that hovering does not move the text.
    job.wrap = TextWrapping::truncate_at_width(rect.width() - 30.0 - 26.0);
    let galley = painter.layout_job(job);
    let at = pos2(rect.left() + 30.0, rect.center().y - galley.size().y / 2.0);
    painter.galley(at, galley, color);
    if is_active {
        let line = Rect::from_min_size(rect.min + vec2(8.0, 0.0), vec2(rect.width() - 16.0, 2.0));
        painter.rect_filled(line, 1.0, accent);
    }
}

fn paint_close(ui: &Ui, painter: &egui::Painter, rect: Rect, hovered: bool) {
    if hovered {
        painter.rect_filled(rect, 4.0, ui.visuals().widgets.hovered.bg_fill);
    }
    let color = if hovered { ui.visuals().strong_text_color() } else { ui.visuals().text_color() };
    paint_lines(painter, rect.shrink(5.5), color, true);
}

/// A cross, or a plus sign.
fn paint_lines(painter: &egui::Painter, rect: Rect, color: Color32, cross: bool) {
    let stroke = Stroke::new(1.3, color);
    if cross {
        painter.line_segment([rect.left_top(), rect.right_bottom()], stroke);
        painter.line_segment([rect.right_top(), rect.left_bottom()], stroke);
    } else {
        painter.line_segment([rect.left_center(), rect.right_center()], stroke);
        painter.line_segment([rect.center_top(), rect.center_bottom()], stroke);
    }
}

fn add_button(ui: &mut Ui, corner: Pos2) -> bool {
    let rect = Rect::from_min_size(corner + vec2(4.0, 3.0), vec2(24.0, 24.0));
    let response = ui.interact(rect, Id::unique("new tab"), Sense::click());
    response.widget_info(|| WidgetInfo::labeled(Role::Button, true, "New view"));
    if response.hovered() {
        ui.painter().rect_filled(rect, 5.0, ui.visuals().widgets.hovered.bg_fill);
    }
    paint_lines(ui.painter(), rect.shrink(7.0), ui.visuals().text_color(), false);
    response.on_hover_text("New view (Ctrl+N)").clicked()
}

fn tear_hint(ui: &Ui, pointer: Pos2) {
    let layer = egui::LayerId::new(egui::Order::Tooltip, Id::unique("tear hint"));
    let painter = ui.ctx().layer_painter(layer);
    let font = FontId::proportional(13.0);
    let color = ui.visuals().strong_text_color();
    let galley = painter.layout_no_wrap("Release to open in its own window".into(), font, color);
    let at = pointer + vec2(16.0, 12.0);
    let back = Rect::from_min_size(at, galley.size()).expand2(vec2(8.0, 5.0));
    painter.rect_filled(back, 5.0, ui.visuals().selection.bg_fill);
    painter.galley(at, galley, color);
}

/// Scrolls to the active tab once after it changes.
fn keep_active_in_view(ui: &Ui, tabs: &[Tab], active: u64, slot: impl Fn(usize) -> Rect) {
    let key = Id::unique("last active tab");
    let last: Option<u64> = ui.data(|data| data.get_temp(key));
    if last != Some(active)
        && let Some(i) = tabs.iter().position(|tab| tab.id == active)
    {
        ui.data_mut(|data| data.insert_temp(key, active));
        ui.scroll_to_rect(slot(i), None);
    }
}

fn strip_color(ui: &Ui) -> Color32 {
    ui.visuals().extreme_bg_color
}
