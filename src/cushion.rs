//! Shaded map of all files, like the one of WinDirStat.
//!
//! The layout needs the tree, so it runs here a slice at a time. Turning it
//! into an image does not, so that happens on another thread.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use eframe::egui::{
    Color32, ColorImage, PointerButton, Pos2, Rect, Sense, Stroke, StrokeKind, TextureHandle,
    TextureOptions, Ui, pos2, vec2,
};
use rustsniffer::config::class_of;
use rustsniffer::tree::{BLINK, NodeId, SizeMode, Tree};
use rustsniffer::treemap;

use crate::map::{
    self, Action, FREE, HIDDEN, Input, OTHER, TAG_COLORS, UNKNOWN, color32, contents,
};
use crate::task::{Task, poll};

/// Time spent on the layout in each frame.
const SLICE: Duration = Duration::from_millis(6);
/// Shortest time between two maps that only follow changes on disk.
const INTERVAL: Duration = Duration::from_millis(700);
/// The same two during a scan, which waits whenever the tree is in use.
const SCAN_SLICE: Duration = Duration::from_millis(2);
const SCAN_INTERVAL: Duration = Duration::from_millis(1500);
/// Smallest area of a file, in pixels.
const MIN_AREA: f32 = 2.0;
/// Smallest side of a folder that is divided further, in pixels.
const MIN_FOLDER: u16 = 3;

/// Height of the outermost cushion, and how much flatter each level gets.
const HEIGHT: f32 = 0.38;
const FLATTEN: f32 = 0.91;
const AMBIENT: f32 = 0.15;
/// Direction of the light, already of length 1.
const LIGHT: [f32; 3] = [-0.099, -0.099, 0.990];

const FOLDER: Color32 = Color32::from_rgb(0x70, 0x70, 0x74);
const GAP: Color32 = Color32::from_rgb(0x34, 0x34, 0x37);
/// Class of everything that is not a file.
const NO_CLASS: u16 = u16::MAX;

/// Slopes of a curved surface: factors for x², y², x and y.
type Surface = [f32; 4];

#[derive(Clone, Debug)]
struct Tile {
    id: NodeId,
    /// Left, top, right and bottom, in pixels.
    rect: [u16; 4],
    surface: Surface,
    color: Color32,
    class: u16,
    tag: u8,
    /// Divided into the tiles that follow. Only what they leave free is drawn.
    open: bool,
}

/// A folder whose contents still have to be placed.
struct Folder {
    tile: usize,
    height: f32,
}

#[derive(Clone, PartialEq)]
struct Look {
    size: [usize; 2],
    root: NodeId,
    mode: SizeMode,
    config_revision: u64,
    has_free: bool,
    has_unknown: bool,
}

/// Revisions of the tree and the filter, and the free space.
type Content = (u64, u64, Option<u64>);

struct Job {
    look: Look,
    content: Content,
    tiles: Vec<Tile>,
    folders: Vec<Folder>,
}

/// A finished layout.
struct Tiles {
    look: Look,
    content: Content,
    list: Vec<Tile>,
    index: HashMap<NodeId, u32>,
    tagged: Vec<u32>,
}

struct Drawn {
    tiles: Arc<Tiles>,
    highlight: Option<usize>,
    image: ColorImage,
}

#[derive(Default)]
pub struct Cushion {
    job: Option<Job>,
    drawing: Option<Task<Drawn>>,
    shown: Option<Shown>,
    /// Element under the mouse, and since when.
    last_hovered: Option<NodeId>,
    hovered_since: Option<Instant>,
}

struct Shown {
    tiles: Arc<Tiles>,
    highlight: Option<usize>,
    texture: TextureHandle,
    at: Instant,
}

impl Cushion {
    pub fn forget_image(&mut self) {
        self.shown = None;
    }

