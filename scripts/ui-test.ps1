<#
.SYNOPSIS
  Drives event-viewer-rs like a person would and checks the visible results.
.DESCRIPTION
  Run in Windows PowerShell 5.1 from the repository root, after `cargo build --release`. Writing the test event
  needs administrator rights. Checks:
    1. rows appear;
    2. the Date and Time header shows a sort arrow, and clicking it reverses the order;
    3. dragging the gap between the tree and the list moves the list;
    4. dragging the gap between the list and the detail pane moves the detail pane;
    5. a new event in the open log shows "new event" in the status bar within 15 s.
    6. clicking Event ID sorts by it (from the background index);
    7. Filter Current Log by one event ID shows only that ID;
    8. Find selects a matching event;
    9. Event Properties shows the event;
    10. Copy puts the event's details on the clipboard;
    11. Clear Filter shows every event again;
    12. the top item of the tree shows event counts by level, and an event there opens its log, filtered;
    13. a change of display scaling to 150% and back resizes the window, columns, rows and splitter gap.
  Reads the controls with plain Win32 messages (UI Automation sees them only as panes), moves the real mouse,
  and saves a screenshot after each step to -OutDir. Exits 1 if any check fails.
#>
param(
    [string]$Log = 'Application',
    [string]$OutDir = (Join-Path $env:TEMP 'event-viewer-rs-ui-test')
)

$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Drawing
Add-Type @'
using System;
using System.Text;
using System.Runtime.InteropServices;

