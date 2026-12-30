# Architecture

Status: proposal for review (plan step 2). Decided so far: raw Win32 through the `windows` crate.

## Goal in one sentence

Any log opens and shows its first screen of events almost instantly, whatever its size, and the window never
freezes, because we only read and format the events that are on screen, and we never do that work on the UI thread.

## What we take from the legacy viewer

Static analysis of the Windows 2000/XP "Classic Event Viewer" (`els.dll`, still shipped with Windows 11) showed
it is fast because it is **lazy**, not because it loads in the background:

| Legacy behaviour | Our equivalent |
| --- | --- |
| MMC owner-data (virtual) list sized from `GetNumberOfEventLogRecords` | Win32 ListView with `LVS_OWNERDATA`, sized from `EvtGetLogInfo(EvtLogNumberOfLogRecords)` |
| Reads a 64 KB block of records around the requested row with `ReadEventLogW(EVENTLOG_SEEK_READ)` | Reads a page of events around the requested row with `EvtSeek` + `EvtNext` |
| Ring cache of decoded rows | LRU page cache of decoded rows |
| Message DLLs loaded once as data files and cached by path | Per-provider metadata and formatted-string caches |
| All of the above on the UI thread | All of the above on worker threads; the UI thread only reads caches |

This describes behaviour only. No disassembly or decompiled code is used or stored in this repository, and no
Microsoft binary is ever committed.

## Crates

```
event-viewer-rs/            Cargo workspace
├── crates/evcore/          UI-independent engine: backends, caches, workers, data model
└── crates/evapp/           The Win32 app: windows, controls, message loop
```

`evcore` has no UI code and is unit-tested with a fake backend on any OS. Only the backends touch Windows APIs,
behind `cfg(windows)`. This keeps a future WinUI front end possible without touching the engine.

## Threads

```
UI thread (evapp)                 evcore workers
─────────────────                 ──────────────
message loop                      reader pool (2 threads)
LVN_GETDISPINFO ── cache hit ──▶  page requests: EvtSeek + EvtNext + EvtRender
   │ miss: draw placeholder,      formatter pool (N = cores - 1, max 4)
   │ enqueue page request ─────▶  EvtFormatMessage for visible rows only
LVN_ODCACHEHINT ─ prefetch ───▶   enumerator (1 thread): log tree, live subscriptions
WM_APP_* ◀──── PostMessage ─────  "page ready", "messages ready", "count changed"
```

Rules:

1. The UI thread never calls an `Evt*`, `ReadEventLog*`, registry or `LoadLibrary*` function.
2. A cache miss shows a placeholder row (dimmed, "Loading…") and returns at once. When the page arrives the worker
   posts `WM_APP_PAGE_READY` and the UI redraws only that index range.
3. Every request carries a **generation number**. Switching logs or changing a filter bumps the generation; workers
   drop stale work and the UI ignores stale replies. Nothing waits on cancellation.
4. Requests are prioritised: visible rows first, then the `LVN_ODCACHEHINT` range, then read-ahead in the scroll
   direction.

## Data model

```rust
pub trait Backend: Send + Sync {
    fn open(&self, log: &LogId) -> Result<OpenLog>;          // cheap: count + oldest record
    fn read_page(&self, log: &OpenLog, first: u64, len: u32) -> Result<Vec<RowData>>;
    fn format(&self, log: &OpenLog, row: &RowData, what: FormatWhat) -> Result<String>;
    fn details_xml(&self, log: &OpenLog, row: &RowData) -> Result<String>;
    fn subscribe(&self, log: &OpenLog, on_change: Box<dyn Fn(u64) + Send>) -> Result<Subscription>;
}
```

`RowData` holds only the cheap columns, extracted with `EvtRender` and a system-properties render context:
record ID, time created, level, event ID, provider, task ID, opcode, keywords, computer, user SID.
The **Task Category** and **General** text need publisher metadata and are filled in later by the formatter pool.

Rows are addressed by **position** in the result set (0 = newest by default, matching the built-in viewer).

## Background index, views, filter, find and save

Rows are first served from 256-row pages (the lazy design above), so first rows never wait. 150 ms after the first
page, an index of the whole log starts on background threads: one 64-byte `Entry` per event (time, record ID,
level, event ID, keywords, process/thread, and interned string IDs for source, computer, user, channel), about
19 MB for 300k events, capped at 5 million. Logs with 50k+ events are read by two readers in parallel, each
aligned on the record ID of the first row the pager showed, and the parts are merged in order.

