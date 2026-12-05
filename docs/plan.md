# Plan

1. **Research and write-up (no code).** Find the legacy NT/2000/XP `eventvwr.exe`, study why it was fast,
   profile where today's MMC Event Viewer blocks, and compare raw Win32 against WinUI 3.
2. **Architecture decision.** Choose the UI stack and design the data layer
   (`EvtQuery` on background threads, render only visible rows, lazy message formatting, cached publisher metadata).
3. **MVP.** Log tree, event list and detail pane covering every log the built-in viewer shows.
   The UI never freezes while loading. No export or custom views yet.
   Two interchangeable read backends behind one trait:
   - **Modern** (`Evt*` API): every log, the default.
   - **Classic** (`ReadEventLogW`, the API `els.dll` uses): only the classic logs it supports
     (Application, Security, System and other `Services\EventLog` logs). Used when enabled in settings and the log is supported;
     anything else falls back to Modern.
   - Plus an "Open in Classic Event Viewer" command when `els.dll` is present, which launches it in MMC
     (registering it needs admin and is done only on request). `els.dll` itself is never bundled.
4. **Benchmark and polish** against the built-in viewer on large logs. Profile Modern vs Classic backend vs
   the real `els.dll` in MMC (time to first row, scroll latency, memory) and decide whether to keep the Classic backend.
