//! Nested block view: every folder is a box that contains its children.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use eframe::egui::text::{LayoutJob, TextFormat, TextWrapping};
use eframe::egui::{
    Color32, FontId, Painter, PointerButton, Pos2, Rect, Response, Sense, Stroke, StrokeKind, Ui,
    pos2, vec2,
};
use rustsniffer::config::{Color, Config, Style, extension};
use rustsniffer::filter::Filtered;
use rustsniffer::format;
use rustsniffer::tree::{BLINK, NodeId, SizeMode, Tree};
use rustsniffer::treemap;

/// Blocks that stand for space instead of files.
pub const FREE: NodeId = NodeId::MAX - 1;
pub const UNKNOWN: NodeId = NodeId::MAX - 2;
/// Room of elements that are too small to draw.
pub const HIDDEN: NodeId = NodeId::MAX - 3;

const PADDING: f32 = 3.0;
/// Files without a type, where types tell files apart.
pub const OTHER: Color32 = Color32::from_rgb(0x7c, 0x7a, 0x82);

/// Smallest folder box whose contents are shown.
const MIN_OPEN: f32 = 34.0;
/// Time between frames for changes on the disk and blinks. A drive in use changes
/// all the time, and smoother blinks would keep a processor core busy.
pub const LIVE_INTERVAL: Duration = Duration::from_millis(50);
const TRAIL: Duration = Duration::from_millis(700);
const TOOLTIP_DELAY: Duration = Duration::from_millis(500);
/// Longer lines wrap. Without a fixed limit, a tooltip could never get wider
/// than the one before it.
const TOOLTIP_WIDTH: f32 = 480.0;
const TEXT: Color32 = Color32::from_rgb(28, 26, 24);
pub const TAG_COLORS: [Color32; 4] = [
    Color32::from_rgb(220, 50, 50),
    Color32::from_rgb(245, 205, 40),
    Color32::from_rgb(50, 165, 70),
    Color32::from_rgb(50, 100, 220),
];

/// Everything that decides what the map looks like, apart from the tree.
pub struct Input<'a> {
    pub config: &'a Config,
    /// Changes along with the configuration.
    pub config_revision: u64,
    pub classes: &'a HashMap<String, usize>,
    pub root: NodeId,
    pub is_drive: bool,
    pub mode: SizeMode,
    pub style: Style,
    pub detail: u16,
    pub free: Option<u64>,
    pub unknown: Option<u64>,
    pub filtered: Option<&'a Filtered>,
    /// Changes whenever `filtered` does.
    pub filter_revision: u64,
    /// Shortest time between two layouts that only follow a scan.
    pub interval: Duration,
    /// Files are still being added, so the tree should be left alone.
    pub scanning: bool,
}

impl Input<'_> {
    pub fn size(&self, tree: &Tree, id: NodeId) -> u64 {
        match self.filtered {
            Some(filtered) => filtered.get(id).size(self.mode),
            None => tree.node(id).size(self.mode),
        }
    }
}

/// What the user asked for with the mouse.
#[derive(Debug, PartialEq)]
pub enum Action {
    Zoom(NodeId),
    Menu(NodeId),
}

struct Block {
    id: NodeId,
    /// Position of the parent in the list of blocks. The first is its own.
    parent: usize,
    depth: u16,
    is_dir: bool,
    /// Contents are drawn inside, so the label goes in the header.
    open: bool,
    /// The folder is what a filter asked for.
    highlighted: bool,
    tag: u8,
    fill: Color32,
    target: Rect,
    name: String,
    size: String,
}

#[derive(Clone, PartialEq)]
struct Look {
    bounds: Rect,
    root: NodeId,
    selected: Option<NodeId>,
    mode: SizeMode,
    style: Style,
    detail: u16,
    config_revision: u64,
    has_free: bool,
    has_unknown: bool,
}

struct Layout {
    look: Look,
    /// Revisions of the tree and the filter, and the free space.
    content: (u64, u64, Option<u64>),
    at: Instant,
}

#[derive(Default)]
pub struct Map {
    pub selected: Option<NodeId>,
    /// Element under the mouse, for tagging.
    pub hovered: Option<NodeId>,
    hovered_since: Option<Instant>,
    trail: Vec<(NodeId, Instant)>,
    blinks: HashMap<NodeId, Instant>,
    /// Selected element and its parents, which are always shown open.
    open_path: Vec<NodeId>,
    /// Parents always come before their children.
    blocks: Vec<Block>,
    /// Where each block is drawn right now, on its way to its target.
    shown: HashMap<NodeId, Rect>,
    layout: Option<Layout>,
}