Everything that needs the whole log runs on the index, off the UI thread:

- **Views.** The list shows a view: identity (log order), reversed, or an explicit `Vec<u32>` of positions.
  Sorting by any column and filtering build a new view in the background, and the list switches when it's ready.
  Columns that need publisher metadata (task category, opcode, keywords, user name) are resolved by formatting one
  representative event per distinct value, not every event.
- **Filter.** The Filter dialog compiles to a matcher on index entries, so it needs no second query. XPath / XML
  filters run as an `EvtQuery` and map the matching record IDs back to rows. Filters set before the index is ready
  wait for it.
- **Find** walks the current view and formats only rows whose cheap columns don't already match; it can be cancelled.
- **Save** uses `EvtExportLog` for .evtx (with the filter's query list) and writes .xml/.csv/.txt from the view.
- **Streamed logs** (Analytic/Debug channels and .etl files can only be read forwards) and **custom views**
  (queries over several logs) are served from the index as it grows, with rows re-found by record ID.

Custom views use the built-in viewer's `<ViewerConfig>` XML, so views can be shared between the two viewers.

## Backends

### Modern (default): Windows Event Log API (`wevtapi.dll`)

- **Open:** `EvtOpenLog` + `EvtGetLogInfo` for the count and oldest record number, then
  `EvtQuery(channel, "*", EvtQueryChannelPath | EvtQueryReverseDirection)`.
- **Page:** `EvtSeek(EvtSeekRelativeToFirst, position)` then `EvtNext` in one batch of 256 events, then `EvtRender`
  with values. Seeking is supported for Admin and Operational channels and `.evtx` files.
- **Analytic and Debug channels** (hidden by default, as in the built-in viewer) do not support seeking or a record
  count. For those the backend streams forward and the list grows as pages arrive.
- **Formatting:** `EvtFormatMessage` with cached publisher metadata handles (up to 256 providers). Task, opcode
  and level names are cached by `(provider, id)` after the first lookup. On Windows 11 24H2/25H2, reusing a metadata
  handle returns wrong Security task names
  ([details](https://eventlogxp.com/blog/?p=602)), so task names are resolved with a freshly opened handle once per
  `(provider, task)` and then served from our own cache.
- **Unknown providers** are remembered as unknown, so we don't retry the expensive failed lookup on every row.

### Classic (optional, off by default): Event Logging API (`advapi32.dll`)

Requested to compare against the legacy design. It uses the same public API `els.dll` uses, not `els.dll` itself.

- **Scope:** only logs registered under `HKLM\SYSTEM\CurrentControlSet\Services\EventLog` (Application, Security,
  System and other classic logs). Any other log uses the Modern backend.
- **Open:** `OpenEventLogW`, `GetNumberOfEventLogRecords`, `GetOldestEventLogRecord`.
- **Page:** `ReadEventLogW(EVENTLOG_SEEK_READ | EVENTLOG_BACKWARDS_READ)` into a 64 KB buffer, then walk the
  `EVENTLOGRECORD`s.
- **Formatting:** source's `EventMessageFile` from the registry, loaded once with
  `LoadLibraryExW(LOAD_LIBRARY_AS_DATAFILE)` and cached, then `FormatMessageW` with the insertion strings and
  `ParameterMessageFile` substitution for `%%n`. Manifest-only providers have no message DLL; for those rows the
  General text says so, as the legacy viewer did.
- **Live updates:** `NotifyChangeEventLog`.
- **Open question for profiling:** on modern Windows the Event Log service translates `.evtx` into the classic format
  for this API, so it may not be faster. Step 4 measures it.

### "Open in Classic Event Viewer"

Shown in the Action menu when `%SystemRoot%\System32\els.dll` exists. If the snap-in is registered (found under
`HKLM\Software\Microsoft\MMC\SnapIns`), we write a minimal `.msc` console file to a temp folder and start `mmc.exe`
with it. If it is not registered, the command explains that registering it needs `regsvr32 els.dll` as admin, and
offers to run that elevated only when the user clicks.

### Handles and threads

Microsoft doesn't document `Evt*` handles as safe to use from two threads at once, so our `Handle` type is `Send` but
not `Sync`, and the compiler rejects sharing one. Query cursors sit behind a `Mutex`. Render contexts and publisher
metadata come from a `HandlePool`: each use takes a handle out and puts it back, and opens another if all are taken, so
the formatter threads never share a handle and never wait for each other.

## UI (evapp)

Matches the built-in viewer's three-pane layout so it works as a drop-in:

- **Left:** TreeView of logs. "Windows Logs" (Application, Security, Setup, System, Forwarded Events) and
  "Applications and Services Logs" built from `EvtOpenChannelEnum` + `EvtOpenChannelConfig`, nested by splitting
  channel names on `-` and `/` like the built-in viewer. Enumeration runs on the enumerator thread and the tree fills
  in as it goes. Disabled channels are shown dimmed.
- **Centre top:** owner-data ListView with Level, Date and Time, Source, Event ID, Task Category. Column sort on
  anything other than date needs a full scan, so it runs in the background with progress in the status bar, and the
  list switches over when the sorted index is ready.
- **Centre bottom:** detail pane with General (formatted message) and Details (XML from `EvtRender(EvtRenderEventXml)`)
  for the selected row, loaded on the formatter pool.
- **Status bar:** event count, load progress, current backend.
- Per-monitor DPI awareness v2 and a manifest for common controls v6. Dark mode is out of MVP scope.
- **Security log** needs admin. If access is denied, the list shows a one-line explanation and a "Restart as
  administrator" button. The app manifest stays `asInvoker`.

## Performance targets (checked in step 4)

| Measure | Target |
| --- | --- |
| Launch to window shown | < 150 ms |
| Click a log to first screen of rows (any size) | < 100 ms |
| Longest UI thread stall while scrolling | < 16 ms |
| Memory with a 1 million event log open | < 150 MB |

## Testing

- `evcore` unit tests with a fake backend (cache, generations, prioritisation), on any OS.
- Windows integration tests in CI on `windows-latest`: write known events with a test provider or open exported
  `.evtx` fixtures, then check paging, seeking and formatting.
- A benchmark binary that opens a log through each backend and records time to first page and per-page latency.

## Out of scope

Remote computers, attaching tasks to events, the overview/summary page, subscriptions, dark mode.

## Unsafe code

All `unsafe` is Windows API FFI in `evcore` (`modern`, `classic`, `account`, `wide`) and `evapp` (`app`, `timefmt`);
the engine, model and fake backend are safe Rust. The workspace lints (`Cargo.toml`) require a `// SAFETY:` comment on
every `unsafe` block and impl (`clippy::undocumented_unsafe_blocks`, enforced by CI's `-D warnings`), a `# Safety`
section on `unsafe fn`s, and an explicit `unsafe {}` inside them (`unsafe_op_in_unsafe_fn`). A function that
dereferences a pointer it was given (`sid_to_string`, `var_string`, `on_notify`, ...) is an `unsafe fn` and its caller
states why the pointer is valid.

Formal verification with google/anneal was considered (December 2026) and doesn't fit yet: its alpha runs only on
x86-64 Linux, refuses calls to external APIs and `unsafe fn`s, and refuses `slice::from_raw_parts`, while every unsafe
site here is Windows-only FFI.

### Checks for known unsafe-code bug patterns

Microsoft's Forge lab write-up on memory-safety bugs it found in Rust's standard library (November 2026) groups them
into three kinds of misplaced trust. How each applies here:

- **Trusting code not to panic.** Unsafe code must not leave a broken invariant while it calls something that can
  panic. None of our unsafe blocks do: each one either completes its Win32 call or returns, and the only cleanup is
  `LocalFree`/`EvtClose`, which a panic would skip (a leak, not UB). The only callback Windows calls into is
  `wndproc`, which catches panics so they never unwind into user32.
- **Trusting what other code returns.** Lengths and counts from Windows, or from log files, are validated before they
  size a raw read: `EvtRender`'s value count is checked against the render buffer before `from_raw_parts`, and a
  classic record's SID is checked to hold every sub-authority it declares (`sid_bytes`, with tests) before
  `ConvertSidToStringSidW` reads it. Other returned lengths only index Rust slices, which are bounds-checked.
- **Trusting process-wide state.** No code changes the environment (`env::set_var` is `unsafe` in edition 2024, so the
  `undocumented_unsafe_blocks` lint would flag it). `process::exit` is called only on the UI thread after the message
  loop ends; on Windows it is `ExitProcess`, which doesn't have the Unix `exit`/thread-local issue the write-up found.

The pointer-cast lints (`ptr_as_ptr`, `ptr_cast_constness`, `as_ptr_cast_mut`, `ref_as_ptr`, `cast_ptr_alignment`)
make every raw-pointer cast say what it changes, so a cast that silently changes type, constness or alignment stands
out in review.
