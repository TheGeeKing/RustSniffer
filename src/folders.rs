//! Sortable tree of folders and files.

use std::cmp::Ordering;
use std::collections::HashSet;
use std::time::Instant;

use eframe::egui::{
    self, Align2, Color32, FontId, Key, Modifiers, Rect, Role, Sense, Shape, Stroke, Ui,
    WidgetInfo, pos2, vec2,
};
use rustsniffer::format::{bytes, count, time};
use rustsniffer::tree::{NodeId, Tree, flags};

use crate::map::{Action, Input, TAG_COLORS};

const ROW: f32 = 21.0;
const INDENT: f32 = 14.0;
const NAME_MIN: f32 = 130.0;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Column {
    Name,
    Share,
    Size,
    Files,
    Modified,
}

impl Column {
    /// Columns after the name: title, width, and rank when room is short.
    const DATA: [(Self, &str, f32, u8); 4] = [
        (Self::Share, "Share", 66.0, 1),
        (Self::Size, "Size", 72.0, 0),
        (Self::Files, "Files", 70.0, 2),
        (Self::Modified, "Modified", 82.0, 3),
    ];
}

struct Row {
    id: NodeId,
    depth: u16,
    /// Has something to show inside.
    folder: bool,
}

pub struct Folders {
    sort: Column,
    descending: bool,
    expanded: HashSet<NodeId>,
    rows: Vec<Row>,
    /// Revisions of the tree and the filter that `rows` stands for.
    content: Option<(u64, u64)>,
    built: Instant,
    /// The user changed something, so rows are built again right away.
    stale: bool,
    /// Selection that the rows were last opened for.
    synced: Option<NodeId>,
    /// The last click was in here, so arrow keys belong here.
    has_keys: bool,
    offset: f32,
}

impl Default for Folders {
    fn default() -> Self {
        Self {
            sort: Column::Size,
            descending: true,
            expanded: HashSet::new(),
            rows: Vec::new(),
            content: None,
            built: Instant::now(),
            stale: true,
            synced: None,
            has_keys: false,
            offset: 0.0,
        }
    }
}

impl Folders {
    pub fn show<T: std::ops::Deref<Target = Tree>>(
        &mut self,
        ui: &mut Ui,
        input: &Input,
        base: NodeId,
        selected: &mut Option<NodeId>,
        hovered: &mut Option<NodeId>,
        tree: impl Fn() -> T,
    ) -> Option<Action> {
        let area = ui.available_rect_before_wrap();
        ui.spacing_mut().item_spacing.y = 0.0;
        let columns = columns(area.width());
        self.header(ui, &columns);

        if ui.input(|i| i.pointer.any_pressed()) {
            self.has_keys = ui.rect_contains_pointer(area);
        }
        self.keys(ui, selected);
        let mut target = None;
        {
            let tree = tree();
            if self.synced != *selected {
                self.synced = *selected;
                if let Some(id) = selected.filter(|&id| !tree.node(id).is_removed()) {
                    let path = tree.ancestry(id);
                    let folders = &path[..path.len() - 1];
                    self.expanded.extend(folders.iter().filter(|&&id| id >= base));
                    self.stale = true;
                    target = Some(id);
                }
            }
            self.update(ui, &tree, input, base);
        }

        let mut scroll = egui::ScrollArea::vertical().auto_shrink(false);
        let height = ui.available_height();
        let row = target.and_then(|id| self.rows.iter().position(|row| row.id == id));
        if let Some(top) = row.map(|index| index as f32 * ROW)
            && !(self.offset..=self.offset + height - ROW).contains(&top)
        {
            scroll = scroll.vertical_scroll_offset((top - height / 2.0).max(0.0));
        }
        let mut action = None;
        let output = scroll.show_rows(ui, ROW, self.rows.len(), |ui, range| {
            let tree = tree();
            let whole = input.size(&tree, base).max(1);
            for index in range {
                let result = self.row(ui, &tree, input, index, whole, &columns, selected, hovered);
                action = result.or(action.take());
            }
        });
        self.offset = output.state.clamped_offset().y;
        action
    }