public static class W {
    [StructLayout(LayoutKind.Sequential)] public struct RECT { public int Left, Top, Right, Bottom; }
    [DllImport("user32.dll")] public static extern bool SetCursorPos(int x, int y);
    [DllImport("user32.dll")] public static extern void mouse_event(uint flags, int dx, int dy, uint data, UIntPtr extra);
    [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr h);
    [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr h, out RECT r);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)]
    public static extern IntPtr FindWindowEx(IntPtr parent, IntPtr after, string cls, string title);
    [DllImport("user32.dll")] public static extern IntPtr SendMessage(IntPtr h, uint msg, IntPtr w, IntPtr l);
    [DllImport("user32.dll")] public static extern bool PostMessage(IntPtr h, uint msg, IntPtr w, IntPtr l);
    [DllImport("user32.dll")] public static extern IntPtr GetDlgItem(IntPtr dlg, int id);
    [DllImport("user32.dll", CharSet = CharSet.Unicode, EntryPoint = "SendMessageW")]
    static extern IntPtr SendText(IntPtr h, uint msg, IntPtr w, string l);
    [DllImport("user32.dll", CharSet = CharSet.Unicode, EntryPoint = "SendMessageW")]
    static extern IntPtr GetTextMsg(IntPtr h, uint msg, IntPtr w, StringBuilder l);
    // WM_SETTEXT / WM_GETTEXT are marshalled across processes by Windows.
    public static void SetText(IntPtr h, string s) { SendText(h, 0x000C, IntPtr.Zero, s); }
    public static string GetText(IntPtr h) { var b = new StringBuilder(65536); GetTextMsg(h, 0x000D, (IntPtr)b.Capacity, b); return b.ToString(); }
    public static void Command(IntPtr h, int id) { PostMessage(h, 0x0111, (IntPtr)id, IntPtr.Zero); }
    [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
    [DllImport("kernel32.dll")] static extern IntPtr OpenProcess(uint access, bool inherit, uint pid);
    [DllImport("kernel32.dll")] static extern bool CloseHandle(IntPtr h);
    [DllImport("kernel32.dll")] static extern IntPtr VirtualAllocEx(IntPtr p, IntPtr a, UIntPtr size, uint type, uint protect);
    [DllImport("kernel32.dll")] static extern bool VirtualFreeEx(IntPtr p, IntPtr a, UIntPtr size, uint type);
    [DllImport("kernel32.dll")] static extern bool WriteProcessMemory(IntPtr p, IntPtr a, byte[] b, UIntPtr n, out UIntPtr w);
    [DllImport("kernel32.dll")] static extern bool ReadProcessMemory(IntPtr p, IntPtr a, byte[] b, UIntPtr n, out UIntPtr r);
    public const uint DOWN = 0x0002, UP = 0x0004;

    // Sends a message whose lParam points to `input` (copied into the target process) and returns `outLen` bytes
    // read back from the same buffer.
    public static byte[] Remote(IntPtr hwnd, uint msg, IntPtr wparam, byte[] input, int outLen) {
        uint pid; GetWindowThreadProcessId(hwnd, out pid);
        IntPtr proc = OpenProcess(0x0008 | 0x0010 | 0x0020 | 0x0400, false, pid);
        int size = Math.Max(input.Length, outLen);
        IntPtr mem = VirtualAllocEx(proc, IntPtr.Zero, (UIntPtr)size, 0x3000, 0x04);
        try {
            UIntPtr n;
            // Pointers inside the input are relative to the buffer start; callers mark them with FixUp.
            foreach (int off in fixups) {
                long rel = BitConverter.ToInt64(input, off);
                Array.Copy(BitConverter.GetBytes(mem.ToInt64() + rel), 0, input, off, 8);
            }
            WriteProcessMemory(proc, mem, input, (UIntPtr)input.Length, out n);
            SendMessage(hwnd, msg, wparam, mem);
            byte[] output = new byte[outLen];
            ReadProcessMemory(proc, mem, output, (UIntPtr)outLen, out n);
            return output;
        } finally {
            fixups.Clear();
            VirtualFreeEx(proc, mem, UIntPtr.Zero, 0x8000);
            CloseHandle(proc);
        }
    }
    static System.Collections.Generic.List<int> fixups = new System.Collections.Generic.List<int>();

    static string Utf16(byte[] b, int offset) {
        string s = Encoding.Unicode.GetString(b, offset, b.Length - offset);
        int z = s.IndexOf('\0');
        return z >= 0 ? s.Substring(0, z) : s;
    }

    // LVM_GETITEMTEXTW with a 64-bit LVITEMW (88 bytes) followed by a text buffer at offset 128.
    public static string ItemText(IntPtr list, int item, int sub) {
        byte[] b = new byte[128 + 1024];
        Array.Copy(BitConverter.GetBytes(sub), 0, b, 8, 4);
        Array.Copy(BitConverter.GetBytes(128L), 0, b, 24, 8); fixups.Add(24);
        Array.Copy(BitConverter.GetBytes(511), 0, b, 32, 4);
        return Utf16(Remote(list, 0x1073, (IntPtr)item, b, b.Length), 128);
    }

    // WM_DPICHANGED with the RECT Windows suggests for the window. Windows copies the RECT to the other process
    // itself, as this is a system message.
    [DllImport("user32.dll", EntryPoint = "SendMessageW")]
    static extern IntPtr SendRect(IntPtr h, uint msg, IntPtr w, ref RECT r);
    [DllImport("user32.dll")] public static extern bool MoveWindow(IntPtr h, int x, int y, int w, int ht, bool paint);
    public static void DpiChanged(IntPtr hwnd, int dpi, RECT r) { SendRect(hwnd, 0x02E0, (IntPtr)(dpi | (dpi << 16)), ref r); }

    // LVM_GETITEMRECT (whole row), in list client coordinates.
    public static RECT RowRect(IntPtr list, int row) {
        byte[] b = Remote(list, 0x100E, (IntPtr)row, new byte[16], 16);
        RECT r; r.Left = BitConverter.ToInt32(b, 0); r.Top = BitConverter.ToInt32(b, 4);
        r.Right = BitConverter.ToInt32(b, 8); r.Bottom = BitConverter.ToInt32(b, 12);
        return r;
    }

    // SB_GETTEXTW for one status bar part.
    public static string StatusPart(IntPtr sb, int part) {
        return Utf16(Remote(sb, 0x040D, (IntPtr)part, new byte[2048], 2048), 0);
    }

    // HDM_GETITEMRECT, in header client coordinates.
    public static RECT HeaderItemRect(IntPtr header, int index) {
        byte[] b = Remote(header, 0x1207, (IntPtr)index, new byte[16], 16);
        RECT r; r.Left = BitConverter.ToInt32(b, 0); r.Top = BitConverter.ToInt32(b, 4);
        r.Right = BitConverter.ToInt32(b, 8); r.Bottom = BitConverter.ToInt32(b, 12);
        return r;
    }

    // HDM_GETITEMW with mask HDI_FORMAT; returns fmt (offset 28 in the 64-bit HDITEMW).
    public static int HeaderFormat(IntPtr header, int index) {
        byte[] b = new byte[72];
        Array.Copy(BitConverter.GetBytes(0x0004), 0, b, 0, 4);
        return BitConverter.ToInt32(Remote(header, 0x120B, (IntPtr)index, b, 72), 28);
    }
}
'@

