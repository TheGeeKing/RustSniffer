# Roadmap

Ideas that go beyond SpaceSniffer, to do once its features are covered.

- **NTFS fast path:** read the Master File Table directly when running as administrator, and benchmark it against WizTree. Fall back to the folder scan elsewhere.
- **WinDirStat-style view:** sortable folder tree, file type list and cushion treemap with linked selection, switchable without a new scan.
- **Catch-up from the USN journal:** reopen a snapshot and apply only what changed since.
- **Delete to Recycle Bin** from the keyboard, with a confirmation that lists what the filter hides.