    fn header(&mut self, ui: &mut Ui, columns: &[(Column, &str, f32)]) {
        let (rect, _) =
            ui.allocate_exact_size(vec2(ui.available_width(), ROW + 2.0), Sense::hover());
        ui.painter().rect_filled(rect, 0.0, ui.visuals().faint_bg_color);
        let mut right = rect.right();
        let mut cells = Vec::new();
        for &(column, title, width) in columns.iter().rev() {
            let cell =
                Rect::from_min_max(pos2(right - width, rect.top()), pos2(right, rect.bottom()));
            cells.push((column, title, cell));
            right -= width;
        }
        cells.push((Column::Name, "Name", rect.with_max_x(right)));
        for (column, title, cell) in cells {
            let response = ui.interact(cell, ui.scope_id().with(title), Sense::click());
            let active = self.sort == column;
            response.widget_info(|| WidgetInfo::selected(Role::Button, true, active, title));
            let color = if active || response.hovered() {
                ui.visuals().strong_text_color()
            } else {
                ui.visuals().weak_text_color()
            };
            let font = FontId::proportional(12.0);
            let (at, align) = if column == Column::Name {
                (cell.left_center() + vec2(20.0, 0.0), Align2::LEFT_CENTER)
            } else {
                (cell.right_center() - vec2(8.0, 0.0), Align2::RIGHT_CENTER)
            };
            let text = ui.painter().text(at, align, title, font, color);
            if active {
                let x = if column == Column::Name { text.right() + 7.0 } else { text.left() - 7.0 };
                triangle(ui, pos2(x, cell.center().y), self.descending, color);
            }
            if response.clicked() {
                if active {
                    self.descending = !self.descending;
                } else {
                    self.sort = column;
                    self.descending = column != Column::Name;
                }
                self.stale = true;
            }
        }
    }

    /// Moves the selection with the arrow keys.
    fn keys(&mut self, ui: &Ui, selected: &mut Option<NodeId>) {
        if !self.has_keys || ui.ctx().egui_wants_keyboard_input() {
            return;
        }
        let pressed = |key| ui.input_mut(|i| i.consume_key(Modifiers::NONE, key));
        let (up, down) = (pressed(Key::ArrowUp), pressed(Key::ArrowDown));
        let (left, right) = (pressed(Key::ArrowLeft), pressed(Key::ArrowRight));
        if !(up || down || left || right) || self.rows.is_empty() {
            return;
        }
        let Some(index) = self.rows.iter().position(|row| Some(row.id) == *selected) else {
            *selected = Some(self.rows[0].id);
            return;
        };
        let row = &self.rows[index];
        let open = self.expanded.contains(&row.id);
        let next = if up {
            index.saturating_sub(1)
        } else if down {
            (index + 1).min(self.rows.len() - 1)
        } else if left && open {
            self.toggle(row.id);
            index
        } else if left {
            self.rows[..index].iter().rposition(|r| r.depth < row.depth).unwrap_or(index)
        } else if open {
            (index + 1).min(self.rows.len() - 1)
        } else {
            if row.folder {
                self.toggle(row.id);
            }
            index
        };
        *selected = Some(self.rows[next].id);
    }

    fn toggle(&mut self, id: NodeId) {
        if !self.expanded.remove(&id) {
            self.expanded.insert(id);
        }
        self.stale = true;
    }