New-Item -ItemType Directory -Force -Path $OutDir | Out-Null
$failures = @()

function Check($name, $ok, $detail) {
    if ($ok) { Write-Host "PASS  $name  $detail" } else { Write-Host "FAIL  $name  $detail"; $script:failures += $name }
}

function Rect($h) { $r = New-Object W+RECT; [W]::GetWindowRect($h, [ref]$r) | Out-Null; return $r }

function Shot($name) {
    $r = Rect $script:main
    $bmp = New-Object System.Drawing.Bitmap ($r.Right - $r.Left), ($r.Bottom - $r.Top)
    $g = [System.Drawing.Graphics]::FromImage($bmp)
    $g.CopyFromScreen($r.Left, $r.Top, 0, 0, $bmp.Size)
    $bmp.Save((Join-Path $OutDir "$name.png"), [System.Drawing.Imaging.ImageFormat]::Png)
    $g.Dispose(); $bmp.Dispose()
}

function Row0 { return ((0..3) | ForEach-Object { [W]::ItemText($script:list, 0, $_) }) -join ' | ' }
function Status { return ((0..2) | ForEach-Object { [W]::StatusPart($script:status, $_) }) -join ' | ' }

function Drag($x, $y, $dx, $dy) {
    [W]::SetCursorPos([int]$x, [int]$y) | Out-Null; Start-Sleep -Milliseconds 150
    [W]::mouse_event([W]::DOWN, 0, 0, 0, [UIntPtr]::Zero); Start-Sleep -Milliseconds 150
    for ($i = 1; $i -le 10; $i++) {
        [W]::SetCursorPos([int]($x + $dx * $i / 10), [int]($y + $dy * $i / 10)) | Out-Null
        Start-Sleep -Milliseconds 30
    }
    [W]::mouse_event([W]::UP, 0, 0, 0, [UIntPtr]::Zero); Start-Sleep -Milliseconds 300
}

function Click($x, $y) {
    [W]::SetCursorPos([int]$x, [int]$y) | Out-Null; Start-Sleep -Milliseconds 100
    [W]::mouse_event([W]::DOWN, 0, 0, 0, [UIntPtr]::Zero)
    [W]::mouse_event([W]::UP, 0, 0, 0, [UIntPtr]::Zero); Start-Sleep -Milliseconds 700
}