    /// Shows the map in all the space left. `highlight` is a file class.
    pub fn show<T: std::ops::Deref<Target = Tree>>(
        &mut self,
        ui: &mut Ui,
        input: &Input,
        highlight: Option<usize>,
        selected: &mut Option<NodeId>,
        hovered: &mut Option<NodeId>,
        tree: impl Fn() -> T,
    ) -> Option<Action> {
        let bounds = ui.available_rect_before_wrap();
        let response = ui.allocate_rect(bounds, Sense::click());
        let scale = ui.ctx().pixels_per_point();
        let limit = ui.input(|i| i.max_texture_side).min(u16::MAX as usize);
        let pixels = |length: f32| ((length * scale) as usize).clamp(1, limit);
        let size = [pixels(bounds.width()), pixels(bounds.height())];
        self.update(ui, input, size, highlight, &tree);

        let painter = ui.painter_at(bounds);
        painter.rect_filled(bounds, 0.0, GAP);
        let shown = self.shown.as_ref()?;
        // While resizing, the last image is stretched to fit.
        let image = shown.tiles.look.size;
        let area = Rect::from_min_size(bounds.min, vec2(size[0] as f32, size[1] as f32) / scale);
        let uv = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
        painter.image(shown.texture.id(), area, uv, Color32::WHITE);
        let factor = vec2(area.width() / image[0] as f32, area.height() / image[1] as f32);
        let place = |tile: &Tile| {
            let [left, top, right, bottom] = tile.rect.map(f32::from);
            Rect::from_min_max(
                area.min + vec2(left, top) * factor,
                area.min + vec2(right, bottom) * factor,
            )
        };
        let tile_of =
            |id: NodeId| shown.tiles.index.get(&id).map(|&i| &shown.tiles.list[i as usize]);

        for &i in &shown.tiles.tagged {
            let tile = &shown.tiles.list[i as usize];
            let rect = place(tile);
            let radius = 5.0f32.min(rect.width() / 4.0).min(rect.height() / 4.0);
            let center = rect.right_top() + vec2(-radius - 3.0, radius + 3.0);
            let stroke = Stroke::new(1.0, Color32::BLACK);
            painter.circle(center, radius, TAG_COLORS[tile.tag as usize - 1], stroke);
        }
        let selected_tile = {
            let tree = tree();
            if selected.is_some_and(|id| tree.node(id).is_removed()) {
                *selected = None;
            }
            if input.config.blink {
                for (&id, &at) in tree.blinks.iter().filter(|(_, at)| at.elapsed() < BLINK) {
                    // A whole folder does not light up for something inside it
                    // that is too small to see.
                    let tile = visible(&tree, id, tile_of);
                    if let Some(tile) = tile.filter(|tile| !tile.open || tile.id == id) {
                        let color = map::fading(Color32::WHITE, 0.8, at, BLINK);
                        painter.rect_filled(place(tile), 0.0, color);
                        ui.ctx().request_repaint_after(map::LIVE_INTERVAL);
                    }
                }
            }
            selected.and_then(|id| visible(&tree, id, tile_of))
        };

        // Later tiles are inside earlier ones.
        let under_mouse = response.hover_pos().and_then(|pos| {
            let pos = (pos - area.min) / factor;
            shown.tiles.list.iter().rfind(|tile| tile.contains(pos.to_pos2()))
        });
        let node = under_mouse.map(|tile| tile.id).filter(|&id| id < HIDDEN);
        if node.is_some() {
            *hovered = node;
        }
        if self.last_hovered != node {
            self.last_hovered = node;
            self.hovered_since = Some(Instant::now());
        }
        if let Some(tile) = under_mouse.filter(|_| input.config.highlight_hover) {
            let stroke = Stroke::new(1.5, Color32::WHITE);
            painter.rect_stroke(place(tile), 0.0, stroke, StrokeKind::Inside);
        }
        if let Some(tile) = selected_tile {
            let rect = place(tile);
            painter.rect_stroke(rect, 0.0, Stroke::new(4.0, Color32::BLACK), StrokeKind::Middle);
            painter.rect_stroke(rect, 0.0, Stroke::new(2.0, Color32::WHITE), StrokeKind::Middle);
        }

        let mut action = None;
        if response.clicked() || response.secondary_clicked() {
            *selected = node;
            ui.ctx().request_repaint();
        }
        if response.secondary_clicked() {
            action = node.map(Action::Menu);
        } else if response.double_clicked_by(PointerButton::Primary) {
            // One level at a time, since the tile is usually far below.
            let tree = tree();
            let next = node.and_then(|id| {
                let path = tree.ancestry(id);
                let root = path.iter().position(|&id| id == input.root)?;
                path.get(root + 1).copied()
            });
            action = next.filter(|&id| tree.node(id).is_dir()).map(Action::Zoom);
        }
        if let Some(tile) = under_mouse {
            map::tooltip(response, input, tile.id, self.hovered_since, tree);
        }
        action
    }