impl Map {
    /// `tree` is only called when tree data is needed, to keep the lock short.
    pub fn show<T: std::ops::Deref<Target = Tree>>(
        &mut self,
        ui: &mut Ui,
        input: &Input,
        tree: impl Fn() -> T,
    ) -> Option<Action> {
        let bounds = ui.available_rect_before_wrap();
        let response = ui.allocate_rect(bounds, Sense::click());
        {
            let tree = tree();
            if self.selected.is_some_and(|id| tree.node(id).is_removed()) {
                self.selected = None;
            }
            if let Some(wait) = self.update_layout(&tree, input, bounds) {
                ui.ctx().request_repaint_after(wait);
            }
            self.update_blinks(&tree);
        }

        if self.animate(ui.input(|i| i.stable_dt), input.config) {
            ui.ctx().request_repaint();
        } else if input.config.blink && !self.blinks.is_empty() {
            ui.ctx().request_repaint_after(LIVE_INTERVAL);
        }

        let hovered = response.hover_pos().and_then(|pos| self.block_at(pos));
        let hovered_id = hovered.map(|i| self.blocks[i].id);
        let hovered_node = hovered_id.filter(|&id| id < UNKNOWN);
        if self.hovered != hovered_node {
            if let Some(id) = self.hovered.filter(|_| input.config.mouse_trail) {
                self.trail.push((id, Instant::now()));
            }
            self.hovered = hovered_node;
            self.hovered_since = Some(Instant::now());
        }
        self.trail.retain(|(_, at)| at.elapsed() < TRAIL);
        if !self.trail.is_empty() {
            ui.ctx().request_repaint();
        }

        let mut action = None;
        if response.clicked() || response.secondary_clicked() {
            self.selected = hovered_node;
            ui.ctx().request_repaint();
        }
        if response.secondary_clicked() {
            action = hovered_node.map(Action::Menu);
        } else if response.double_clicked_by(PointerButton::Primary) {
            action = hovered_node.map(Action::Zoom);
        }

        self.paint(&ui.painter_at(bounds), input, hovered);
        if let Some(id) = hovered_id {
            tooltip(response, input, id, self.hovered_since, tree);
        }
        action
    }

    /// Lays out again if anything changed. Returns how long to wait if that is
    /// put off.
    fn update_layout(&mut self, tree: &Tree, input: &Input, bounds: Rect) -> Option<Duration> {
        let look = Look {
            bounds,
            root: input.root,
            selected: self.selected,
            mode: input.mode,
            style: input.style,
            detail: input.detail,
            config_revision: input.config_revision,
            has_free: input.free.is_some(),
            has_unknown: input.unknown.is_some(),
        };
        let content = (tree.revision, input.filter_revision, input.free);
        let mut snap = true;
        if let Some(last) = &self.layout {
            if last.look == look {
                if last.content == content {
                    return None;
                }
                let wait = input.interval.saturating_sub(last.at.elapsed());
                if !wait.is_zero() {
                    return Some(wait);
                }
            }
            let zoomed = last.look.root != look.root;
            snap = last.look.bounds != bounds || zoomed && !input.config.animate_zoom;
        }

        self.open_path = self.selected.map(|id| tree.ancestry(id)).unwrap_or_default();
        self.blocks.clear();
        let root = make_block(tree, input, input.root, 0, 0, bounds);
        self.blocks.push(root);
        self.lay_out_children(tree, input, 0);
        self.move_shown(snap);
        self.layout = Some(Layout { look, content, at: Instant::now() });
        None
    }

