<#
.SYNOPSIS
  Checks the app icon the way Explorer shows it, at every view size and display scale.
.DESCRIPTION
  Run in Windows PowerShell 5.1 from the repository root, after `cargo build --release`.

  1. Asks the shell for event-viewer-rs.exe's icon (IShellItemImageFactory, the call Explorer makes) at the size
     of every Explorer view at 100, 125, 150, 175 and 200 % display scaling:
       Small icons, List, Details  16 20 24 28 32
       Medium icons, Tiles         48 60 72 84 96
       Large icons                 96 120 144 168 192
       Extra large icons           256
     plus in-between sizes from Ctrl + mouse wheel zoom (40 to 240).
     Each image must be our icon (Rust-orange tag and blue book present, so not the stock .exe icon) and must
     fill the square (opaque area at least 80 % wide and tall, so not a smaller frame drawn in the middle).
  2. Opens an Explorer window on target\release and screenshots it in each view (Small, Medium, Large and Extra
     large icons, Details, and Ctrl + wheel zoom at 128, 192 and 224 px), for a person to look at. Captures the
     window itself with PrintWindow, so other windows on top don't end up in the images. This part only warns if Explorer can't be driven.

  Saves every image and a contact sheet (icon-sheet.png) to -OutDir. Exits 1 if any check in part 1 fails.
#>
param(
    [string]$Exe = 'target\release\event-viewer-rs.exe',
    [string]$OutDir = (Join-Path $env:TEMP 'event-viewer-rs-icon-test')
)

$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Drawing
Add-Type -ReferencedAssemblies System.Drawing @'
using System;
using System.Drawing;
using System.Drawing.Imaging;
using System.Runtime.InteropServices;

public static class ShellIcon {
    [StructLayout(LayoutKind.Sequential)] struct SIZE { public int cx, cy; }

