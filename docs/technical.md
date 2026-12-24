# Technical notes

Back to the [README](../README.md).

## How sizes are counted

- **On disk** is the allocated space, so compressed, sparse and cloud-only files count for what they really use. **Logical** is the file length.
- On NTFS, a file with several hard links counts once, under whichever link is read first. If that link is deleted while the scan is open, the others count as zero until the next scan.
- Junctions and symbolic links are listed but not followed. Neither are other drives mounted inside the scanned folder.
- On Linux and macOS, folders you have no right to read count as zero. Run the program as root to include them.
- On Windows, such folders count as zero until you choose **Read as administrator** in the status bar. This adds them to the open scan through a helper process, which Windows asks you to allow and which exits when it is done. A new scan keeps their last known sizes. Their alternate data streams are not listed, and changes inside them do not show up live.

## Live updates on Linux

On Linux, every folder has to be watched separately, up to a system limit. If the log says the limit was reached, raise `fs.inotify.max_user_watches` with `sysctl`.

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

This retakes the pictures in the README and saves them here in `docs`. They show a made-up drive from `examples/mock.rs`.

## Releases

[release-please](https://github.com/googleapis/release-please) keeps a pull request open with the next version and its changelog, from the [Conventional Commits](https://www.conventionalcommits.org) on `main`. Merging it builds the program for all three systems and publishes the release. If a build fails, run the Release workflow by hand with the tag of the draft. Installed copies find their update by the names of the attached files, and only accept it if `SHA256SUMS` is signed with the key in the `UPDATE_KEY` secret. The release workflow explains how to set it up. Without that key, installed copies can no longer be updated, so keep a copy of it.