    fn lay_out_children(&mut self, tree: &Tree, input: &Input, index: usize) {
        let config = input.config;
        let block = &self.blocks[index];
        let (id, depth, rect) = (block.id, block.depth, block.target);
        let wanted = depth < input.detail || self.open_path.contains(&id);
        if !block.is_dir || !wanted || rect.width() < MIN_OPEN || rect.height() < MIN_OPEN {
            return;
        }
        let inner = Rect::from_min_max(
            rect.min + vec2(PADDING, config.font_size + 6.0),
            rect.max - vec2(PADDING, PADDING),
        );
        let min_area = config.min_element * config.min_element;
        let (children, total) = contents(tree, input, id, min_area / inner.area(), config.sort);
        if children.is_empty() {
            return;
        }
        self.blocks[index].open = true;

        let sizes: Vec<u64> = children.iter().map(|c| c.0).collect();
        let bounds =
            treemap::Rect { x: inner.min.x, y: inner.min.y, w: inner.width(), h: inner.height() };
        let mut rects = Vec::with_capacity(sizes.len());
        treemap::squarify(&sizes, total, config.proportion, bounds, &mut rects);

        let min_side = (config.min_element / 2.0).max(1.0);
        for ((size, child), r) in children.into_iter().zip(rects) {
            let rect = Rect::from_min_size(pos2(r.x, r.y), vec2(r.w, r.h)).shrink(0.5);
            if child == HIDDEN || rect.width() < min_side || rect.height() < min_side {
                continue;
            }
            if child >= UNKNOWN {
                let (name, color) = if child == FREE {
                    ("Free space", config.free_color)
                } else {
                    ("Not scanned or not accessible", config.unknown_color)
                };
                self.blocks.push(Block {
                    id: child,
                    parent: index,
                    depth: depth + 1,
                    is_dir: false,
                    open: false,
                    highlighted: false,
                    tag: 0,
                    fill: color32(color),
                    target: rect,
                    name: name.into(),
                    size: format::bytes(size),
                });
                continue;
            }
            let block = make_block(tree, input, child, index, depth + 1, rect);
            self.blocks.push(block);
            self.lay_out_children(tree, input, self.blocks.len() - 1);
        }
    }

    /// Carries drawn positions over to a new layout. Blocks that just appeared
    /// start where they would be inside their parent's current box.
    fn move_shown(&mut self, snap: bool) {
        let old = std::mem::take(&mut self.shown);
        for block in &self.blocks {
            let shown = if snap {
                block.target
            } else if let Some(rect) = old.get(&block.id) {
                *rect
            } else {
                let parent = &self.blocks[block.parent];
                match self.shown.get(&parent.id) {
                    Some(&to) => remap(block.target, parent.target, to),
                    None => block.target,
                }
            };
            self.shown.insert(block.id, shown);
        }
    }

