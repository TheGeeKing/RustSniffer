# RustSniffer

A fast disk space visualizer for Windows, written in Rust. Folders are nested boxes sized by the space they use, in the spirit of SpaceSniffer, or a sortable tree next to a map of all files, in the spirit of WinDirStat.

```powershell
cargo run --release                  # choose drives, folders or a snapshot
cargo run --release -- C:\Windows    # scan a folder right away
```

## Features

- Shows results while scanning, and follows changes on disk afterwards. Changed elements blink.
- Two ways to look at a scan, switched per view without scanning again:
  - **Boxes:** nested folders
  - **Tree:** sortable folders, file types and a map of all files, in three layouts (tree beside the map, tree above it, or a sidebar). Selecting in one place selects in the other, and clicking a file type makes its files stand out.
- Filters by name, folder, size, age, attributes, file type and color tag
- Free space, always in the bottom right corner, and space that was not scanned or not accessible
- Several views, as tabs, side by side or in windows of their own. Views on the same drive share one scan.
- The Explorer context menu on any element
- Folders that need administrator rights can be added afterwards, without a new scan
- Snapshots of a scan to open later, and lists written by `du -a`
- Text reports with editable templates and a preview
- Optional scan of NTFS alternate data streams

## Mouse and keyboard

| Input | Action |
| --- | --- |
| Click | Select, and open one more level |
| Double-click | Zoom in. On the outer box: up one level |
| Right-click | Explorer menu |
| Backspace, Shift+Backspace, mouse side buttons | Back and forward |
| Ctrl+Up, Ctrl+Home | Up one level, home |
| Ctrl + and - | More or less detail |
| 1 to 4 | Tag the element under the mouse red, yellow, green or blue. The same key again removes it. |
| 0 | Clear the tags in the zoomed folder |
| Ctrl+L | Switch between boxes and tree |
| Arrow keys, after a click in the tree | Move, open and close folders |
| Click a column title | Sort by it. Again: the other way around |
| Ctrl+T, Ctrl+F, Ctrl+U | File type colors, free space, unknown space |
| F5 | Scan again, or stop |
| Ctrl+N, Ctrl+Tab, Ctrl+W | New, next and close view |
| Ctrl+M | Move the view to its own window, or back to the tabs |
| Drag a tab | Reorder it, or drop it off the strip to give it its own window |

You can also drop folders and snapshots on the window.

## Filters

Separate parts with `;`. A leading `|` excludes. Names, types and tags are alternatives to each other, and all other parts must hold too.

| Filter | Shows |
| --- | --- |
| `*.jpg;*.gif` | Files with either name |
| `\|*.jpg` | Everything else |
| `\temp` | Files in folders with this name, at any depth |
| `>100mb`, `logical<1kb` | By size on disk or file length |
| `>1year`, `access<2weeks` | By age: modified (default), `creation` or `access` |
| `:red`, `:tag:red+green-blue` | By tag |
| `:attr:hidden+system` | By attribute |
| `:class:Video` | By file type, as defined in the settings |

## Command line

```powershell
rustsniffer scan "C:\;D:\" filter "*.jpg;>1mb"
rustsniffer scan C:\ export "Grouped by folder" C:\report.txt save C:\scan.rsnif autoclose
rustsniffer load C:\scan.rsnif
```

`rustsniffer help` lists all commands. Exports run once the scans are done.

## Settings

The toolbar can show icons with labels (default) or icons only, under **File > Settings > Look**. The same page has a shaded texture for the map of the tree view, which is off by default. The view and layout that new views start with are under **Geometry**.

Stored in `%APPDATA%\RustSniffer\rustsniffer.toml`. For a portable copy, put a `rustsniffer.toml` next to the program and it is used instead.

## How sizes are counted

- **On disk** is the allocated space, so compressed, sparse and cloud-only files count for what they really use. **Logical** is the file length.
- On NTFS, a file with several hard links counts once, under whichever link is read first. If that link is deleted while the scan is open, the others count as zero until the next scan.
- Junctions and symbolic links are listed but not followed.
- Folders you have no right to read count as zero until you choose **Read as administrator** in the status bar. This adds them to the open scan through a helper process, which Windows asks you to allow and which exits when it is done. A new scan keeps their last known sizes. Their alternate data streams are not listed, and changes inside them do not show up live.

## Differences from SpaceSniffer

- Snapshots use a format of their own (`.rsnif`). SpaceSniffer's `.sns` files cannot be opened, as the format is not documented.
- Live updates need a file system that reports changes, which some network drives do not.

See the [roadmap](ROADMAP.md) for what comes next.

## Benchmark

```powershell
cargo run --release --bin scan -- C:\ [threads]
```

## Screenshots

```powershell
pwsh scripts/screenshots.ps1
```

Takes pictures of every layout into `docs`. They show a made-up drive from `examples/mock.rs`, never real files.

## Credits

Toolbar icons: [Phosphor Icons](https://phosphoricons.com) (MIT), through `egui-phosphor`.
