//! Nested block view: every folder is a box that contains its children.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use eframe::egui::text::{LayoutJob, TextWrapping};
use eframe::egui::{
    Color32, FontId, Painter, PointerButton, Pos2, Rect, Response, Sense, Stroke, StrokeKind, Ui,
    pos2, vec2,
};
use rustsniffer::format;
use rustsniffer::tree::{NodeId, ROOT, SizeMode, Tree};
use rustsniffer::treemap;

pub const MAX_DETAIL: u16 = 16;
const DEFAULT_DETAIL: u16 = 5;

const HEADER: f32 = 18.0;
const PADDING: f32 = 3.0;
/// Items that would cover less than this many square points are left out.
const MIN_AREA: f64 = 24.0;
const MIN_SIDE: f32 = 2.0;
/// Smallest folder box whose contents are shown.
const MIN_OPEN: f32 = 34.0;
/// How often the layout follows a running scan.
const LAYOUT_INTERVAL: Duration = Duration::from_millis(120);
const ANIMATION_SPEED: f32 = 16.0;

const FOLDER: [Color32; 2] = [
    Color32::from_rgb(226, 178, 108),
    Color32::from_rgb(240, 202, 146),
];
const FILE: Color32 = Color32::from_rgb(128, 172, 214);
const TEXT: Color32 = Color32::from_rgb(28, 26, 24);

struct Block {
    id: NodeId,
    depth: u16,
    is_dir: bool,
    /// Contents are drawn inside, so the label goes in the header.
    open: bool,
    target: Rect,
    name: String,
    size: String,
}

#[derive(PartialEq)]
struct LayoutKey {
    revision: u64,
    bounds: Rect,
    root: NodeId,
    mode: SizeMode,
    detail: u16,
}

pub struct SnifferView {
    pub root: NodeId,
    pub selected: Option<NodeId>,
    pub detail: u16,
    /// Parents always come before their children.
    blocks: Vec<Block>,
    /// Where each block is drawn right now, on its way to its target.
    shown: HashMap<NodeId, Rect>,
    layout: Option<(LayoutKey, Instant)>,
}

/// What the user asked for from the context menu.
pub enum Action {
    Reveal(NodeId),
    CopyPath(NodeId),
}

impl SnifferView {
    pub fn new() -> Self {
        Self {
            root: ROOT,
            selected: None,
            detail: DEFAULT_DETAIL,
            blocks: Vec::new(),
            shown: HashMap::new(),
            layout: None,
        }
    }

    pub fn zoom_out(&mut self, tree: &Tree) {
        if let Some(parent) = tree.node(self.root).parent() {
            self.selected = Some(self.root);
            self.root = parent;
        }
    }

    /// Zooms into a folder, or into the folder holding a file.
    fn zoom_to(&mut self, tree: &Tree, id: NodeId) {
        let node = tree.node(id);
        self.root = if node.is_dir() {
            id
        } else {
            node.parent().unwrap_or(ROOT)
        };
    }

    /// `tree` is only called when tree data is needed, to keep the lock short.
    pub fn show<T: std::ops::Deref<Target = Tree>>(
        &mut self,
        ui: &mut Ui,
        mode: SizeMode,
        tree: impl Fn() -> T,
    ) -> Option<Action> {
        let bounds = ui.available_rect_before_wrap();
        let response = ui.allocate_rect(bounds, Sense::click());

        self.update_layout(&tree(), bounds, mode);
        if self.animate(ui.input(|i| i.stable_dt)) {
            ui.ctx().request_repaint();
        }

        let hovered = response.hover_pos().and_then(|pos| self.block_at(pos));
        if response.clicked() || response.secondary_clicked() {
            self.selected = hovered;
        }
        if response.double_clicked_by(PointerButton::Primary)
            && let Some(id) = hovered
        {
            self.zoom_to(&tree(), id);
            ui.ctx().request_repaint();
        }

        self.paint(&ui.painter_at(bounds), hovered);
        let action = self.context_menu(&response, &tree);
        if let Some(id) = hovered
            && !response.context_menu_opened()
        {
            tooltip(response, &tree(), id, self.root, mode);
        }
        action
    }

