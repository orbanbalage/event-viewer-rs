# event-viewer-rs

A fast, non-blocking replacement for the Windows Event Viewer, written in Rust.

Goals:

- A drop-in for `eventvwr.msc` covering the same logs (Windows Logs plus Applications and Services Logs).
- The UI never freezes while logs load: all querying and formatting happens off the UI thread.
- Inspired by the architecture of the old, very fast NT/2000/XP `eventvwr.exe`.

Status: MVP in progress. See [docs/plan.md](docs/plan.md) and [docs/architecture.md](docs/architecture.md).

## Layout

- `crates/evcore`: the UI-independent engine (lazy paging, caches, worker threads) and the two readers:
  Modern (`Evt*` API, every log) and Classic (`ReadEventLogW`, classic logs only, optional).
- `crates/evapp`: the Win32 app (`event-viewer-rs.exe`).

## Building

Requires Windows 10 or later and a stable Rust toolchain.

```
cargo build --release
target\release\event-viewer-rs.exe
```

The Security log needs administrator rights: use **File > Restart as administrator**.

## Testing

```
cargo test --workspace
```

The engine tests use a fake backend and run anywhere. `crates/evcore/tests/windows_backends.rs` reads the real
System and Application logs and runs on Windows only.
