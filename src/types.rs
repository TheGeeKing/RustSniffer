//! Space used by each file type.

use std::time::{Duration, Instant};

use eframe::egui::{self, Align2, Color32, FontId, Role, Sense, Ui, WidgetInfo, vec2};
use rustsniffer::config::{Config, class_of};
use rustsniffer::format::{bytes, count};
use rustsniffer::tree::{NodeId, SizeMode, Tree};

use crate::map::{Input, OTHER, color32};

const SLICE: Duration = Duration::from_millis(4);
/// The same during a scan, which waits whenever the tree is in use.
const SCAN_SLICE: Duration = Duration::from_millis(1);
/// Pause between two counts while files keep changing.
const INTERVAL: Duration = Duration::from_secs(2);
/// Marks elements inside the folder that is counted.
const INSIDE: u8 = 0x80;
const ROW: f32 = 22.0;

#[derive(Clone, Copy, Default, PartialEq, Debug)]
pub struct Total {
    pub bytes: u64,
    pub files: u64,
}

#[derive(Clone, Copy, PartialEq)]
struct Content {
    tree: u64,
    filter: u64,
    mode: SizeMode,
}

/// Counts files by type, a slice at a time. The last total is the one of files
/// without a type.
#[derive(Default)]
pub struct Types {
    base: NodeId,
    config_revision: Option<u64>,
    /// Class of each node. Names never change, so this only grows.
    classes: Vec<u8>,
    totals: Vec<Total>,
    /// Count in progress, up to but not including `next`.
    counting: Option<(Content, Vec<Total>, usize)>,
    counted: Option<(Content, Instant)>,
    /// Type that stands out in the map.
    pub highlight: Option<usize>,
}

impl Types {
    /// Counts for a while. Returns when to continue, unless all is done.
    pub fn advance(&mut self, tree: &Tree, input: &Input, base: NodeId) -> Option<Duration> {
        if self.config_revision != Some(input.config_revision) || self.base != base {
            let highlight = self.highlight.filter(|&i| i <= input.config.classes.len());
            let config_revision = Some(input.config_revision);
            *self = Self { base, config_revision, highlight, ..Self::default() };
        }
        let content =
            Content { tree: tree.revision, filter: input.filter_revision, mode: input.mode };
        if self.counting.is_none() {
            if let Some((last, at)) = self.counted {
                if last == content {
                    return None;
                }
                let only_tree = last.filter == content.filter && last.mode == content.mode;
                let wait = INTERVAL.saturating_sub(at.elapsed());
                if only_tree && !wait.is_zero() {
                    return Some(wait);
                }
            }
            let empty = vec![Total::default(); input.config.classes.len() + 1];
            self.counting = Some((content, empty, 0));
        }

        let (content, totals, next) = self.counting.as_mut()?;
        let start = Instant::now();
        let slice = if input.scanning { SCAN_SLICE } else { SLICE };
        let other = input.config.classes.len().min(INSIDE as usize - 1);
        let mut buffer = String::new();
        while *next < tree.len() {
            if next.is_multiple_of(4096) && start.elapsed() > slice {
                if self.counted.is_none() {
                    // Better than nothing during the first count.
                    self.totals.clone_from(totals);
                }
                return Some(if input.scanning { input.interval } else { Duration::ZERO });
            }
            let id = *next as NodeId;
            let node = tree.node(id);
            if *next == self.classes.len() {
                let inside = id == base
                    || node.parent().is_some_and(|p| self.classes[p as usize] & INSIDE != 0);
                let class = if node.is_dir() {
                    other
                } else {
                    class_of(tree.name(id), input.classes, &mut buffer).unwrap_or(other).min(other)
                };
                self.classes.push(class as u8 | if inside { INSIDE } else { 0 });
            }
            *next += 1;
            let class = self.classes[id as usize];
            if class & INSIDE == 0 || node.is_dir() || node.is_removed() {
                continue;
            }
            let files = input.filtered.map_or(1, |filtered| filtered.get(id).files);
            let total = &mut totals[(class & !INSIDE) as usize];
            total.bytes += input.size(tree, id);
            total.files += files as u64;
        }
        self.totals = std::mem::take(totals);
        self.counted = Some((*content, Instant::now()));
        self.counting = None;
        None
    }