    fn context_menu<T: std::ops::Deref<Target = Tree>>(
        &mut self,
        response: &Response,
        tree: impl Fn() -> T,
    ) -> Option<Action> {
        let mut action = None;
        response.context_menu(|ui| {
            let Some(id) = self.selected else {
                ui.close();
                return;
            };
            if ui.button("Zoom here").clicked() {
                self.zoom_to(&tree(), id);
                ui.close();
            }
            if ui.button("Show in Explorer").clicked() {
                action = Some(Action::Reveal(id));
                ui.close();
            }
            if ui.button("Copy path").clicked() {
                action = Some(Action::CopyPath(id));
                ui.close();
            }
        });
        action
    }

    fn update_layout(&mut self, tree: &Tree, bounds: Rect, mode: SizeMode) {
        let key = LayoutKey {
            revision: tree.revision,
            bounds,
            root: self.root,
            mode,
            detail: self.detail,
        };
        let mut resized = true;
        if let Some((last, at)) = &self.layout {
            if *last == key {
                return;
            }
            resized = last.bounds != key.bounds;
            let only_scan_progress = !resized
                && last.root == key.root
                && last.mode == key.mode
                && last.detail == key.detail;
            if only_scan_progress && at.elapsed() < LAYOUT_INTERVAL {
                return;
            }
        }

        self.blocks.clear();
        let root = make_block(tree, self.root, 0, bounds, mode);
        self.blocks.push(root);
        self.lay_out_children(tree, 0, mode);
        self.move_shown(resized);
        self.layout = Some((key, Instant::now()));
    }

    fn lay_out_children(&mut self, tree: &Tree, index: usize, mode: SizeMode) {
        let block = &self.blocks[index];
        let (id, depth, rect) = (block.id, block.depth, block.target);
        if !block.is_dir
            || depth >= self.detail
            || rect.width() < MIN_OPEN
            || rect.height() < MIN_OPEN
        {
            return;
        }
        let inner = Rect::from_min_max(
            rect.min + vec2(PADDING, HEADER),
            rect.max - vec2(PADDING, PADDING),
        );
        let node = tree.node(id);
        let total = node.size(mode);
        let min_size = total as f64 * MIN_AREA / inner.area() as f64;

        // Drop invisible items before sorting: folders can hold 100k files.
        let mut children: Vec<(u64, NodeId)> = node
            .children()
            .map(|child| (tree.node(child).size(mode), child))
            .filter(|&(size, _)| size > 0 && size as f64 >= min_size)
            .collect();
        if children.is_empty() {
            return;
        }
        children.sort_unstable_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
        self.blocks[index].open = true;

        let sizes: Vec<u64> = children.iter().map(|c| c.0).collect();
        let bounds = treemap::Rect {
            x: inner.min.x,
            y: inner.min.y,
            w: inner.width(),
            h: inner.height(),
        };
        let mut rects = Vec::with_capacity(sizes.len());
        treemap::squarify(&sizes, total, bounds, &mut rects);

        for ((_, child), r) in children.into_iter().zip(rects) {
            let rect = Rect::from_min_size(pos2(r.x, r.y), vec2(r.w, r.h)).shrink(0.5);
            if rect.width() < MIN_SIDE || rect.height() < MIN_SIDE {
                continue;
            }
            let block = make_block(tree, child, depth + 1, rect, mode);
            self.blocks.push(block);
            self.lay_out_children(tree, self.blocks.len() - 1, mode);
        }
    }

    /// Carries drawn positions over to a new layout. Blocks that just appeared
    /// start where they would be inside their parent's current box.
    fn move_shown(&mut self, snap: bool) {
        let old = std::mem::take(&mut self.shown);
        // Target and drawn box of each open ancestor, outermost first.
        let mut parents: Vec<(Rect, Rect)> = Vec::new();
        for block in &self.blocks {
            parents.truncate(block.depth as usize);
            let shown = if snap {
                block.target
            } else if let Some(rect) = old.get(&block.id) {
                *rect
            } else if let Some(&(from, to)) = parents.last() {
                remap(block.target, from, to)
            } else {
                block.target
            };
            self.shown.insert(block.id, shown);
            parents.push((block.target, shown));
        }
    }

    /// Moves blocks towards their targets. Returns true while any is moving.
    fn animate(&mut self, dt: f32) -> bool {
        let step = 1.0 - (-dt.min(0.1) * ANIMATION_SPEED).exp();
        let mut moving = false;
        for block in &self.blocks {
            let Some(shown) = self.shown.get_mut(&block.id) else {
                continue;
            };
            let distance = (block.target.min - shown.min)
                .abs()
                .max_elem()
                .max((block.target.max - shown.max).abs().max_elem());
            if distance < 0.5 {
                *shown = block.target;
            } else {
                shown.min += (block.target.min - shown.min) * step;
                shown.max += (block.target.max - shown.max) * step;
                moving = true;
            }
        }
        moving
    }