    /// Moves blocks towards their targets. Returns true while any is moving.
    fn animate(&mut self, dt: f32, config: &Config) -> bool {
        // Covers 95% of the way in the configured time.
        let step = 1.0 - (-3.0 * dt.min(0.1) * 1000.0 / config.zoom_ms.max(1) as f32).exp();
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

    /// Maps recent changes to the innermost block that shows them.
    fn update_blinks(&mut self, tree: &Tree) {
        self.blinks.clear();
        for (&id, &at) in &tree.blinks {
            if at.elapsed() >= BLINK {
                continue;
            }
            let mut current = Some(id);
            while let Some(id) = current {
                if self.shown.contains_key(&id) {
                    let latest = self.blinks.entry(id).or_insert(at);
                    *latest = at.max(*latest);
                    break;
                }
                current = tree.node(id).parent();
            }
        }
    }

    /// Innermost block at a position.
    fn block_at(&self, pos: Pos2) -> Option<usize> {
        self.blocks.iter().rposition(|block| self.shown[&block.id].contains(pos))
    }

    fn paint(&self, painter: &Painter, input: &Input, hovered: Option<usize>) {
        let config = input.config;
        let mut selected = None;
        for block in &self.blocks {
            let rect = self.shown[&block.id];
            let border = block.fill.lerp_to_gamma(Color32::BLACK, config.border_contrast * 0.7);
            painter.rect(rect, 1.0, block.fill, Stroke::new(1.0, border), StrokeKind::Inside);
            if config.blink
                && let Some(at) = self.blinks.get(&block.id)
            {
                painter.rect_filled(rect, 1.0, fading(Color32::WHITE, 0.8, *at, BLINK));
            }
            paint_label(painter, block, rect, config.font_size);
            if block.tag > 0 {
                let size = 5.0f32.min(rect.width() / 4.0).min(rect.height() / 4.0);
                let center = rect.right_top() + vec2(-size - 3.0, size + 3.0);
                let color = TAG_COLORS[block.tag as usize - 1];
                painter.circle(center, size, color, Stroke::new(1.0, Color32::BLACK));
            }
            if self.selected == Some(block.id) {
                selected = Some(rect);
            }
        }

        // Drawn last, so that children do not cover them.
        for (id, at) in &self.trail {
            if let Some(rect) = self.shown.get(id) {
                let color = fading(Color32::WHITE, 0.8, *at, TRAIL);
                painter.rect_stroke(*rect, 1.0, Stroke::new(2.0, color), StrokeKind::Inside);
            }
        }
        if let Some(mut index) = hovered.filter(|_| config.highlight_hover) {
            for level in 0..=config.halo_levels {
                let color = Color32::WHITE.gamma_multiply(1.0 / (level as f32 + 1.0));
                let rect = self.shown[&self.blocks[index].id];
                painter.rect_stroke(rect, 1.0, Stroke::new(2.0, color), StrokeKind::Inside);
                if index == 0 {
                    break;
                }
                index = self.blocks[index].parent;
            }
        }
        if let Some(rect) = selected {
            if config.drop_shadow {
                for i in 0..6 {
                    let grown = rect.expand(i as f32 * 1.5).translate(vec2(2.0, 3.0));
                    let color = Color32::from_black_alpha(70 - i * 11);
                    painter.rect_stroke(grown, 3.0, Stroke::new(2.0, color), StrokeKind::Outside);
                }
            }
            let stroke = Stroke::new(3.0, Color32::from_rgb(200, 40, 60));
            painter.rect_stroke(rect, 1.0, stroke, StrokeKind::Inside);
        }
    }
}

/// Describes the element under the mouse.
pub fn tooltip<T: std::ops::Deref<Target = Tree>>(
    response: Response,
    input: &Input,
    id: NodeId,
    since: Option<Instant>,
    tree: impl Fn() -> T,
) {
    let config = input.config;
    let still = since.map_or(Duration::ZERO, |at| at.elapsed());
    if !config.keep_tooltip && still < TOOLTIP_DELAY {
        response.ctx.request_repaint_after(TOOLTIP_DELAY - still);
        return;
    }
    if id >= UNKNOWN {
        response.on_hover_ui_at_pointer(|ui| {
            ui.set_max_width(TOOLTIP_WIDTH);
            ui.strong(if id == FREE { "Free space" } else { "Not scanned or not accessible" });
            let size = if id == FREE { input.free } else { input.unknown };
            ui.label(format::bytes(size.unwrap_or(0)));
            if cfg!(windows) && id == UNKNOWN {
                ui.weak("The status bar can read closed folders as administrator.");
            }
        });
        return;
    }
    response.on_hover_ui_at_pointer(|ui| {
        ui.set_max_width(TOOLTIP_WIDTH);
        let tree = tree();
        let node = tree.node(id);
        let whole = input.size(&tree, input.root).max(1);
        ui.strong(tree.name(id));
        ui.label(format!(
            "{} on disk, {} logical",
            format::bytes(node.size(SizeMode::OnDisk)),
            format::bytes(node.size(SizeMode::Logical)),
        ));
        let shown = input.size(&tree, id);
        if input.filtered.is_some() && node.is_dir() {
            ui.label(format!("{} pass the filter", format::bytes(shown)));
        }
        ui.label(format!("{:.1}% of this view", shown as f64 / whole as f64 * 100.0));
        if node.is_dir() {
            ui.label(format!(
                "{} files, {} direct children",
                format::count(node.files as u64),
                format::count(tree.children(id).count() as u64),
            ));
        } else {
            let now = format::now();
            for (label, time) in [
                ("Created", node.created),
                ("Modified", node.modified),
                ("Accessed", node.accessed),
            ] {
                let date = format::time(time, "%Y-%m-%d %H:%M");
                if date.is_empty() {
                    continue;
                }
                let age = format::age(now.saturating_sub(time) as u64);
                match (config.tooltip_dates, config.tooltip_ages) {
                    (true, true) => ui.label(format!("{label} {date} ({age} ago)")),
                    (true, false) => ui.label(format!("{label} {date}")),
                    (false, true) => ui.label(format!("{label} {age} ago")),
                    (false, false) => break,
                };
            }
        }
        ui.weak(tree.path(id));
    });
}

/// Children of a folder to show, with the size that fills its box. Those with
/// a smaller share than `min_share` are left out. Free and unknown space
/// belong to the folder that fills the view.
pub fn contents(
    tree: &Tree,
    input: &Input,
    id: NodeId,
    min_share: f32,
    sort: bool,
) -> (Vec<(u64, NodeId)>, u64) {
    let mut total = input.size(tree, id);
    let mut spaces = Vec::new();
    if id == input.root {
        spaces.extend(input.unknown.map(|size| (size, UNKNOWN)));
        spaces.extend(input.free.map(|size| (size, FREE)));
        total += spaces.iter().map(|s| s.0).sum::<u64>();
    }
    let min_size = total as f64 * min_share as f64;

    // Drop invisible items before sorting: folders can hold 100k files.
    let is_visible = |&(size, _): &(u64, NodeId)| size > 0 && size as f64 >= min_size;
    let mut children: Vec<(u64, NodeId)> = tree
        .children(id)
        .map(|child| (input.size(tree, child), child))
        .filter(is_visible)
        .collect();
    spaces.retain(is_visible);
    if sort {
        children.sort_unstable_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    }
    if !spaces.is_empty() {
        // The last one ends up in the bottom right corner, whatever its size,
        // as long as everything before it is accounted for.
        let shown: u64 = children.iter().chain(&spaces).map(|c| c.0).sum();
        let hidden = total.saturating_sub(shown);
        children.extend((hidden > 0).then_some((hidden, HIDDEN)));
        children.extend(spaces);
    }
    (children, total)
}

fn make_block(
    tree: &Tree,
    input: &Input,
    id: NodeId,
    parent: usize,
    depth: u16,
    target: Rect,
) -> Block {
    let config = input.config;
    let node = tree.node(id);
    let class = || {
        let extension = extension(tree.name(id))?;
        input.classes.get(&extension).map(|&i| config.classes[i].color)
    };
    let color = if node.is_dir() {
        if depth == 0 && input.is_drive { config.drive_color } else { config.folder_color }
    } else if input.style == Style::Classes {
        class().unwrap_or(config.file_color)
    } else {
        config.file_color
    };
    // Every other folder level is darker, on top of a slow overall fade. Files
    // only fade, since they do not contain anything to stand out from.
    let alternate = if node.is_dir() { (depth % 2) as f32 * 0.4 } else { 0.0 };
    let shade = alternate + depth.min(8) as f32 * 0.03;
    let fill = color32(color).lerp_to_gamma(Color32::BLACK, shade * config.level_contrast);
    // Blocks too small for a label skip the string work.
    let labelled = target.width() >= 30.0 && target.height() >= 14.0;
    Block {
        id,
        parent,
        depth,
        is_dir: node.is_dir(),
        open: false,
        highlighted: node.is_dir()
            && input.filtered.is_some_and(|f| f.filter.highlights(tree.name(id))),
        tag: node.tag,
        fill,
        target,
        name: if labelled { tree.name(id).to_owned() } else { String::new() },
        size: if labelled { format::bytes(input.size(tree, id)) } else { String::new() },
    }
}

fn paint_label(painter: &Painter, block: &Block, rect: Rect, font_size: f32) {
    if block.name.is_empty() || rect.width() < 30.0 || rect.height() < font_size + 2.0 {
        return;
    }
    let line = |text: String, size: f32| {
        // Rounded so that a moving block reuses cached text most of the time.
        let width = ((rect.width() - 6.0) / 8.0).floor() * 8.0;
        let mut format = TextFormat::simple(FontId::proportional(size), TEXT);
        if block.highlighted {
            format.underline = Stroke::new(1.5, TEXT);
        }
        let mut job = LayoutJob::single_section(text, format);
        job.wrap = TextWrapping::truncate_at_width(width);
        painter.layout_job(job)
    };
    if block.open {
        let galley = line(format!("{}  -  {}", block.name, block.size), font_size);
        painter.galley(rect.min + vec2(4.0, 2.0), galley, TEXT);
        return;
    }
    let mut lines = vec![line(block.name.clone(), font_size)];
    if rect.height() >= font_size * 2.0 + 8.0 {
        lines.push(line(block.size.clone(), font_size - 1.0));
    }
    let height: f32 = lines.iter().map(|l| l.size().y).sum();
    let mut y = rect.center().y - height / 2.0;
    for galley in lines {
        let size = galley.size();
        painter.galley(pos2(rect.center().x - size.x / 2.0, y), galley, TEXT);
        y += size.y;
    }
}

pub fn fading(color: Color32, strength: f32, since: Instant, duration: Duration) -> Color32 {
    let left = 1.0 - since.elapsed().as_secs_f32() / duration.as_secs_f32();
    color.gamma_multiply(strength * left.clamp(0.0, 1.0))
}

pub fn color32(Color([r, g, b]): Color) -> Color32 {
    Color32::from_rgb(r, g, b)
}

/// Maps a rectangle from one frame of reference to another.
fn remap(rect: Rect, from: Rect, to: Rect) -> Rect {
    let scale = to.size() / from.size();
    Rect::from_min_size(to.min + (rect.min - from.min) * scale, rect.size() * scale)
}

#[cfg(test)]
mod tests {
    use eframe::egui::{self, Context, Event, Modifiers, RawInput};
    use rustsniffer::filter::Filter;
    use rustsniffer::tree::{Entry, ROOT, flags};

