//! The icon: a folder with a few blocks inside. Used by the build script too.

/// Left, top, right, bottom and color, on a grid of 32. Later ones cover
/// earlier ones.
const BLOCKS: [([usize; 4], [u8; 3]); 5] = [
    ([0, 0, 32, 32], [0x7a, 0x5a, 0x30]),
    ([2, 2, 30, 30], [0xf2, 0xca, 0x90]),
    ([4, 8, 17, 28], [0x4f, 0x8f, 0xd0]),
    ([19, 8, 28, 17], [0xd8, 0x70, 0x50]),
    ([19, 19, 28, 28], [0x70, 0xb8, 0x70]),
];

/// Draws the icon as rows of red, green, blue and alpha.
pub fn draw(size: usize) -> Vec<u8> {
    let mut rgba = Vec::with_capacity(size * size * 4);
    for i in 0..size * size {
        // Middle of the pixel.
        let place = |i: usize| (2 * i + 1) * 16 / size;
        let (x, y) = (place(i % size), place(i / size));
        let covers = |block: &&([usize; 4], [u8; 3])| {
            let [left, top, right, bottom] = block.0;
            (left..right).contains(&x) && (top..bottom).contains(&y)
        };
        let [r, g, b] = BLOCKS.iter().rfind(covers).map_or([0; 3], |block| block.1);
        rgba.extend([r, g, b, 255]);
    }
    rgba
}
