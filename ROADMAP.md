# Roadmap

Ideas that go beyond SpaceSniffer, to do once its features are covered.

- **NTFS fast path:** read the Master File Table directly when running as administrator, and benchmark it against WizTree. Fall back to the folder scan elsewhere.
- **Catch-up from the USN journal:** reopen a snapshot and apply only what changed since.
- **Delete to Recycle Bin** from the keyboard, with a confirmation that lists what the filter hides.
