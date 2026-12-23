//! Writes the icon as a bitmap file, for packages that need one.
//! Usage: icon <size> <file>

use std::fs;

#[path = "../src/icon.rs"]
mod icon;

fn main() -> std::io::Result<()> {
    let mut arguments = std::env::args().skip(1);
    let (Some(size), Some(file)) =
        (arguments.next().and_then(|size| size.parse::<usize>().ok()), arguments.next())
    else {
        eprintln!("usage: icon <size> <file>");
        std::process::exit(1);
    };
    // Rows of three bytes per pixel, filled up to a multiple of four.
    let padding = vec![0; (size * 3).next_multiple_of(4) - size * 3];
    let mut rows = Vec::new();
    for row in icon::draw(size).chunks_exact(size * 4).rev() {
        rows.extend(row.as_chunks::<4>().0.iter().flat_map(|&[r, g, b, _]| [b, g, r]));
        rows.extend(&padding);
    }
    const HEADERS: u32 = 14 + 40;
    let mut bytes = b"BM".to_vec();
    bytes.extend((HEADERS + rows.len() as u32).to_le_bytes());
    bytes.extend([0; 4]);
    bytes.extend(HEADERS.to_le_bytes());
    bytes.extend(40u32.to_le_bytes());
    bytes.extend((size as u32).to_le_bytes());
    bytes.extend((size as u32).to_le_bytes());
    bytes.extend([1, 0, 24, 0]);
    bytes.extend([0; 24]);
    bytes.extend(rows);
    fs::write(file, bytes)
}