$exe = Join-Path $PSScriptRoot '..\target\release\event-viewer-rs.exe'
$p = Start-Process -FilePath $exe -ArgumentList '--log', $Log -PassThru
try {
    $sw = [System.Diagnostics.Stopwatch]::StartNew()
    $script:main = [IntPtr]::Zero
    while ($script:main -eq [IntPtr]::Zero -and $sw.Elapsed.TotalSeconds -lt 20) {
        Start-Sleep -Milliseconds 200
        $script:main = [W]::FindWindowEx([IntPtr]::Zero, [IntPtr]::Zero, 'EventViewerRsMain', [NullString]::Value)
    }
    if ($script:main -eq [IntPtr]::Zero) { throw 'main window did not appear' }
    [W]::SetForegroundWindow($script:main) | Out-Null
    $script:tree = [W]::FindWindowEx($script:main, [IntPtr]::Zero, 'SysTreeView32', [NullString]::Value)
    $script:list = [W]::FindWindowEx($script:main, [IntPtr]::Zero, 'SysListView32', [NullString]::Value)
    $script:edit = [W]::FindWindowEx($script:main, [IntPtr]::Zero, 'Edit', [NullString]::Value)
    $script:status = [W]::FindWindowEx($script:main, [IntPtr]::Zero, 'msctls_statusbar32', [NullString]::Value)
    $header = [W]::SendMessage($script:list, 0x101F, [IntPtr]::Zero, [IntPtr]::Zero)   # LVM_GETHEADER

    # 1. Rows appear.
    $before = ''
    while ($sw.Elapsed.TotalSeconds -lt 30) {
        $before = Row0
        if ($before -match '\d' -and $before -notmatch 'Loading') { break }
        Start-Sleep -Milliseconds 200
    }
    Start-Sleep -Milliseconds 500
    $before = Row0
    Check 'rows appear' ($before -match '\d' -and $before -notmatch 'Loading') "row 0: $before; status: $(Status)"
    Shot '1-opened'

    # 2. Sort by date.
    $fmt = [W]::HeaderFormat($header, 1)
    Check 'Date and Time shows a sort arrow' (($fmt -band 0x0600) -ne 0) ('fmt=0x{0:X}' -f $fmt)
    $hr = [W]::HeaderItemRect($header, 1)
    $hw = Rect $header
    $cx = $hw.Left + ($hr.Left + $hr.Right) / 2; $cy = $hw.Top + ($hr.Top + $hr.Bottom) / 2
    Click $cx $cy
    $after = Row0
    Check 'clicking Date and Time reverses the order' ($after -ne $before) "row 0 now: $after; status: $(Status)"
    Shot '2-oldest-first'
    Click $cx $cy
    $back = Row0
    Check 'clicking again restores newest first' ($back -eq $before) "row 0 now: $back"

    # 3. Vertical splitter.
    $tr = Rect $script:tree; $lr = Rect $script:list
    Drag (($tr.Right + $lr.Left) / 2) ($lr.Top + 100) 120 0
    $lr2 = Rect $script:list
    Check 'vertical splitter moves the list' ([math]::Abs($lr2.Left - $lr.Left) -gt 60) "list left $($lr.Left) -> $($lr2.Left) (gap $($tr.Right)..$($lr.Left))"
    Shot '3-tree-wider'

    # 4. Horizontal splitter.
    $er = Rect $script:edit
    Drag ($lr2.Left + 200) (($lr2.Bottom + $er.Top) / 2) 0 (-120)
    $er2 = Rect $script:edit
    Check 'horizontal splitter moves the detail pane' ([math]::Abs($er2.Top - $er.Top) -gt 60) "detail top $($er.Top) -> $($er2.Top) (gap $($lr2.Bottom)..$($er.Top))"
    Shot '4-list-shorter'

    # 5. New-event notice.
    & eventcreate.exe /l $Log /t information /so EvUiTest /id 1 /d "ui-test event" | Out-Null
    $s = ''
    $t = [System.Diagnostics.Stopwatch]::StartNew()
    while ($t.Elapsed.TotalSeconds -lt 15 -and $s -notmatch 'new event') { Start-Sleep -Milliseconds 500; $s = Status }
    Check 'status bar reports the new event' ($s -match 'new event') "status: $s (after $([int]$t.Elapsed.TotalSeconds) s)"
    Shot '5-new-event'

    # 6. Sort by Event ID. Needs the index, so allow time for it.
    $hr = [W]::HeaderItemRect($header, 3)
    $hw = Rect $header
    Click ($hw.Left + ($hr.Left + $hr.Right) / 2) ($hw.Top + ($hr.Top + $hr.Bottom) / 2)
    $ids = @(); $sorted = $false
    $t = [System.Diagnostics.Stopwatch]::StartNew()
    while ($t.Elapsed.TotalSeconds -lt 90) {
        $text = (0..19) | ForEach-Object { [W]::ItemText($script:list, $_, 3) }
        $ok = ($text | Where-Object { $_ -notmatch '^\d+$' }).Count -eq 0
        if ($ok -and (Status) -notmatch 'Waiting') {
            $ids = $text | ForEach-Object { [int]$_ }
            $sorted = $true
            for ($i = 1; $i -lt $ids.Count; $i++) { if ($ids[$i] -lt $ids[$i - 1]) { $sorted = $false } }
            if ($sorted) { break }
        }
        Start-Sleep -Milliseconds 500
    }
    Check 'clicking Event ID sorts by it' $sorted "first ids: $($ids -join ',') after $([int]$t.Elapsed.TotalSeconds) s; status: $(Status)"
    Shot '6-sorted-by-id'

    function WaitDialog($title) {
        $w = [System.Diagnostics.Stopwatch]::StartNew()
        while ($w.Elapsed.TotalSeconds -lt 10) {
            $d = [W]::FindWindowEx([IntPtr]::Zero, [IntPtr]::Zero, '#32770', $title)
            if ($d -ne [IntPtr]::Zero) { Start-Sleep -Milliseconds 300; return $d }
            Start-Sleep -Milliseconds 100
        }
        throw "dialog '$title' did not appear"
    }
    function Press($dlg, $id) { [W]::SendMessage([W]::GetDlgItem($dlg, $id), 0x00F5, [IntPtr]::Zero, [IntPtr]::Zero) | Out-Null }

    # 7. Filter by the first event ID.
    $id = if ($ids.Count) { $ids[0] } else { 0 }
    [W]::Command($script:main, 1020)
    $dlg = WaitDialog 'Filter Current Log'
    # The <All Event IDs> / <All Users> hints are grey cue banners, not text you have to delete.
    $hints = @(121, 124, 125) | ForEach-Object { [W]::GetText([W]::GetDlgItem($dlg, $_)) }
    Check 'filter boxes start empty (hints are cue banners)' (-not ($hints -join '')) "texts: $($hints -join ' | ')"
    [W]::SetText([W]::GetDlgItem($dlg, 121), "$id")
    Shot '7a-filter-dialog'
    Press $dlg 1
    $rowsOk = $false; $t = [System.Diagnostics.Stopwatch]::StartNew()
    while ($t.Elapsed.TotalSeconds -lt 30) {
        $count = [int][W]::SendMessage($script:list, 0x1004, [IntPtr]::Zero, [IntPtr]::Zero)   # LVM_GETITEMCOUNT
        $shown = (0..([math]::Min($count, 20) - 1)) | ForEach-Object { [W]::ItemText($script:list, $_, 3) }
        if ((Status) -match 'Filtered' -and $count -gt 0 -and ($shown | Where-Object { $_ -ne "$id" }).Count -eq 0) { $rowsOk = $true; break }
        Start-Sleep -Milliseconds 300
    }
    Check 'filter by event ID shows only that ID' $rowsOk "id $id, rows $count, status: $(Status)"
    Shot '7b-filtered'

    # 8. Find.
    [W]::Command($script:main, 1022)
    $dlg = WaitDialog 'Find'
    [W]::SetText([W]::GetDlgItem($dlg, 100), "$id")
    Press $dlg 1
    $s = ''; $t = [System.Diagnostics.Stopwatch]::StartNew()
    while ($t.Elapsed.TotalSeconds -lt 30 -and $s -notmatch 'Found|No events') { Start-Sleep -Milliseconds 300; $s = Status }
    Check 'find selects a matching event' ($s -match 'Found') "status: $s"

    # 9. Event Properties.
    [W]::Command($script:main, 1025)
    $dlg = WaitDialog 'Event Properties'
    $text = ''; $t = [System.Diagnostics.Stopwatch]::StartNew()
    while ($t.Elapsed.TotalSeconds -lt 15 -and $text -notmatch 'Log Name:') { Start-Sleep -Milliseconds 300; $text = [W]::GetText([W]::GetDlgItem($dlg, 110)) }
    Check 'event properties shows the event' ($text -match "Log Name:" -and $text -match "Event ID:\s+$id") ($text -split "`n" | Select-Object -First 3) -join ' / '
    [W]::SendMessage([W]::GetDlgItem($dlg, 102), 0x00F5, [IntPtr]::Zero, [IntPtr]::Zero) | Out-Null   # XML View
    Start-Sleep -Seconds 2
    $xml = [W]::GetText([W]::GetDlgItem($dlg, 110))
    Check 'event properties XML view' ($xml -match '<EventID') ($xml.Substring(0, [math]::Min(80, $xml.Length)))
    Shot '9-properties'
    Press $dlg 1

    # 10. Copy.
    Set-Clipboard -Value 'nothing yet'
    Start-Sleep -Milliseconds 300
    [W]::Command($script:main, 1026)
    $clip = ''; $t = [System.Diagnostics.Stopwatch]::StartNew()
    while ($t.Elapsed.TotalSeconds -lt 15 -and $clip -notmatch 'Event Xml:') { Start-Sleep -Milliseconds 300; $clip = Get-Clipboard -Raw }
    Check 'copy puts details on the clipboard' ($clip -match 'Event Xml:' -and $clip -match 'Log Name:') ($clip -split "`n" | Select-Object -First 2) -join ' / '

    # 11. Clear the filter.
    [W]::Command($script:main, 1021)
    $s = ''; $t = [System.Diagnostics.Stopwatch]::StartNew()
    while ($t.Elapsed.TotalSeconds -lt 15) { $s = Status; if ($s -notmatch 'Filtered') { break }; Start-Sleep -Milliseconds 300 }
    Check 'clear filter shows every event' ($s -notmatch 'Filtered') "status: $s"
    Shot '11-unfiltered'

    # 12. Overview.
    $tr = Rect $script:tree
    $rowHeight = [int][W]::SendMessage($script:tree, 0x111C, [IntPtr]::Zero, [IntPtr]::Zero)
    $rootItem = [W]::SendMessage($script:tree, 0x110A, [IntPtr]::Zero, [IntPtr]::Zero)      # TVM_GETNEXTITEM, TVGN_ROOT
    [W]::SendMessage($script:tree, 0x1114, [IntPtr]::Zero, $rootItem) | Out-Null            # TVM_ENSUREVISIBLE
    Click ($tr.Left + 60) ($tr.Top + 2 + $rowHeight / 2)
    $ov = [W]::GetDlgItem($script:main, 104)
    function OvCount { return [int][W]::SendMessage($ov, 0x1004, [IntPtr]::Zero, [IntPtr]::Zero) }
    function OvRow($i) { return @((0..6) | ForEach-Object { [W]::ItemText($ov, $i, $_) }) }
    function OvOpen($i) {
        $rr = [W]::RowRect($ov, $i); $lr = Rect $ov
        $x = $lr.Left + 60; $y = $lr.Top + 2 + ($rr.Top + $rr.Bottom) / 2
        [W]::SetCursorPos([int]$x, [int]$y) | Out-Null; Start-Sleep -Milliseconds 100
        1..2 | ForEach-Object { [W]::mouse_event([W]::DOWN, 0, 0, 0, [UIntPtr]::Zero); [W]::mouse_event([W]::UP, 0, 0, 0, [UIntPtr]::Zero) }
        Start-Sleep -Milliseconds 700
    }
    $t = [System.Diagnostics.Stopwatch]::StartNew()
    while ($t.Elapsed.TotalSeconds -lt 60 -and (OvCount) -lt 6) { Start-Sleep -Milliseconds 200 }
    $n = OvCount
    $levels = if ($n) { (0..($n - 1)) | ForEach-Object { (OvRow $_)[0].Trim(' +') } } else { @() }
    Check 'overview lists the levels' (($levels | Select-Object -First 4) -join ',' -eq 'Critical,Error,Warning,Information') "$($levels -join ',') after $([math]::Round($t.Elapsed.TotalSeconds, 1)) s; status: $(Status)"
    $info = OvRow 3
    $counts = $info[4..6] | ForEach-Object { [int]($_ -replace ',', '') }
    Check 'overview counts this hour, day and week' ($counts[0] -ge 1 -and $counts[1] -ge $counts[0] -and $counts[2] -ge $counts[1]) ($info -join ' | ')
    Shot '12a-overview'
    OvOpen 3
    $kind = OvRow 4
    Check 'double-clicking a level lists its events' ((OvCount) -gt $n -and $kind[1] -match '^\d+$') "$(OvCount) rows; $($kind -join ' | ')"
    Shot '12b-expanded'
    OvOpen 4
    $first = @(); $t = [System.Diagnostics.Stopwatch]::StartNew()
    while ($t.Elapsed.TotalSeconds -lt 30) {
        $first = @((0..3) | ForEach-Object { [W]::ItemText($script:list, 0, $_) })
        if ((Status) -match 'Filtered' -and $first[3] -eq $kind[1]) { break }
        Start-Sleep -Milliseconds 300
    }
    Check 'an event in the overview opens its log, filtered' ($first[3] -eq $kind[1] -and $first[2] -eq $kind[2] -and [W]::GetDlgItem($script:main, 104) -eq [IntPtr]::Zero) "$($first -join ' | '); status: $(Status)"
    Shot '12c-instances'

    # 13. Display scaling. The runner has one monitor at 100%, so send the message Windows sends on a change.
    function Sizes {
        $w = Rect $script:main; $t = Rect $script:tree; $l = Rect $script:list
        return [pscustomobject]@{
            Window = $w.Right - $w.Left
            Column = [int][W]::SendMessage($script:list, 0x101D, [IntPtr]1, [IntPtr]::Zero)      # LVM_GETCOLUMNWIDTH
            TreeRow = [int][W]::SendMessage($script:tree, 0x111C, [IntPtr]::Zero, [IntPtr]::Zero) # TVM_GETITEMHEIGHT
            RowsPerPixel = [int][W]::SendMessage($script:list, 0x1028, [IntPtr]::Zero, [IntPtr]::Zero) / ($l.Bottom - $l.Top) # LVM_GETCOUNTPERPAGE
            Gap = $l.Left - $t.Right
        }
    }
    # Small enough that 1.5 times the size still fits the runner's 1024 x 768 screen.
    [W]::MoveWindow($script:main, 0, 0, 640, 440, $true) | Out-Null; Start-Sleep -Milliseconds 300
    $r = Rect $script:main
    $big = New-Object W+RECT
    $big.Left = $r.Left; $big.Top = $r.Top
    $big.Right = $r.Left + [int](($r.Right - $r.Left) * 1.5); $big.Bottom = $r.Top + [int](($r.Bottom - $r.Top) * 1.5)
    $s1 = Sizes
    [W]::DpiChanged($script:main, 144, $big); Start-Sleep -Milliseconds 500
    $s2 = Sizes
    Shot '13-scaled-150'
    Check '150% scaling enlarges window, columns, rows and gap' (
        [math]::Abs($s2.Window - 1.5 * $s1.Window) -le 2 -and [math]::Abs($s2.Column - 1.5 * $s1.Column) -le 2 -and
        $s2.TreeRow -ge 1.25 * $s1.TreeRow -and $s2.RowsPerPixel -le 0.85 * $s1.RowsPerPixel -and $s2.Gap -eq 7) "$s1 -> $s2"
    [W]::DpiChanged($script:main, 96, $r); Start-Sleep -Milliseconds 500
    $s3 = Sizes
    Check 'back to 100% restores every size' ("$s3" -eq "$s1") "$s1 -> $s3"
}
finally {
    Stop-Process -Id $p.Id -ErrorAction SilentlyContinue
}

if ($failures.Count) { Write-Host "`n$($failures.Count) check(s) failed: $($failures -join ', ')"; exit 1 }
Write-Host "`nAll UI checks passed."