    /// Lists the open folders again if anything changed.
    fn update(&mut self, ui: &Ui, tree: &Tree, input: &Input, base: NodeId) {
        let content = Some((tree.revision, input.filter_revision));
        if self.content.is_none() {
            self.expanded.insert(base);
        }
        if self.content == content && !self.stale {
            return;
        }
        let wait = input.interval.saturating_sub(self.built.elapsed());
        if !self.stale && !wait.is_zero() {
            ui.ctx().request_repaint_after(wait);
            return;
        }
        self.expanded.retain(|&id| !tree.node(id).is_removed());
        self.rows.clear();
        let mut stack = vec![(base, 0u16)];
        while let Some((id, depth)) = stack.pop() {
            let mut inside = tree.children(id).filter(|&child| shown(tree, input, child));
            let folder = tree.node(id).is_dir() && inside.next().is_some();
            self.rows.push(Row { id, depth, folder });
            if folder && self.expanded.contains(&id) {
                let mut children: Vec<NodeId> =
                    tree.children(id).filter(|&child| shown(tree, input, child)).collect();
                // The stack gives them back last to first.
                children.sort_unstable_by(|&a, &b| self.compare(tree, input, b, a));
                stack.extend(children.into_iter().map(|child| (child, depth + 1)));
            }
        }
        self.content = content;
        self.built = Instant::now();
        self.stale = false;
    }

    fn compare(&self, tree: &Tree, input: &Input, a: NodeId, b: NodeId) -> Ordering {
        let (first, second) = (tree.node(a), tree.node(b));
        let order = match self.sort {
            Column::Name => compare_names(tree.name(a), tree.name(b)),
            Column::Share | Column::Size => input.size(tree, a).cmp(&input.size(tree, b)),
            Column::Files => files(tree, input, a).cmp(&files(tree, input, b)),
            Column::Modified => first.modified.cmp(&second.modified),
        };
        let order = if self.descending { order.reverse() } else { order };
        order.then_with(|| compare_names(tree.name(a), tree.name(b))).then(a.cmp(&b))
    }

    #[allow(clippy::too_many_arguments)] // Shared by all rows.
    fn row(
        &mut self,
        ui: &mut Ui,
        tree: &Tree,
        input: &Input,
        index: usize,
        whole: u64,
        columns: &[(Column, &str, f32)],
        selected: &mut Option<NodeId>,
        hovered: &mut Option<NodeId>,
    ) -> Option<Action> {
        let Row { id, depth, folder } = self.rows[index];
        let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), ROW), Sense::hover());
        let response = ui.interact(rect, ui.scope_id().with(("row", id)), Sense::click());
        // The rows can be a moment behind the tree.
        let node = tree.node(id);
        let is_selected = *selected == Some(id);
        let name = if depth == 0 { tree.path(id) } else { tree.name(id).to_owned() };
        response
            .widget_info(|| WidgetInfo::selected(Role::TreeItem, true, is_selected, name.as_str()));
        let visuals = ui.visuals();
        if is_selected {
            ui.painter().rect_filled(rect, 0.0, visuals.selection.bg_fill);
        } else if response.hovered() {
            ui.painter().rect_filled(rect, 0.0, visuals.widgets.hovered.weak_bg_fill);
        }
        let (text, weak) = (visuals.text_color(), visuals.weak_text_color());
        let accent = visuals.hyperlink_color;
        let track = visuals.extreme_bg_color;
        let font = FontId::proportional(12.0);
        let size = input.size(tree, id);

        let mut right = rect.right();
        for &(column, _, width) in columns.iter().rev() {
            let cell =
                Rect::from_min_max(pos2(right - width, rect.top()), pos2(right, rect.bottom()));
            right -= width;
            let value = match column {
                Column::Size => bytes(size),
                Column::Files if node.is_dir() => count(files(tree, input, id)),
                Column::Modified => time(node.modified, "%Y-%m-%d"),
                Column::Share => {
                    let share = (size as f64 / whole as f64).min(1.0) as f32;
                    let bar = cell.shrink2(vec2(6.0, ROW / 2.0 - 4.0));
                    ui.painter().rect_filled(bar, 2.0, track);
                    let filled = bar.with_max_x(bar.left() + bar.width() * share);
                    ui.painter().rect_filled(filled, 2.0, accent);
                    continue;
                }
                _ => continue,
            };
            let color = if column == Column::Size { text } else { weak };
            let at = cell.right_center() - vec2(8.0, 0.0);
            ui.painter().text(at, Align2::RIGHT_CENTER, value, font.clone(), color);
        }

        let left = rect.left() + 11.0 + depth.min(40) as f32 * INDENT;
        if folder {
            let color = if response.hovered() { text } else { weak };
            triangle(ui, pos2(left, rect.center().y), self.expanded.contains(&id), color);
        }
        let painter = ui.painter_at(rect.with_max_x(right - 4.0));
        let mut x = left + 10.0;
        if node.tag > 0 {
            let color = TAG_COLORS[node.tag as usize - 1];
            painter.circle_filled(pos2(x + 4.0, rect.center().y), 4.0, color);
            x += 12.0;
        }
        let color = if node.flags & flags::UNREADABLE != 0 {
            visuals.warn_fg_color
        } else if node.is_dir() {
            text
        } else {
            weak
        };
        painter.text(pos2(x, rect.center().y), Align2::LEFT_CENTER, name, font, color);

        if response.hovered() {
            *hovered = Some(id);
        }
        let on_arrow = |pos: egui::Pos2| folder && (left - 9.0..left + 8.0).contains(&pos.x);
        if response.clicked() && response.interact_pointer_pos().is_some_and(on_arrow) {
            self.toggle(id);
            ui.ctx().request_repaint();
            return None;
        }
        if response.clicked() || response.secondary_clicked() {
            *selected = Some(id);
            // It is in view already.
            self.synced = *selected;
            ui.ctx().request_repaint();
        }
        if response.secondary_clicked() {
            return Some(Action::Menu(id));
        }
        (response.double_clicked() && node.is_dir()).then_some(Action::Zoom(id))
    }
}