    /// Brings the image up to date, in the background as far as possible.
    fn update<T: std::ops::Deref<Target = Tree>>(
        &mut self,
        ui: &Ui,
        input: &Input,
        size: [usize; 2],
        highlight: Option<usize>,
        tree: impl Fn() -> T,
    ) {
        let look = Look {
            size,
            root: input.root,
            mode: input.mode,
            config_revision: input.config_revision,
            has_free: input.free.is_some(),
            has_unknown: input.unknown.is_some(),
        };
        if let Some(drawn) = poll(&mut self.drawing) {
            let options = TextureOptions::LINEAR;
            let texture = ui.ctx().load_texture("cushions", drawn.image, options);
            let (tiles, highlight) = (drawn.tiles, drawn.highlight);
            self.shown = Some(Shown { tiles, highlight, texture, at: Instant::now() });
        }
        if self.job.as_ref().is_some_and(|job| job.look != look) {
            self.job = None;
        }
        if self.job.is_none() && self.drawing.is_none() {
            let tree = tree();
            let content = (tree.revision, input.filter_revision, input.free);
            match &self.shown {
                Some(shown) if shown.tiles.look == look => {
                    if shown.highlight != highlight {
                        let tiles = Arc::clone(&shown.tiles);
                        self.draw(ui, input, tiles, highlight);
                    } else if shown.tiles.content != content {
                        let pause = if input.scanning { SCAN_INTERVAL } else { INTERVAL };
                        let wait = pause.max(input.interval).saturating_sub(shown.at.elapsed());
                        if wait.is_zero() {
                            self.job = Some(Job::new(&tree, input, look, content));
                        } else {
                            ui.ctx().request_repaint_after(wait);
                        }
                    }
                }
                _ => self.job = Some(Job::new(&tree, input, look, content)),
            }
        }
        if let Some(job) = &mut self.job {
            let slice = if input.scanning { SCAN_SLICE } else { SLICE };
            if job.advance(&tree(), input, slice)
                && self.drawing.is_none()
                && let Some(job) = self.job.take()
            {
                self.draw(ui, input, Arc::new(job.finish()), highlight);
            } else if input.scanning {
                ui.ctx().request_repaint_after(input.interval);
            } else {
                ui.ctx().request_repaint();
            }
        }
    }

    fn draw(&mut self, ui: &Ui, input: &Input, tiles: Arc<Tiles>, highlight: Option<usize>) {
        let shaded = input.config.cushions;
        self.drawing = Some(Task::new(ui.ctx(), move || {
            let image = render(&tiles.list, tiles.look.size, shaded, highlight);
            Drawn { tiles, highlight, image }
        }));
    }
}

/// Tile of an element, or of the innermost folder around it that has one.
fn visible<'a>(
    tree: &Tree,
    id: NodeId,
    tile_of: impl Fn(NodeId) -> Option<&'a Tile>,
) -> Option<&'a Tile> {
    std::iter::successors(Some(id), |&id| tree.node(id).parent()).find_map(tile_of)
}

impl Tile {
    fn contains(&self, pos: Pos2) -> bool {
        let [left, top, right, bottom] = self.rect.map(f32::from);
        (left..right).contains(&pos.x) && (top..bottom).contains(&pos.y)
    }
}

impl Job {
    fn new(tree: &Tree, input: &Input, look: Look, content: Content) -> Self {
        let rect = [0, 0, look.size[0] as u16, look.size[1] as u16];
        let mut job = Self { look, content, tiles: Vec::new(), folders: Vec::new() };
        job.add(tree, input, input.root, rect, [0.0; 4], HEIGHT, &mut String::new());
        job
    }

