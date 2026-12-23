# RustSniffer

A fast disk space visualizer for Windows, written in Rust. Folders are nested boxes sized by the space they use.

## Use

```powershell
cargo run --release                  # choose a drive or folder
cargo run --release -- C:\Windows    # scan a folder right away
```

| Input | Action |
| --- | --- |
| Double-click | Zoom into a folder |
| Backspace, mouse back button | Zoom out |
| `+` / `-` | Show more or fewer levels |
| Right-click | Show in Explorer, copy path |
| F5 | Scan again |

## How sizes are counted

- **On disk** is the allocated space, so compressed, sparse and cloud-only files count for what they really use. **Logical** is the file length.
- On NTFS, a file with several hard links counts once, under whichever link is read first.
- Junctions and symbolic links are listed but not followed.
- Folders you have no right to read count as zero. The status bar shows how many there are.
- Space used by the file system itself is not included, so totals are below what Windows reports for a drive.

## Benchmark

```powershell
cargo run --release --bin scan -- C:\ [threads]
```

## Planned

- Read the NTFS file table directly for much faster scans
- WinDirStat-style view: folder tree, file types and treemap
- Live updates, filters, delete to Recycle Bin
