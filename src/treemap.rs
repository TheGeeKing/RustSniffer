//! Squarified treemap, after Bruls, Huizing and van Wijk.

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    pub fn area(&self) -> f64 {
        self.w as f64 * self.h as f64
    }
}

/// Splits `bounds` into one rectangle per size and appends them to `out`.
///
/// Descending sizes give the best shapes, but any order works. `total` may be
/// larger than the sum of `sizes`; the difference stays empty, which lets
/// callers drop items too small to see. `proportion` is the preferred width of
/// a rectangle relative to its height.
pub fn squarify(sizes: &[u64], total: u64, proportion: f32, bounds: Rect, out: &mut Vec<Rect>) {
    if total == 0 {
        return;
    }
    // Lay out squares in a stretched space, then undo the stretch.
    let mut free = Rect { x: 0.0, y: 0.0, w: bounds.w / proportion, h: bounds.h };
    let scale = free.area() / total as f64;
    let first = out.len();
    let mut start = 0;
    while start < sizes.len() {
        let side = free.w.min(free.h) as f64;
        let mut sum = sizes[start] as f64 * scale;
        let (mut largest, mut smallest) = (sum, sum);
        let mut worst = worst_ratio(largest, smallest, sum, side);
        let mut end = start + 1;
        while end < sizes.len() {
            let area = sizes[end] as f64 * scale;
            let (large, small) = (largest.max(area), smallest.min(area));
            let ratio = worst_ratio(large, small, sum + area, side);
            if ratio > worst {
                break;
            }
            (largest, smallest, worst) = (large, small, ratio);
            sum += area;
            end += 1;
        }
        free = place_row(&sizes[start..end], scale, sum, free, out);
        start = end;
    }
    for rect in &mut out[first..] {
        rect.x = bounds.x + rect.x * proportion;
        rect.y += bounds.y;
        rect.w *= proportion;
    }
}

/// Worst aspect ratio in a row, given its largest and smallest areas.
fn worst_ratio(largest: f64, smallest: f64, sum: f64, side: f64) -> f64 {
    let (side2, sum2) = (side * side, sum * sum);
    (side2 * largest / sum2).max(sum2 / (side2 * smallest))
}

/// Places a row along the shorter side and returns the space left over.
fn place_row(sizes: &[u64], scale: f64, sum: f64, free: Rect, out: &mut Vec<Rect>) -> Rect {
    let vertical = free.w >= free.h;
    let side = free.w.min(free.h) as f64;
    let depth = if side > 0.0 { sum / side } else { 0.0 };
    // Rounding must not push the row past the edge.
    let depth = (depth as f32).min(free.w.max(free.h));
    let mut offset = 0.0f64;
    for &size in sizes {
        let share = if sum > 0.0 { size as f64 * scale / sum } else { 0.0 };
        let length = (share * side) as f32;
        out.push(if vertical {
            Rect { x: free.x, y: free.y + offset as f32, w: depth, h: length }
        } else {
            Rect { x: free.x + offset as f32, y: free.y, w: length, h: depth }
        });
        offset += share * side;
    }
    if vertical {
        Rect { x: free.x + depth, w: free.w - depth, ..free }
    } else {
        Rect { y: free.y + depth, h: free.h - depth, ..free }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BOUNDS: Rect = Rect { x: 10.0, y: 20.0, w: 600.0, h: 400.0 };

    fn layout(sizes: &[u64], total: u64) -> Vec<Rect> {
        let mut out = Vec::new();
        squarify(sizes, total, 1.0, BOUNDS, &mut out);
        out
    }

    #[test]
    fn areas_are_proportional_and_inside_bounds() {
        let sizes = [600, 600, 400, 300, 200, 200, 100];
        let rects = layout(&sizes, 2400);
        assert_eq!(rects.len(), sizes.len());
        for (rect, size) in rects.iter().zip(sizes) {
            assert!((rect.area() - size as f64 * 100.0).abs() < 1.0, "{rect:?}");
            assert!(rect.x >= 9.99 && rect.x + rect.w <= 610.01, "{rect:?}");
            assert!(rect.y >= 19.99 && rect.y + rect.h <= 420.01, "{rect:?}");
        }
    }

    #[test]
    fn rectangles_do_not_overlap() {
        let rects = layout(&[50, 30, 20, 10, 5, 5, 1], 121);
        for (i, a) in rects.iter().enumerate() {
            for b in &rects[i + 1..] {
                let w = (a.x + a.w).min(b.x + b.w) - a.x.max(b.x);
                let h = (a.y + a.h).min(b.y + b.h) - a.y.max(b.y);
                assert!(w < 0.01 || h < 0.01, "{a:?} overlaps {b:?}");
            }
        }
    }

    #[test]
    fn unlisted_total_stays_empty() {
        let area: f64 = layout(&[50, 25], 100).iter().map(Rect::area).sum();
        assert!((area - BOUNDS.area() * 0.75).abs() < 1.0);
    }

    #[test]
    fn handles_empty_and_zero_input() {
        assert!(layout(&[], 0).is_empty());
        assert!(layout(&[0, 0], 0).is_empty());
        assert!(layout(&[10, 0], 10).iter().all(|r| r.w.is_finite() && r.h.is_finite()));
    }

    #[test]
    fn proportion_widens_rectangles() {
        let average = |proportion| {
            let mut out = Vec::new();
            squarify(&[1; 24], 24, proportion, BOUNDS, &mut out);
            out.iter().map(|r| r.w / r.h).sum::<f32>() / 24.0
        };
        assert!(average(3.0) > average(1.0) * 1.5);
        assert!(average(1.0) > average(0.4) * 1.5);
    }
}
