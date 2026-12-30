<div align="center">

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/header-dark.svg">
  <img src="docs/images/header-light.svg" width="560" alt="event-viewer-rs">
</picture>

**The Windows Event Viewer, without the wait.**<br>
A native replacement for `eventvwr.msc`, written in Rust. The window never freezes while logs load.

[![CI](https://github.com/orbanbalage/event-viewer-rs/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/orbanbalage/event-viewer-rs/actions/workflows/ci.yml)
[![Latest release](https://img.shields.io/github/v/release/orbanbalage/event-viewer-rs)](https://github.com/orbanbalage/event-viewer-rs/releases/latest)
![Windows 10 and later](https://img.shields.io/badge/Windows-10%2B-0078D4)
![Built with Rust](https://img.shields.io/badge/built_with-Rust-D34516?logo=rust)
[![License: MIT](https://img.shields.io/badge/license-MIT-3f8ae6)](LICENSE)

<a href="https://buymeacoffee.com/orbanbalage"><img src="https://img.buymeacoffee.com/button-api/?text=Buy+me+a+coffee&amp;emoji=&amp;slug=orbanbalage&amp;button_colour=FFDD00&amp;font_colour=000000&amp;font_family=Cookie&amp;outline_colour=000000&amp;coffee_colour=ffffff" height="44" alt="Buy me a coffee"></a>

[Get it](#get-it) · [What it does](#what-it-does) · [Shortcuts](#shortcuts) · [How it stays fast](#how-it-stays-fast) · [Code layout](#layout)

</div>

<img src="docs/images/main-window.png" alt="The main window with the System log open: the tree of logs, the event list and the details of the selected warning">

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/speed-dark.svg">
  <img src="docs/images/speed-light.svg" width="800" alt="Launch to first events on a 300,000-event log: event-viewer-rs 0.06 s, built-in Event Viewer 5.4 s">
</picture>

[CI run of 24 December 2026](https://github.com/orbanbalage/event-viewer-rs/actions/runs/51669698343). event-viewer-rs times itself; the built-in viewer is polled from outside every 50 ms. Run it on your own PC with `scripts\compare-viewers.ps1`.

## Get it

**[Download event-viewer-rs.exe](https://github.com/orbanbalage/event-viewer-rs/releases/latest/download/event-viewer-rs.exe)** for 64-bit Windows 10 or later. It's a single file with nothing to install. Older versions are on the [releases page](https://github.com/orbanbalage/event-viewer-rs/releases).

The .exe isn't code-signed, so Windows may show "Windows protected your PC" the first time. Choose **More info**, then **Run anyway**.

<details>
<summary><b>Build it yourself</b></summary>
<br>

You need a stable Rust toolchain.

```
git clone https://github.com/orbanbalage/event-viewer-rs
cd event-viewer-rs
cargo build --release
target\release\event-viewer-rs.exe
```

</details>

The Security log needs administrator rights: use **File > Restart as administrator**.

## What it does

- **Every log you know.** Windows Logs plus Applications and Services Logs, in the same three-pane layout. Analytic and Debug logs are one menu item away.
- **Sort by any column.** Click a header, click again to reverse. Add, remove and drag columns.
- **Filter and find.** By date, level, event ID, source, task, keywords, user and computer, or with your own XPath.
- **See what went wrong.** Click **Event Viewer (Local)** to count the administrative events of the last hour, 24 hours and 7 days by level. Double-click one to open its log.
- **Your custom views.** Uses the built-in viewer's XML format, so existing views import. Administrative Events is built in.
- **Open and save.** Opens `.evtx`, `.evt` and `.etl`; saves `.evtx`, `.xml`, `.csv` and `.txt`.
- **Run something when it happens again.** Attach a program to an event. It becomes a normal task in Task Scheduler.
- **Manage logs.** Clear a log, or change its size, retention and enabled state (most logs need administrator rights).

<details>
<summary><b>How does it compare with the built-in viewer?</b></summary>
<br>

| | event-viewer-rs | Built-in Event Viewer |
|---|:---:|:---:|
| First events, 300,000-event log | 0.06 s | 5.4 s |
| Filter, find, sort, custom views | ✅ | ✅ |
| Open and save `.evtx` | ✅ | ✅ |
| Overview, tasks attached to events | ✅ | ✅ |
| Remote computers | ❌ | ✅ |
| Subscriptions | ❌ | ✅ |

</details>

## Shortcuts

| Key | Does |
|---|---|
| <kbd>Enter</kbd> or double-click | Open Event Properties (General, Friendly, XML) |
| <kbd>Ctrl</kbd>+<kbd>F</kbd>, then <kbd>F3</kbd> | Find, then find the next match |
| <kbd>Esc</kbd> | Stop a long search |
| <kbd>Ctrl</kbd>+<kbd>C</kbd> | Copy the event as text |
| <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>C</kbd> | Copy the event as XML |
| <kbd>F5</kbd> | Show new events (the status bar says when there are some) |

## How it stays fast

The Event Viewer in Windows NT, 2000 and XP was quick because it was lazy: it read only the rows on screen. This one does the same with today's event log API, and moves the reading onto background threads.

```mermaid
flowchart LR
    UI["Window<br>draws only visible rows"] -- "needs rows" --> R["Reader threads<br>one page at a time"]
    R -- "page ready" --> UI
    R --> L[("Windows<br>event log")]
    I["Background index<br>sort, filter, find"] --> L
    I -- "new view" --> UI
```

More in [docs/architecture.md](docs/architecture.md) and [docs/plan.md](docs/plan.md).

## Layout

- `crates/evcore`: the UI-independent engine (lazy paging, caches, worker threads) and the two readers:
  Modern (`Evt*` API, every log) and Classic (`ReadEventLogW`, classic logs only, optional).
- `crates/evapp`: the Win32 app (`event-viewer-rs.exe`).
- `crates/evapp/assets`: the app icon. `icon.svg` (40 px and up), `icon-32.svg` (32 px) and `icon-small.svg`
  (16 to 24 px) are the sources; `app.ico` is rendered from them by `scripts/make-icon.py` and compiled into the .exe through `app.rc`. The artwork is drawn from
  scratch in the style of the built-in Event Viewer icon (a spiral-bound log book with warning and error badges), not
  copied from Windows. The "rs" tag is Rust orange (#D34516) with the letters in Alfa Slab One (SIL Open Font
  License), converted to outlines.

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

## Support

If event-viewer-rs saves you time, you can [buy me a coffee](https://buymeacoffee.com/orbanbalage).
