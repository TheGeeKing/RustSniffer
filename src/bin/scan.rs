//! Command line scan, for benchmarking and checking totals.

use std::path::PathBuf;
use std::process::ExitCode;

use rustsniffer::format::{bytes, count};
use rustsniffer::scan::{Options, Scan};
use rustsniffer::tree::{ROOT, SizeMode, flags};

fn main() -> ExitCode {
    let Some(path) = std::env::args_os().nth(1).map(PathBuf::from) else {
        eprintln!("usage: scan <folder> [threads] [folders]");
        return ExitCode::FAILURE;
    };
    let options = Options {
        threads: std::env::args().nth(2).and_then(|n| n.parse().ok()),
        watch: false,
        // For comparing both ways to scan a drive.
        file_table: std::env::args().all(|word| word != "folders"),
        ..Default::default()
    };
    let scan = match Scan::start(&path, options) {
        Ok(scan) => scan,
        Err(error) => {
            eprintln!("cannot read {}: {error}", path.display());
            return ExitCode::FAILURE;
        }
    };
    scan.wait();

    let tree = scan.tree();
    let root = tree.node(ROOT);
    let elapsed = scan.elapsed();
    let duplicates = (0..tree.len() as u32)
        .filter(|&id| tree.node(id).flags & flags::HARD_LINK_DUPLICATE != 0)
        .count();
    println!("path        {}", tree.name(ROOT));
    println!("read from   {}", if scan.is_from_table() { "file table" } else { "folders" });
    println!("files       {}", count(root.files as u64));
    println!("folders     {}", count(tree.len() as u64 - root.files as u64));
    println!(
        "on disk     {} ({})",
        root.size(SizeMode::OnDisk),
        bytes(root.size(SizeMode::OnDisk))
    );
    println!(
        "logical     {} ({})",
        root.size(SizeMode::Logical),
        bytes(root.size(SizeMode::Logical))
    );
    println!("hard links  {} not counted twice", count(duplicates as u64));
    println!("unreadable  {} folders", count(tree.unreadable() as u64));
    println!("tree memory {}", bytes(tree.memory() as u64));
    println!("time        {:.3} s", elapsed.as_secs_f64());
    println!("speed       {} items/s", count((tree.len() as f64 / elapsed.as_secs_f64()) as u64));
    // Why the file table was not used, among folders that could not be read.
    for entry in scan.log().iter().filter(|entry| !entry.text.starts_with("Cannot read")) {
        println!("log         {}", entry.text);
    }
    ExitCode::SUCCESS
}
