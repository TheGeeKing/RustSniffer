# RustSniffer

A fast disk space visualizer for Windows, Linux and macOS, written in Rust. It shows folders as nested boxes sized by the space they use, like SpaceSniffer, or as a sortable tree next to a map of all files, like WinDirStat.

![Folders as nested boxes, with free space in the bottom right corner](docs/boxes.png)

![A sortable folder tree beside a map of all files, colored by file type](docs/tree-beside.png)

<details>
<summary>The other two tree layouts</summary>

![The tree and the list of file types above the map](docs/tree-classic.png)

![The tree in a sidebar with tabs for folders and file types](docs/tree-sidebar.png)

</details>

## Install

Download the file for your system from the [releases](../../releases) and unpack it.

- **Windows:** `windows-x64`. Nothing else needs to be installed.
- **Linux:** `linux-x64`. Needs glibc 2.39 or later (Ubuntu 24.04, Debian 13, Fedora 40) and a Vulkan or OpenGL driver.
- **macOS:** `macos-universal`, for Apple and Intel processors, from macOS 11 on. The app is not signed with an Apple certificate, so macOS blocks it at first. Allow it with `xattr -dr com.apple.quarantine RustSniffer.app`.

Or run it from source:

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
- Shows free space, always in the bottom right corner, and space that was not scanned or not accessible
- Several views at once, as tabs, side by side or in their own windows. Views on the same drive share one scan.
- Right-click any element for its Explorer context menu. On Linux and macOS, the menu can open it, show it in the file manager or move it to the trash.
- When run as administrator, scans whole NTFS drives through their file table, which takes far less processor time than going through all folders (Windows)
- Folders that need administrator rights can be added afterwards, without a new scan (Windows)
- Saves snapshots of a scan to open later, and opens lists written by `du -a`
- Text reports with editable templates and a preview
- Optional scan of NTFS alternate data streams (Windows)

## Mouse and keyboard

| Input | Action |
| --- | --- |
| Click | Select, and open one more level |
| Double-click | Zoom in. On the outer box: up one level |
| Right-click | Menu |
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

Separate parts with `;`. A leading `|` excludes. Matching any one of the names, types and tags is enough. All other parts must match too.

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

On Linux and macOS, put filters and lists of paths in quotes, since the shell uses `;`, `*` and `>` itself.

`rustsniffer help` lists all commands. Exports run once the scans are done.

## Settings

The toolbar can show icons with labels (default) or icons only, under **File > Settings > Look**. The same page has a shaded texture for the map of the tree view, which is off by default. The view and layout that new views start with are under **Geometry**.

Settings are stored as `RustSniffer/rustsniffer.toml` in `%APPDATA%` on Windows, `~/.config` on Linux and `~/Library/Application Support` on macOS. For a portable copy, put a `rustsniffer.toml` next to the program, which then uses that file instead.

## Updates

The downloads from the releases page keep themselves up to date. At each start, they ask GitHub for the latest version, and nothing else is sent. A newer one is downloaded in the background, checked against the signature of the release, and installed when you close the program. **Help > Updates** shows the progress and can restart the program right away.

Under **File > Settings > Behavior**, you can choose to be asked first, or turn the check off. It is also skipped for command lines with `autoclose`, and in programs built from source. If the program is in a folder that you cannot write to, it only tells you about new versions.

## How sizes are counted

- **On disk** is the allocated space, so compressed, sparse and cloud-only files count for what they really use. **Logical** is the file length.
- On NTFS, a file with several hard links counts once, under whichever link is read first. If that link is deleted while the scan is open, the others count as zero until the next scan.
- Junctions and symbolic links are listed but not followed. Neither are other drives mounted inside the scanned folder.
- On Linux and macOS, folders you have no right to read count as zero. Run the program as root to include them.
- On Windows, such folders count as zero until you choose **Read as administrator** in the status bar. This adds them to the open scan through a helper process, which Windows asks you to allow and which exits when it is done. A new scan keeps their last known sizes. Their alternate data streams are not listed, and changes inside them do not show up live.

## Live updates on Linux

On Linux, every folder has to be watched separately, up to a system limit. If the log says the limit was reached, raise `fs.inotify.max_user_watches` with `sysctl`.