    [ComImport, Guid("bcc18b79-ba16-442f-80c4-8a59c30c463b"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    interface IShellItemImageFactory { [PreserveSig] int GetImage(SIZE size, int flags, out IntPtr hbitmap); }

    [DllImport("shell32.dll", CharSet = CharSet.Unicode, PreserveSig = false)]
    static extern void SHCreateItemFromParsingName(string path, IntPtr bc, ref Guid riid,
        [MarshalAs(UnmanagedType.Interface)] out IShellItemImageFactory item);

    [StructLayout(LayoutKind.Sequential)]
    struct BITMAPINFOHEADER {
        public int biSize, biWidth, biHeight; public short biPlanes, biBitCount;
        public int biCompression, biSizeImage, biXPelsPerMeter, biYPelsPerMeter, biClrUsed, biClrImportant;
    }
    [DllImport("gdi32.dll")] static extern int GetDIBits(IntPtr dc, IntPtr bmp, uint start, uint lines, byte[] bits, ref BITMAPINFOHEADER bi, uint usage);
    [DllImport("gdi32.dll")] static extern bool DeleteObject(IntPtr h);
    [DllImport("user32.dll")] static extern IntPtr GetDC(IntPtr h);
    [DllImport("user32.dll")] static extern int ReleaseDC(IntPtr h, IntPtr dc);

    const int SIIGBF_ICONONLY = 0x04;

    // The icon Explorer would draw at size x size, with its alpha channel (premultiplied BGRA from the shell).
    public static Bitmap Get(string path, int size) {
        Guid iid = typeof(IShellItemImageFactory).GUID;
        IShellItemImageFactory f;
        SHCreateItemFromParsingName(path, IntPtr.Zero, ref iid, out f);
        IntPtr hbmp;
        int hr = f.GetImage(new SIZE { cx = size, cy = size }, SIIGBF_ICONONLY, out hbmp);
        Marshal.ReleaseComObject(f);
        if (hr != 0) throw new COMException("GetImage failed", hr);
        try {
            var bi = new BITMAPINFOHEADER { biSize = 40, biWidth = size, biHeight = -size, biPlanes = 1, biBitCount = 32 };
            byte[] px = new byte[size * size * 4];
            IntPtr dc = GetDC(IntPtr.Zero);
            int lines = GetDIBits(dc, hbmp, 0, (uint)size, px, ref bi, 0);
            ReleaseDC(IntPtr.Zero, dc);
            if (lines != size) throw new Exception("GetDIBits returned " + lines + " lines");
            var bmp = new Bitmap(size, size, PixelFormat.Format32bppPArgb);
            var data = bmp.LockBits(new Rectangle(0, 0, size, size), ImageLockMode.WriteOnly, PixelFormat.Format32bppPArgb);
            Marshal.Copy(px, 0, data.Scan0, px.Length);
            bmp.UnlockBits(data);
            return bmp;
        } finally { DeleteObject(hbmp); }
    }

    // Opaque bounding box (alpha > 32) as [left, top, right, bottom], plus counts of Rust-orange and blue pixels.
    public static int[] Measure(Bitmap b) {
        int l = b.Width, t = b.Height, r = -1, bot = -1, orange = 0, blue = 0;
        for (int y = 0; y < b.Height; y++) for (int x = 0; x < b.Width; x++) {
            Color c = b.GetPixel(x, y);
            if (c.A <= 32) continue;
            if (x < l) l = x; if (x > r) r = x; if (y < t) t = y; if (y > bot) bot = y;
            if (c.A > 200) {
                if (c.R > 170 && c.G > 40 && c.G < 120 && c.B < 80) orange++;
                if (c.B > 140 && c.R < 90 && c.G > 60 && c.G < 150) blue++;
            }
        }
        return new[] { l, t, r, bot, orange, blue };
    }
}
'@

New-Item -ItemType Directory -Force -Path $OutDir | Out-Null
$exePath = (Resolve-Path $Exe).Path
$failures = @()
function Check($name, $ok, $detail) {
    if ($ok) { Write-Host "PASS  $name  $detail" } else { Write-Host "FAIL  $name  $detail"; $script:failures += $name }
}

# --- 1. The shell's icon at every Explorer view size and display scale -----------------------------------------
$views = [ordered]@{ 'small' = 16; 'medium' = 48; 'large' = 96 }
$scales = 100, 125, 150, 175, 200
$cases = @()
foreach ($v in $views.Keys) { foreach ($s in $scales) { $cases += [pscustomobject]@{ View = $v; Scale = $s; Size = [int][math]::Round($views[$v] * $s / 100) } } }
$cases += [pscustomobject]@{ View = 'extralarge'; Scale = 100; Size = 256 }
# Ctrl + mouse wheel zooms Explorer's icon view through any size between the presets.
foreach ($z in 40, 56, 80, 112, 128, 160, 176, 208, 224, 240) { $cases += [pscustomobject]@{ View = 'zoom'; Scale = 100; Size = $z } }

$images = @()
foreach ($c in $cases) {
    $name = "$($c.View)-$($c.Scale)pct-$($c.Size)px"
    try {
        $bmp = [ShellIcon]::Get($exePath, $c.Size)
    } catch {
        Check $name $false "shell returned no image: $_"
        continue
    }
    $bmp.Save((Join-Path $OutDir "$name.png"), [System.Drawing.Imaging.ImageFormat]::Png)
    $m = [ShellIcon]::Measure($bmp)
    $w = $m[2] - $m[0] + 1; $h = $m[3] - $m[1] + 1
    $area = $c.Size * $c.Size
    $fills = ($w -ge 0.8 * $c.Size) -and ($h -ge 0.8 * $c.Size)
    $ours = ($m[4] -ge [math]::Max(2, 0.01 * $area)) -and ($m[5] -ge [math]::Max(2, 0.01 * $area))
    Check "$name fills the square" $fills "opaque ${w}x${h} of $($c.Size)"
    Check "$name is our icon" $ours "orange px $($m[4]), blue px $($m[5])"
    $images += [pscustomobject]@{ Name = $name; Bitmap = $bmp; Size = $c.Size }
}

# Contact sheet: every image at 1:1, on light and dark backgrounds.
if ($images.Count) {
    $width = [int](($images | Measure-Object -Property Size -Sum).Sum + 12 * $images.Count + 12)
    $rowH = 256 + 24
    $sheet = [System.Drawing.Bitmap]::new($width, 2 * $rowH)
    $g = [System.Drawing.Graphics]::FromImage($sheet)
    $g.FillRectangle([System.Drawing.Brushes]::White, 0, 0, $width, $rowH)
    $g.FillRectangle((New-Object System.Drawing.SolidBrush ([System.Drawing.Color]::FromArgb(32, 32, 32))), 0, $rowH, $width, $rowH)
    $font = New-Object System.Drawing.Font 'Segoe UI', 8
    foreach ($row in 0, 1) {
        $x = 12
        foreach ($i in $images) {
            $g.DrawImageUnscaled($i.Bitmap, $x, $row * $rowH + 256 - $i.Size)
            $brush = if ($row) { [System.Drawing.Brushes]::Gainsboro } else { [System.Drawing.Brushes]::DimGray }
            $g.DrawString("$($i.Size)", $font, $brush, $x, $row * $rowH + 260)
            $x += $i.Size + 12
        }
    }
    $sheet.Save((Join-Path $OutDir 'icon-sheet.png'), [System.Drawing.Imaging.ImageFormat]::Png)
    $g.Dispose(); $sheet.Dispose()
}

# --- 2. Screenshots of a real Explorer window in each view ---------------------------------------------------------
Add-Type @'
using System;
using System.Runtime.InteropServices;
public static class Win {
    [StructLayout(LayoutKind.Sequential)] public struct RECT { public int Left, Top, Right, Bottom; }
    [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr h, out RECT r);
    [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr h);
    [DllImport("user32.dll")] public static extern bool MoveWindow(IntPtr h, int x, int y, int w, int hgt, bool repaint);
    // PW_RENDERFULLCONTENT (2): draws the window even when it is covered or Windows refused to bring it to the front.
    [DllImport("user32.dll")] public static extern bool PrintWindow(IntPtr h, IntPtr dc, uint flags);
}
'@
try {
    $folder = Split-Path $exePath
    $shell = New-Object -ComObject Shell.Application
    Start-Process explorer.exe $folder
    $win = $null
    for ($i = 0; $i -lt 40 -and -not $win; $i++) {
        Start-Sleep -Milliseconds 500
        $win = @($shell.Windows()) | Where-Object { try { $_.Document.Folder.Self.Path -eq $folder } catch { $false } } | Select-Object -First 1
    }
    if (-not $win) { throw "no Explorer window on $folder" }
    $hwnd = [IntPtr]$win.HWND
    [Win]::MoveWindow($hwnd, 0, 0, 1400, 900, $true) | Out-Null
    # FOLDERVIEWMODE: 1 icons, 4 details. Icon sizes match Explorer's View menu.
    $modes = [ordered]@{ 'explorer-small' = @(1, 16); 'explorer-medium' = @(1, 48); 'explorer-large' = @(1, 96);
                         'explorer-extralarge' = @(1, 256); 'explorer-details' = @(4, 16);
                         'explorer-zoom-128' = @(1, 128); 'explorer-zoom-192' = @(1, 192); 'explorer-zoom-224' = @(1, 224) }
    foreach ($k in $modes.Keys) {
        $win.Document.CurrentViewMode = $modes[$k][0]
        $win.Document.IconSize = $modes[$k][1]
        $win.Document.SelectItem($win.Document.Folder.ParseName((Split-Path $exePath -Leaf)), 1 + 8)  # select, ensure visible
        [Win]::SetForegroundWindow($hwnd) | Out-Null
        Start-Sleep -Seconds 2
        $r = New-Object Win+RECT; [Win]::GetWindowRect($hwnd, [ref]$r) | Out-Null
        $bmp = [System.Drawing.Bitmap]::new([int]($r.Right - $r.Left), [int]($r.Bottom - $r.Top))
        $g = [System.Drawing.Graphics]::FromImage($bmp)
        $dc = $g.GetHdc()
        $ok = [Win]::PrintWindow($hwnd, $dc, 2)
        $g.ReleaseHdc($dc)
        if (-not $ok) { throw "PrintWindow failed" }
        $bmp.Save((Join-Path $OutDir "$k.png"), [System.Drawing.Imaging.ImageFormat]::Png)
        $g.Dispose(); $bmp.Dispose()
        Write-Host "saved $k.png"
    }
    $win.Quit()
} catch {
    Write-Warning "Explorer screenshots skipped: $_"
}

Write-Host ""
if ($failures.Count) { Write-Host "$($failures.Count) check(s) failed: $($failures -join ', ')"; exit 1 }
Write-Host "All icon checks passed. Images in $OutDir"
