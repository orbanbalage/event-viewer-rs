<img src="crates/evapp/assets/icon-256.png" width="96" align="right" alt="event-viewer-rs icon">

# event-viewer-rs

A fast, non-blocking replacement for the Windows Event Viewer, written in Rust.

Goals:

- A drop-in for `eventvwr.msc` covering the same logs (Windows Logs plus Applications and Services Logs).
- The UI never freezes while logs load: all querying and formatting happens off the UI thread.
- Inspired by the architecture of the old, very fast NT/2000/XP `eventvwr.exe`.

Status: MVP done; feature parity work (filter, find, sort, custom views, save) in review.

Using it:

- Click a log in the tree. Rows appear as soon as the first page is read; scrolling reads more in the background.
  An index of the whole log builds behind it (see the status bar), and sorting, filtering and finding use it.
- Click any column header to sort by it; click again to reverse. View > Add/Remove Columns picks columns, and
  headers can be dragged to reorder them.
- Action > Filter Current Log filters by date, level, event IDs, source, task, keywords, user and computer, or by
  XPath on the XML tab. Clear Filter undoes it.
- Ctrl+F finds text in the visible columns and descriptions; F3 finds the next match; Esc stops a long search.
- Enter or a double-click opens Event Properties (General / Friendly / XML, Copy, Previous/Next).
  Ctrl+C copies the event as text in the built-in viewer's layout, Ctrl+Shift+C as XML.
- File > Open Saved Log opens .evtx, .evt and .etl files; File > Save All/Filtered Events As writes .evtx, .xml,
  .csv or .txt.
- Custom Views: Administrative Events is built in; Action > Create Custom View saves views in the built-in viewer's
  XML format, and File > Import Custom View reads ones saved by it.
- Action > Clear Log and Log Properties (size, retention, enabled) need administrator rights for most logs.
- View > Show Analytic and Debug Logs lists those logs too; they read oldest first, as in the built-in viewer.
- When new events arrive, the status bar says so; press F5 to show them.
- Drag the gaps between the panes to resize them. The detail pane can show General, Friendly or XML.

More: See [docs/plan.md](docs/plan.md) and [docs/architecture.md](docs/architecture.md).

## Layout

- `crates/evcore`: the UI-independent engine (lazy paging, caches, worker threads) and the two readers:
  Modern (`Evt*` API, every log) and Classic (`ReadEventLogW`, classic logs only, optional).
- `crates/evapp`: the Win32 app (`event-viewer-rs.exe`).
- `crates/evapp/assets`: the app icon. `icon.svg` (40 px and up), `icon-32.svg` (32 px) and `icon-small.svg`
  (16 to 24 px) are the sources; `app.ico` is rendered from them by `scripts/make-icon.py` and compiled into the .exe through `app.rc`. The artwork is drawn from
  scratch in the style of the built-in Event Viewer icon (a spiral-bound log book with warning and error badges), not
  copied from Windows. The "rs" tag is Rust orange (#D34516) with the letters in Alfa Slab One (SIL Open Font
  License), converted to outlines.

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

### UI tests

```
.\scripts\sandbox-ui-test.ps1
```

This builds the app, boots a throwaway Windows Sandbox and runs `scripts/ui-walk.ps1` in it, so your own mouse and
desktop stay free. The walk opens every menu, dialog, tab and context menu, clicks every enabled control, and checks
what happened. It also looks for clipped text, overlapping controls, missing or duplicate access keys, menu items that
are never enabled, and controls that stay hidden. The report and screenshots land in `target\ui-walk`.

It needs Windows 11 Pro or Enterprise with Windows Sandbox turned on, and
[sandbox-mcp](https://github.com/shanselman/sandbox-mcp) in `%USERPROFILE%\tools\sandbox-mcp` (or pass `-Sbx`).
To rerun a few sections, use `-WalkArgs "-Only 'scenarios|tree'"`.