    /// Types with files, biggest first: position, name, color and total.
    fn sorted<'a>(&self, config: &'a Config) -> Vec<(usize, &'a str, Color32, Total)> {
        let classes = config.classes.iter().map(|c| (c.name.as_str(), color32(c.color)));
        let all = classes.chain([("Other", OTHER)]);
        let mut list: Vec<_> = all
            .zip(&self.totals)
            .enumerate()
            .map(|(i, ((name, color), &total))| (i, name, color, total))
            .filter(|row| row.3.files > 0)
            .collect();
        list.sort_by_key(|row| std::cmp::Reverse(row.3.bytes));
        list
    }

    pub fn list(&mut self, ui: &mut Ui, config: &Config) {
        ui.spacing_mut().item_spacing.y = 0.0;
        egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
            for row in self.sorted(config) {
                let width = ui.available_width();
                self.row(ui, row, width, true);
            }
        });
    }

    pub fn strip(&mut self, ui: &mut Ui, config: &Config) {
        egui::ScrollArea::horizontal().auto_shrink([false, true]).show(ui, |ui| {
            ui.horizontal(|ui| {
                for row in self.sorted(config) {
                    let text = format!("{} {}", row.1, bytes(row.3.bytes));
                    let font = FontId::proportional(12.0);
                    let galley = ui.painter().layout_no_wrap(text, font, Color32::WHITE);
                    self.row(ui, row, galley.size().x + 34.0, false);
                }
            });
        });
    }

    fn row(
        &mut self,
        ui: &mut Ui,
        (index, name, color, total): (usize, &str, Color32, Total),
        width: f32,
        columns: bool,
    ) {
        let (rect, response) = ui.allocate_exact_size(vec2(width, ROW), Sense::click());
        let on = self.highlight == Some(index);
        response.widget_info(|| WidgetInfo::selected(Role::Button, true, on, name));
        let visuals = ui.visuals();
        if on {
            ui.painter().rect_filled(rect, 3.0, visuals.selection.bg_fill);
        } else if response.hovered() {
            ui.painter().rect_filled(rect, 3.0, visuals.widgets.hovered.weak_bg_fill);
        }
        let painter = ui.painter_at(rect);
        let square =
            egui::Rect::from_center_size(rect.left_center() + vec2(13.0, 0.0), vec2(11.0, 11.0));
        painter.rect_filled(square, 2.0, color);
        let font = FontId::proportional(12.0);
        let text = visuals.text_color();
        let size = bytes(total.bytes);
        if columns {
            let painter_name = ui.painter_at(rect.with_max_x(rect.right() - 72.0));
            let left = rect.left_center() + vec2(26.0, 0.0);
            painter_name.text(left, Align2::LEFT_CENTER, name, font.clone(), text);
            let right = rect.right_center() - vec2(8.0, 0.0);
            painter.text(right, Align2::RIGHT_CENTER, size, font, text);
        } else {
            let left = rect.left_center() + vec2(26.0, 0.0);
            painter.text(left, Align2::LEFT_CENTER, format!("{name} {size}"), font, text);
        }
        if response.clicked() {
            self.highlight = (!on).then_some(index);
            ui.ctx().request_repaint();
        }
        response.on_hover_ui(|ui| {
            ui.strong(name);
            ui.label(format!("{} in {} files", bytes(total.bytes), count(total.files)));
            ui.weak("Click to make these files stand out in the map");
        });
    }

    #[cfg(test)]
    pub fn total(&self, config: &Config, name: &str) -> Option<Total> {
        self.sorted(config).into_iter().find(|row| row.1 == name).map(|row| row.3)
    }
}