    /// Places more tiles. Returns true once all are done.
    fn advance(&mut self, tree: &Tree, input: &Input, slice: Duration) -> bool {
        let start = Instant::now();
        let mut buffer = String::new();
        let mut rects = Vec::new();
        while let Some(Folder { tile, height }) = self.folders.pop() {
            let Tile { id, rect, surface, .. } = self.tiles[tile];
            let [left, top, right, bottom] = rect.map(f32::from);
            let bounds = treemap::Rect { x: left, y: top, w: right - left, h: bottom - top };
            let min_share = MIN_AREA / bounds.area() as f32;
            let (children, total) = contents(tree, input, id, min_share, true);
            if !children.is_empty() {
                self.tiles[tile].open = true;
                let sizes: Vec<u64> = children.iter().map(|child| child.0).collect();
                rects.clear();
                treemap::squarify(&sizes, total, input.config.proportion, bounds, &mut rects);
                for (&(_, child), r) in children.iter().zip(&rects) {
                    // Neighbors share an edge, so rounding leaves no gaps.
                    let rect = [r.x, r.y, r.x + r.w, r.y + r.h].map(|side| side.round() as u16);
                    if child != HIDDEN && rect[0] < rect[2] && rect[1] < rect[3] {
                        self.add(tree, input, child, rect, surface, height, &mut buffer);
                    }
                }
            }
            if start.elapsed() > slice {
                return self.folders.is_empty();
            }
        }
        true
    }

    #[allow(clippy::too_many_arguments)] // All of it describes one tile.
    fn add(
        &mut self,
        tree: &Tree,
        input: &Input,
        id: NodeId,
        rect: [u16; 4],
        outer: Surface,
        height: f32,
        buffer: &mut String,
    ) {
        let config = input.config;
        let mut tile = Tile {
            id,
            rect,
            surface: add_ridge(outer, rect, height),
            color: FOLDER,
            class: NO_CLASS,
            tag: 0,
            open: false,
        };
        if id == FREE || id == UNKNOWN {
            let color = if id == FREE { config.free_color } else { config.unknown_color };
            tile.color = color32(color);
        } else {
            let node = tree.node(id);
            tile.tag = node.tag;
            if !node.is_dir() {
                let class = class_of(tree.name(id), input.classes, buffer);
                tile.class = class.unwrap_or(config.classes.len()) as u16;
                tile.color = class.map_or(OTHER, |i| color32(config.classes[i].color));
            } else if rect[2] - rect[0] >= MIN_FOLDER && rect[3] - rect[1] >= MIN_FOLDER {
                self.folders.push(Folder { tile: self.tiles.len(), height: height * FLATTEN });
            }
        }
        self.tiles.push(tile);
    }

    fn finish(self) -> Tiles {
        let index = self.tiles.iter().zip(0..).map(|(tile, i)| (tile.id, i)).collect();
        let tagged = self.tiles.iter().zip(0..).filter(|(tile, _)| tile.tag > 0);
        let tagged = tagged.map(|(_, i)| i).collect();
        Tiles { look: self.look, content: self.content, list: self.tiles, index, tagged }
    }
}

/// Puts a bump on a surface that is zero at the edges of the rectangle.
fn add_ridge([x2, y2, x, y]: Surface, rect: [u16; 4], height: f32) -> Surface {
    let [left, top, right, bottom] = rect.map(f32::from);
    let across = 4.0 * height / (right - left);
    let down = 4.0 * height / (bottom - top);
    [x2 - across, y2 - down, x + across * (left + right), y + down * (top + bottom)]
}

fn render(
    tiles: &[Tile],
    [width, height]: [usize; 2],
    shaded: bool,
    class: Option<usize>,
) -> ColorImage {
    let mut pixels = vec![GAP; width * height];
    for tile in tiles.iter().filter(|tile| !tile.open) {
        let color = match class {
            Some(class) if tile.class as usize != class => {
                let gray = Color32::from_gray((tile.color.intensity() * 255.0) as u8);
                gray.lerp_to_gamma(GAP, 0.75)
            }
            _ => tile.color,
        };
        let [red, green, blue, _] = color.to_array().map(f32::from);
        let [x2, y2, x1, y1] = tile.surface;
        let [left, top, right, bottom] = tile.rect.map(usize::from);
        let framed = right - left > 2 && bottom - top > 2;
        for y in top..bottom {
            let slope_y = -(2.0 * y2 * (y as f32 + 0.5) + y1);
            let row = &mut pixels[y * width + left..y * width + right];
            for (x, pixel) in (left..right).zip(row) {
                let light = if shaded {
                    let slope_x = -(2.0 * x2 * (x as f32 + 0.5) + x1);
                    let length = (slope_x * slope_x + slope_y * slope_y + 1.0).sqrt();
                    let cos = (slope_x * LIGHT[0] + slope_y * LIGHT[1] + LIGHT[2]) / length;
                    (AMBIENT + (1.0 - AMBIENT) * cos.max(0.0)) * 1.1
                } else if framed && (x + 1 == right || y + 1 == bottom) {
                    0.6
                } else {
                    1.0
                };
                // Converting to u8 stops at 255.
                *pixel = Color32::from_rgb(
                    (red * light) as u8,
                    (green * light) as u8,
                    (blue * light) as u8,
                );
            }
        }
    }
    ColorImage::new([width, height], pixels)
}

