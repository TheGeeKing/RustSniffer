//! Gives the program file its icon and name, for Explorer and the Task Manager.

use std::path::PathBuf;
use std::{env, fs};

#[path = "src/icon.rs"]
mod icon;

const SIZES: [usize; 8] = [16, 20, 24, 32, 40, 48, 64, 256];

fn main() {
    println!("cargo::rerun-if-changed=build.rs");
    println!("cargo::rerun-if-changed=src/icon.rs");
    if env::var_os("CARGO_CFG_WINDOWS").is_none() {
        return;
    }
    let path = PathBuf::from(env::var_os("OUT_DIR").unwrap()).join("icon.ico");
    fs::write(&path, icon_file()).unwrap();
    winresource::WindowsResource::new()
        .set_icon(path.to_str().unwrap())
        .set("ProductName", "RustSniffer")
        .set("FileDescription", "RustSniffer")
        .compile()
        .unwrap();
}

/// An .ico file with one uncompressed image for each size.
fn icon_file() -> Vec<u8> {
    let mut directory = Vec::new();
    let mut images = Vec::new();
    directory.extend([0, 0, 1, 0, SIZES.len() as u8, 0]);
    let start = directory.len() + SIZES.len() * 16;
    for size in SIZES {
        // Rows of one bit per pixel for transparency, which is not used.
        let mask = vec![0; size.div_ceil(32) * 4 * size];
        let offset = start + images.len();
        images.extend(40u32.to_le_bytes());
        images.extend((size as u32).to_le_bytes());
        // Counts the rows of the mask too.
        images.extend((size as u32 * 2).to_le_bytes());
        images.extend([1, 0, 32, 0]);
        images.extend([0; 24]);
        for row in icon::draw(size).chunks_exact(size * 4).rev() {
            images.extend(row.as_chunks::<4>().0.iter().flat_map(|&[r, g, b, a]| [b, g, r, a]));
        }
        images.extend(mask);
        // 256 is written as 0.
        directory.extend([size as u8, size as u8, 0, 0, 1, 0, 32, 0]);
        directory.extend(((start + images.len() - offset) as u32).to_le_bytes());
        directory.extend((offset as u32).to_le_bytes());
    }
    directory.extend(images);
    directory
}