    /// Innermost block at a position.
    fn block_at(&self, pos: Pos2) -> Option<NodeId> {
        self.blocks
            .iter()
            .rev()
            .find(|block| self.shown[&block.id].contains(pos))
            .map(|block| block.id)
    }

    fn paint(&self, painter: &Painter, hovered: Option<NodeId>) {
        let mut outlines = Vec::new();
        for block in &self.blocks {
            let rect = self.shown[&block.id];
            let fill = if block.is_dir {
                FOLDER[block.depth as usize % 2]
            } else {
                FILE
            };
            let border = Stroke::new(1.0, fill.gamma_multiply(0.6));
            painter.rect(rect, 1.0, fill, border, StrokeKind::Inside);
            paint_label(painter, block, rect);

            if self.selected == Some(block.id) {
                outlines.push((rect, Stroke::new(3.0, Color32::from_rgb(200, 40, 60))));
            } else if hovered == Some(block.id) {
                outlines.push((rect, Stroke::new(2.0, Color32::WHITE)));
            }
        }
        // Last, so that children do not cover them.
        for (rect, stroke) in outlines {
            painter.rect_stroke(rect, 1.0, stroke, StrokeKind::Inside);
        }
    }
}

fn make_block(tree: &Tree, id: NodeId, depth: u16, target: Rect, mode: SizeMode) -> Block {
    let node = tree.node(id);
    // Blocks too small for a label skip the string work.
    let labelled = target.width() >= 30.0 && target.height() >= 14.0;
    Block {
        id,
        depth,
        is_dir: node.is_dir(),
        open: false,
        target,
        name: if labelled {
            tree.name(id).to_owned()
        } else {
            String::new()
        },
        size: if labelled {
            format::bytes(node.size(mode))
        } else {
            String::new()
        },
    }
}

fn paint_label(painter: &Painter, block: &Block, rect: Rect) {
    if block.name.is_empty() || rect.width() < 30.0 || rect.height() < 14.0 {
        return;
    }
    let line = |text: String, size: f32| {
        // Rounded so that a moving block reuses cached text most of the time.
        let width = ((rect.width() - 6.0) / 8.0).floor() * 8.0;
        let mut job = LayoutJob::simple_singleline(text, FontId::proportional(size), TEXT);
        job.wrap = TextWrapping::truncate_at_width(width);
        painter.layout_job(job)
    };
    if block.open {
        let text = format!("{}  -  {}", block.name, block.size);
        let galley = line(text, 12.0);
        painter.galley(rect.min + vec2(4.0, 2.0), galley, TEXT);
        return;
    }
    let mut lines = vec![line(block.name.clone(), 12.0)];
    if rect.height() >= 32.0 {
        lines.push(line(block.size.clone(), 11.0));
    }
    let height: f32 = lines.iter().map(|l| l.size().y).sum();
    let mut y = rect.center().y - height / 2.0;
    for galley in lines {
        let size = galley.size();
        painter.galley(pos2(rect.center().x - size.x / 2.0, y), galley, TEXT);
        y += size.y;
    }
}

fn tooltip(response: Response, tree: &Tree, id: NodeId, view_root: NodeId, mode: SizeMode) {
    let node = tree.node(id);
    let whole = tree.node(view_root).size(mode).max(1);
    response.on_hover_ui_at_pointer(|ui| {
        ui.strong(tree.name(id));
        ui.label(format!(
            "{} on disk, {} logical",
            format::bytes(node.size(SizeMode::OnDisk)),
            format::bytes(node.size(SizeMode::Logical)),
        ));
        ui.label(format!(
            "{:.1}% of this view",
            node.size(mode) as f64 / whole as f64 * 100.0
        ));
        if node.is_dir() {
            ui.label(format!("{} files", format::count(node.files as u64)));
        }
        ui.weak(tree.path(id));
    });
}

/// Maps a rectangle from one frame of reference to another.
fn remap(rect: Rect, from: Rect, to: Rect) -> Rect {
    let scale = to.size() / from.size();
    Rect::from_min_size(to.min + (rect.min - from.min) * scale, rect.size() * scale)
}

#[cfg(test)]
mod tests {
    use eframe::egui::{Context, Event, Modifiers, RawInput};
    use rustsniffer::tree::{Entry, Listing, flags};