#[cfg(test)]
mod tests {
    use rustsniffer::config::{Config, Style};
    use rustsniffer::tree::{Entry, ROOT, flags};

    use super::*;

    fn file(size: u64) -> Entry {
        Entry { logical: size, on_disk: size, ..Default::default() }
    }

    fn tiles(tree: &Tree, config: &Config, free: Option<u64>, size: [usize; 2]) -> Tiles {
        let classes = config.class_index();
        let input = Input {
            config,
            config_revision: 0,
            classes: &classes,
            root: ROOT,
            is_drive: true,
            mode: SizeMode::OnDisk,
            style: Style::Flat,
            detail: 1,
            free,
            unknown: None,
            filtered: None,
            filter_revision: 0,
            interval: Duration::ZERO,
            scanning: false,
        };
        let look = Look {
            size,
            root: ROOT,
            mode: input.mode,
            config_revision: 0,
            has_free: free.is_some(),
            has_unknown: false,
        };
        let mut job = Job::new(tree, &input, look, (0, 0, free));
        // One folder at a time.
        while !job.advance(tree, &input, Duration::ZERO) {}
        job.finish()
    }

    fn sample() -> Tree {
        let mut tree = Tree::new("root");
        let dir = Entry { flags: flags::DIR, ..Default::default() };
        let deep = tree.insert(ROOT, "deep", &dir);
        let deeper = tree.insert(deep, "deeper", &dir);
        for i in 1..40 {
            tree.insert(deeper, &format!("{i}.mp4"), &file(i * 10));
            tree.insert(deep, &format!("{i}.zip"), &file(i * 7));
        }
        tree
    }

    #[test]
    fn files_cover_every_pixel_once() {
        let size = [331, 177];
        let tiles = tiles(&sample(), &Config::default(), Some(3000), size);
        let mut covered = vec![0u8; size[0] * size[1]];
        for tile in tiles.list.iter().filter(|tile| !tile.open) {
            let [left, top, right, bottom] = tile.rect.map(usize::from);
            for y in top..bottom {
                covered[y * size[0] + left..y * size[0] + right].iter_mut().for_each(|n| *n += 1);
            }
        }
        assert!(covered.iter().all(|&n| n == 1));
        let free = &tiles.list[tiles.index[&FREE] as usize];
        assert_eq!(free.rect[2..], [331, 177]);
    }

    #[test]
    fn cushions_are_lit_from_the_top_left_and_types_stand_out() {
        let mut tree = Tree::new("root");
        tree.insert(ROOT, "a.mp4", &file(100));
        tree.insert(ROOT, "b.zip", &file(100));
        let config = Config::default();
        let tiles = tiles(&tree, &config, None, [200, 100]);
        let image = render(&tiles.list, [200, 100], true, None);
        let light = |image: &ColorImage, x, y| image[(x, y)].intensity();
        assert!(light(&image, 30, 30) > light(&image, 98, 98));
        let flat = render(&tiles.list, [200, 100], false, None);
        assert_eq!(light(&flat, 10, 10), light(&flat, 80, 80));

        let class = config.class_index()["mp4"];
        let marked = render(&tiles.list, [200, 100], false, Some(class));
        let at = |id: NodeId| tiles.list[tiles.index[&id] as usize].rect.map(usize::from);
        let ([x, y, ..], [u, v, ..]) = (at(1), at(2));
        assert_eq!(marked[(x + 5, y + 5)], flat[(x + 5, y + 5)]);
        assert_ne!(marked[(u + 5, v + 5)], flat[(u + 5, v + 5)]);
    }
}