    use super::*;

    const SCREEN: Rect = Rect::from_min_max(pos2(0.0, 0.0), pos2(800.0, 600.0));

    fn file(size: u64) -> Entry {
        Entry { logical: size, on_disk: size, ..Default::default() }
    }

    /// root { big { a.jpg, b.txt }, small }
    fn sample() -> Tree {
        let mut tree = Tree::new(r"C:\root");
        let dir = Entry { flags: flags::DIR, ..Default::default() };
        let big = tree.insert(ROOT, "big", &dir);
        tree.insert(ROOT, "small", &file(100));
        tree.insert(big, "a.jpg", &file(600));
        tree.insert(big, "b.txt", &file(300));
        tree
    }

    struct Harness {
        ctx: Context,
        time: f64,
        tree: Tree,
        map: Map,
        config: Config,
        root: NodeId,
        detail: u16,
        style: Style,
        free: Option<u64>,
        filtered: Option<Filtered>,
        action: Option<Action>,
        /// Lines that the sizes take in the tooltip, if it is open.
        tooltip_rows: Option<usize>,
    }

    impl Harness {
        fn new() -> Self {
            Self {
                ctx: Context::default(),
                time: 0.0,
                tree: sample(),
                map: Map::default(),
                config: Config::default(),
                root: ROOT,
                detail: 5,
                style: Style::Flat,
                free: None,
                filtered: None,
                action: None,
                tooltip_rows: None,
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
            let classes = self.config.class_index();
            let map_input = Input {
                config: &self.config,
                config_revision: 0,
                classes: &classes,
                root: self.root,
                is_drive: true,
                mode: SizeMode::OnDisk,
                style: self.style,
                detail: self.detail,
                free: self.free,
                unknown: None,
                filtered: self.filtered.as_ref(),
                filter_revision: self.filtered.is_some() as u64,
                interval: Duration::ZERO,
                scanning: false,
            };
            let (map, tree, action) = (&mut self.map, &self.tree, &mut self.action);
            let mut output = self.ctx.run_ui(input, |ui| {
                if let Some(new) = map.show(ui, &map_input, || tree) {
                    *action = Some(new);
                }
            });
            // Nothing is rendered here, and egui panics on unhandled textures.
            output.textures_delta.clear();
            self.tooltip_rows = output.shapes.iter().find_map(|shape| match &shape.shape {
                egui::Shape::Text(text) if text.galley.text().contains("on disk, ") => {
                    Some(text.galley.rows.len())
                }
                _ => None,
            });
        }

        fn settle(&mut self) {
            for _ in 0..90 {
                self.frame(vec![]);
            }
        }

        fn click(&mut self, pos: Pos2, button: PointerButton) {
            self.frame(vec![Event::PointerMoved(pos)]);
            for pressed in [true, false] {
                let modifiers = Modifiers::NONE;
                self.frame(vec![Event::PointerButton { pos, button, pressed, modifiers }]);
            }
        }

        fn id(&self, path: &str) -> NodeId {
            self.tree.find(path).unwrap()
        }

        fn rect(&self, path: &str) -> Rect {
            self.map.shown[&self.id(path)]
        }

        fn fill(&self, path: &str) -> Color32 {
            let id = self.id(path);
            self.map.blocks.iter().find(|b| b.id == id).unwrap().fill
        }
    }