/// Columns that fit next to the name.
fn columns(width: f32) -> Vec<(Column, &'static str, f32)> {
    let mut rest = width - NAME_MIN;
    let mut ranked = Column::DATA;
    ranked.sort_by_key(|column| column.3);
    let fits = |column: &(Column, &str, f32, u8)| {
        rest -= column.2;
        rest >= 0.0 || column.3 == 0
    };
    let kept: Vec<Column> = ranked.iter().copied().take_while(fits).map(|c| c.0).collect();
    let data = Column::DATA.into_iter().filter(|c| kept.contains(&c.0));
    data.map(|(column, title, width, _)| (column, title, width)).collect()
}

/// Without a filter, everything is shown.
fn shown(tree: &Tree, input: &Input, id: NodeId) -> bool {
    input.filtered.is_none() || files(tree, input, id) > 0
}

fn files(tree: &Tree, input: &Input, id: NodeId) -> u64 {
    input.filtered.map_or(tree.node(id).files, |filtered| filtered.get(id).files) as u64
}

fn compare_names(a: &str, b: &str) -> Ordering {
    let lower = |name: &str| name.chars().flat_map(char::to_lowercase).collect::<String>();
    if a.is_ascii() && b.is_ascii() {
        let lower = |c: u8| c.to_ascii_lowercase();
        return a.bytes().map(lower).cmp(b.bytes().map(lower));
    }
    lower(a).cmp(&lower(b))
}

/// Points down, or to the right.
fn triangle(ui: &Ui, center: egui::Pos2, down: bool, color: Color32) {
    let points = if down {
        [vec2(-4.0, -2.0), vec2(4.0, -2.0), vec2(0.0, 3.0)]
    } else {
        [vec2(-2.0, -4.0), vec2(3.0, 0.0), vec2(-2.0, 4.0)]
    };
    let points = points.map(|offset| center + offset).to_vec();
    ui.painter().add(Shape::convex_polygon(points, color, Stroke::NONE));
}