## Differences from SpaceSniffer

- Snapshots have their own format (`.rsnif`). RustSniffer cannot open SpaceSniffer's `.sns` files, because that format is not documented.
- Live updates need a file system that reports changes, which some network drives do not.

See the [roadmap](ROADMAP.md) for what comes next.

## Benchmark

| | RustSniffer (boxes) | RustSniffer (tree) | WinDirStat 2.9.3 | SpaceSniffer 2.2.0.27 |
| --- | ---: | ---: | ---: | ---: |
| **193,000 files and folders** | | | | |
| Scan time | 0.67 s | **0.66 s** | 1.6 s | 6.1 s |
| Memory after the scan | 186 MB | 181 MB | **49 MB** | 170 MB |
| Peak memory | 208 MB | 185 MB | **55 MB** | 173 MB |
| **1.3 million files and folders** | | | | |
| Scan time | **2.5 s** | 2.6 s | 6.5 s | 46 s |
| Memory after the scan | 264 MB | 260 MB | **259 MB** | 679 MB |
| Peak memory | 294 MB | **285 MB** | 301 MB | 682 MB |
| **6.8 million files and folders** | | | | |
| Scan time | 21 s | **16 s** | 54 s | 472 s |
| Memory after the scan | 638 MB | **634 MB** | 1,233 MB | 3,106 MB |
| Peak memory | 728 MB | **722 MB** | 1,345 MB | 3,109 MB |

RustSniffer uses a lot of memory even for small scans because it draws on the graphics card with Vulkan. An empty window takes about 130 MB, nearly all of it for Vulkan and the graphics drivers, so expect a different number with another graphics card. Larger scans add little to that: between the two larger sets, each file or folder took about 70 more bytes, against about 190 in WinDirStat.

These are medians of three runs on Windows 10 with a Ryzen 7 5800X and SSDs. SpaceSniffer scanned the largest set only twice, in 472 and 761 s, and the table shows the faster run. The files were already in the disk cache, and other programs were running. Memory is private memory. No program had administrator rights.

### As administrator

With administrator rights, RustSniffer and WinDirStat can read the file table of an NTFS drive instead of its folders. SpaceSniffer cannot. For the same 1.3 million files and folders:

| | RustSniffer (boxes) | RustSniffer (tree) | WinDirStat 2.9.3 |
| --- | ---: | ---: | ---: |
| Time until done | 2.6 s | **2.2 s** | 3.2 s |
| Processor time | 2.4 s | **2.1 s** | 4.8 s |
| Memory after the scan | **244 MB** | 268 MB | 308 MB |
| Peak memory | **324 MB** | 332 MB | 508 MB |

Going through the folders of this drive takes RustSniffer 17 s of processor time. Many threads share that work, so the scan itself is about as fast as with the file table, at least while the folders are in the disk cache, as they were here. The file table is always read from the disk.

Windows can refuse access to the file table, even to an administrator. Both programs then go through the folders.

### Measure it yourself

With your own copies of the other programs:

```powershell
cargo build --release
pwsh scripts/compare.ps1 C:\Windows -WinDirStat path\WinDirStat.exe -SpaceSniffer path\SpaceSniffer.exe
```

To time only the scan, without a window:

```powershell
cargo run --release --bin scan -- C:\ [threads]
```

## Screenshots

```powershell
pwsh scripts/screenshots.ps1
```

This retakes the pictures above and saves them in `docs`. They show a made-up drive from `examples/mock.rs`.

## Releases

[release-please](https://github.com/googleapis/release-please) keeps a pull request open with the next version and its changelog, from the [Conventional Commits](https://www.conventionalcommits.org) on `main`. Merging it builds the program for all three systems and publishes the release. If a build fails, run the Release workflow by hand with the tag of the draft. Installed copies find their update by the names of the attached files, and only accept it if `SHA256SUMS` is signed with the key in the `UPDATE_KEY` secret. The release workflow explains how to set it up. Without that key, installed copies can no longer be updated, so keep a copy of it.

## Credits

Toolbar icons: [Phosphor Icons](https://phosphoricons.com) (MIT), through `egui-phosphor`.