    #[test]
    fn children_are_drawn_inside_their_parent() {
        let mut h = Harness::new();
        h.settle();
        assert_eq!(h.map.blocks.len(), 5);
        assert!(h.rect("").contains_rect(h.rect("big")));
        assert!(h.rect("big").contains_rect(h.rect(r"big\a.jpg")));
        assert!(h.rect(r"big\a.jpg").area() > h.rect(r"big\b.txt").area());
        assert!(h.rect(r"big\b.txt").area() > h.rect("small").area());
    }

    #[test]
    fn mouse_selects_zooms_and_opens_the_menu() {
        let mut h = Harness::new();
        h.settle();
        let (pos, a) = (h.rect(r"big\a.jpg").center(), h.id(r"big\a.jpg"));
        h.click(pos, PointerButton::Primary);
        assert_eq!((h.map.selected, &h.action), (Some(a), &None));
        h.click(pos, PointerButton::Primary);
        assert_eq!(h.action, Some(Action::Zoom(a)));
        h.settle();
        h.click(pos, PointerButton::Secondary);
        assert_eq!(h.action, Some(Action::Menu(a)));

        let before = h.rect(r"big\a.jpg");
        h.root = h.id("big");
        h.frame(vec![]);
        let during = h.rect(r"big\a.jpg");
        h.settle();
        let after = h.rect(r"big\a.jpg");
        assert!(before.area() < during.area() && during.area() < after.area());
    }