    use super::*;

    const SCREEN: Rect = Rect::from_min_max(pos2(0.0, 0.0), pos2(800.0, 600.0));

    fn listing(items: &[(&str, u64, u8)]) -> Listing {
        let mut listing = Listing::default();
        for &(name, size, flags) in items {
            listing.names.push_str(name);
            listing.entries.push(Entry {
                logical: size,
                on_disk: size,
                name_len: name.len() as u16,
                flags,
            });
        }
        listing
    }

    /// root { big { a, b }, small }
    fn sample() -> Tree {
        let mut tree = Tree::new("root");
        let big = tree.add_children(ROOT, &listing(&[("big", 0, flags::DIR), ("small", 100, 0)]));
        tree.add_children(big, &listing(&[("a", 600, 0), ("b", 300, 0)]));
        tree
    }

    struct Harness {
        ctx: Context,
        time: f64,
        tree: Tree,
        view: SnifferView,
    }

    impl Harness {
        fn new() -> Self {
            Self {
                ctx: Context::default(),
                time: 0.0,
                tree: sample(),
                view: SnifferView::new(),
            }
        }

        fn frame(&mut self, events: Vec<Event>) {
            self.time += 1.0 / 60.0;
            let input = RawInput {
                screen_rect: Some(SCREEN),
                time: Some(self.time),
                events,
                ..Default::default()
            };
            let (view, tree) = (&mut self.view, &self.tree);
            let mut output = self.ctx.run_ui(input, |ui| {
                view.show(ui, SizeMode::OnDisk, || tree);
            });
            // Nothing is rendered here, and egui panics on unhandled textures.
            output.textures_delta.clear();
        }

        fn settle(&mut self) {
            for _ in 0..60 {
                self.frame(vec![]);
            }
        }

        fn click(&mut self, pos: Pos2) {
            self.frame(vec![Event::PointerMoved(pos)]);
            for pressed in [true, false] {
                self.frame(vec![Event::PointerButton {
                    pos,
                    button: PointerButton::Primary,
                    pressed,
                    modifiers: Modifiers::NONE,
                }]);
            }
        }

        fn id(&self, name: &str) -> NodeId {
            (0..self.tree.len() as NodeId)
                .find(|&id| self.tree.name(id) == name)
                .unwrap()
        }

        fn rect(&self, name: &str) -> Rect {
            self.view.shown[&self.id(name)]
        }
    }

    #[test]
    fn children_are_drawn_inside_their_parent() {
        let mut h = Harness::new();
        h.settle();
        assert_eq!(h.view.blocks.len(), 5);
        assert!(h.rect("root").contains_rect(h.rect("big")));
        assert!(h.rect("big").contains_rect(h.rect("a")));
        assert!(h.rect("a").area() > h.rect("b").area());
        assert!(h.rect("b").area() > h.rect("small").area());
    }

    #[test]
    fn click_selects_and_double_click_zooms() {
        let mut h = Harness::new();
        h.settle();
        let pos = h.rect("a").center();
        h.click(pos);
        assert_eq!(h.view.selected, Some(h.id("a")));
        assert_eq!(h.view.root, ROOT);

        // A file zooms into the folder that holds it.
        h.click(pos);
        assert_eq!(h.view.root, h.id("big"));
        let before = h.rect("a");
        h.settle();
        assert!(h.rect("a").area() > before.area());
        assert_eq!(h.rect("big"), h.rect("big").intersect(SCREEN));

        h.view.zoom_out(&h.tree);
        assert_eq!(h.view.root, ROOT);
        h.settle();
        assert_eq!(h.view.blocks.len(), 5);
    }

    #[test]
    fn detail_limits_depth() {
        let mut h = Harness::new();
        h.view.detail = 1;
        h.settle();
        assert_eq!(h.view.blocks.len(), 3);
    }

    #[test]
    fn empty_folder_is_a_single_block() {
        let mut h = Harness::new();
        h.tree = Tree::new("root");
        h.settle();
        assert_eq!(h.view.blocks.len(), 1);
    }

    #[test]
    fn huge_folders_only_lay_out_what_is_visible() {
        let mut h = Harness::new();
        h.tree = Tree::new("root");
        let mut items = vec![("large", 1_000_000_000, 0)];
        items.resize(200_000, ("tiny", 1, 0));
        h.tree.add_children(ROOT, &listing(&items));
        h.settle();
        assert_eq!(h.view.blocks.len(), 2);
    }
}
