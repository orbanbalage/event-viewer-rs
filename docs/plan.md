# Plan

1. **Research and write-up (no code).** Find the legacy NT/2000/XP `eventvwr.exe`, study why it was fast,
   profile where today's MMC Event Viewer blocks, and compare raw Win32 against WinUI 3.
2. **Architecture decision.** Choose the UI stack and design the data layer
   (`EvtQuery` on background threads, render only visible rows, lazy message formatting, cached publisher metadata).
3. **MVP.** Log tree, event list and detail pane covering every log the built-in viewer shows.
   The UI never freezes while loading. No export or custom views yet.
4. **Benchmark and polish** against the built-in viewer on large logs.