    #[test]
    fn selection_opens_folders_beyond_the_detail_level() {
        let mut h = Harness::new();
        h.detail = 1;
        h.settle();
        assert_eq!(h.map.blocks.len(), 3);
        h.map.selected = Some(h.id("big"));
        h.settle();
        assert_eq!(h.map.blocks.len(), 5);
        let big = h.id("big");
        h.tree.remove(big);
        h.settle();
        assert_eq!((h.map.selected, h.map.blocks.len()), (None, 2));
    }

    #[test]
    fn free_space_takes_its_share() {
        let mut h = Harness::new();
        h.free = Some(1000);
        h.settle();
        assert_eq!(h.map.blocks.len(), 6);
        let free = h.map.shown[&FREE];
        let ratio = free.area() / h.rect("").area();
        assert!((0.4..0.5).contains(&ratio), "{ratio}");
        h.click(free.center(), PointerButton::Secondary);
        assert_eq!((h.map.selected, &h.action), (None, &None));
    }

    #[test]
    fn free_space_stays_in_the_bottom_right_corner() {
        for free in [30, 100, 700, 5_000, 100_000] {
            let mut h = Harness::new();
            // Too small to draw, which leaves a gap somewhere.
            for _ in 0..200 {
                h.tree.insert(ROOT, "tiny", &file(1));
            }
            h.config.min_element = 20.0;
            h.free = Some(free);
            h.settle();
            let corner = h.map.shown[&FREE].max;
            let distance = (SCREEN.max - corner).length();
            assert!(distance < 8.0, "{free}: {corner:?}");
        }
    }

    #[test]
    fn filter_and_classes_change_the_map() {
        let mut h = Harness::new();
        h.settle();
        let flat = h.fill(r"big\a.jpg");
        h.style = Style::Classes;
        h.settle();
        assert_ne!(h.fill(r"big\a.jpg"), flat);

        let filter = Filter::parse("*.jpg", &[]).unwrap().unwrap();
        let mut filtered = Filtered::new(filter, &h.tree);
        filtered.advance(&h.tree, 100);
        h.filtered = Some(filtered);
        h.settle();
        assert_eq!(h.map.blocks.len(), 3);
    }

    #[test]
    fn tooltip_does_not_stay_narrow() {
        let mut h = Harness::new();
        h.config.keep_tooltip = true;
        h.free = Some(500);
        h.settle();
        let (free, file) = (h.map.shown[&FREE].center(), h.rect(r"big\a.jpg").center());
        for _ in 0..3 {
            for pos in [free, file] {
                h.frame(vec![Event::PointerMoved(pos)]);
                h.settle();
            }
            assert_eq!(h.tooltip_rows, Some(1));
        }
    }

    #[test]
    fn huge_folders_only_lay_out_what_is_visible() {
        let mut h = Harness::new();
        h.tree = Tree::new(r"C:\root");
        h.tree.insert(ROOT, "large", &file(1_000_000_000));
        for _ in 0..200_000 {
            h.tree.insert(ROOT, "tiny", &file(1));
        }
        h.settle();
        assert_eq!(h.map.blocks.len(), 2);
    }
}
