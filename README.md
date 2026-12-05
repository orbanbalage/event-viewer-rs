# event-viewer-rs

A fast, non-blocking replacement for the Windows Event Viewer, written in Rust.

Goals:

- A drop-in for `eventvwr.msc` covering the same logs (Windows Logs plus Applications and Services Logs).
- The UI never freezes while logs load: all querying and formatting happens off the UI thread.
- Inspired by the architecture of the old, very fast NT/2000/XP `eventvwr.exe`.

Status: planning. See [docs/plan.md](docs/plan.md).

## Building

Requires Windows 10 or later and a stable Rust toolchain.

```
cargo build --release
```
