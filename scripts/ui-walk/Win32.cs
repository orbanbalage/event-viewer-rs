// Win32 helpers for ui-walk.ps1. Loaded with Add-Type, so it must compile with the C# 5 compiler that ships with
// Windows PowerShell 5.1 (no string interpolation, no expression-bodied members, no `out var`).
//
// The app is plain Win32: its controls are read with window messages. Messages whose lParam is a pointer
// (list view text, header rects, ...) get a buffer allocated inside the app's process (see Remote).
using System;
using System.Collections.Generic;
using System.Runtime.InteropServices;
using System.Text;

public static class W {
    [StructLayout(LayoutKind.Sequential)] public struct RECT { public int Left, Top, Right, Bottom; }
    [StructLayout(LayoutKind.Sequential)] public struct POINT { public int X, Y; }

    public delegate bool EnumProc(IntPtr h, IntPtr l);
    [DllImport("user32.dll")] static extern bool EnumWindows(EnumProc f, IntPtr l);
    [DllImport("user32.dll")] static extern bool EnumChildWindows(IntPtr parent, EnumProc f, IntPtr l);
    [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
    [DllImport("user32.dll")] public static extern bool IsWindow(IntPtr h);
    [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr h);
    [DllImport("user32.dll")] public static extern bool IsWindowEnabled(IntPtr h);
    [DllImport("user32.dll")] public static extern IntPtr GetParent(IntPtr h);
    [DllImport("user32.dll")] public static extern IntPtr GetWindow(IntPtr h, uint cmd);
    [DllImport("user32.dll")] public static extern int GetDlgCtrlID(IntPtr h);
    [DllImport("user32.dll")] public static extern IntPtr GetDlgItem(IntPtr dlg, int id);
    [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr h, out RECT r);
    [DllImport("user32.dll")] public static extern bool GetClientRect(IntPtr h, out RECT r);
    [DllImport("user32.dll")] public static extern bool ClientToScreen(IntPtr h, ref POINT p);
    [DllImport("user32.dll", EntryPoint = "GetWindowLongPtrW")] public static extern IntPtr GetWindowLongPtr(IntPtr h, int index);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] static extern int GetClassNameW(IntPtr h, StringBuilder b, int n);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)]
    public static extern IntPtr FindWindowEx(IntPtr parent, IntPtr after, string cls, string title);
    [DllImport("user32.dll")] public static extern IntPtr SendMessage(IntPtr h, uint msg, IntPtr w, IntPtr l);
    [DllImport("user32.dll")] public static extern bool PostMessage(IntPtr h, uint msg, IntPtr w, IntPtr l);
    [DllImport("user32.dll")] static extern IntPtr SendMessageTimeout(IntPtr h, uint msg, IntPtr w, IntPtr l, uint flags, uint ms, out IntPtr result);
    [DllImport("user32.dll", CharSet = CharSet.Unicode, EntryPoint = "SendMessageW")]
    static extern IntPtr SendText(IntPtr h, uint msg, IntPtr w, string l);
    [DllImport("user32.dll", CharSet = CharSet.Unicode, EntryPoint = "SendMessageW")]
    static extern IntPtr GetTextMsg(IntPtr h, uint msg, IntPtr w, StringBuilder l);
    [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr h);
    [DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();
    [DllImport("user32.dll")] public static extern bool BringWindowToTop(IntPtr h);
    [DllImport("user32.dll")] public static extern bool ShowWindow(IntPtr h, int cmd);
    [DllImport("user32.dll")] public static extern bool MoveWindow(IntPtr h, int x, int y, int w, int hgt, bool repaint);
    [DllImport("user32.dll")] public static extern uint GetDoubleClickTime();
    [DllImport("user32.dll")] public static extern bool SetCursorPos(int x, int y);
    [DllImport("user32.dll")] public static extern bool GetCursorPos(out POINT p);
    [DllImport("user32.dll")] public static extern void mouse_event(uint flags, int dx, int dy, uint data, UIntPtr extra);
    [DllImport("user32.dll")] public static extern void keybd_event(byte vk, byte scan, uint flags, UIntPtr extra);
    [DllImport("user32.dll")] public static extern IntPtr WindowFromPoint(POINT p);
    [DllImport("user32.dll")] public static extern int GetSystemMetrics(int i);
    [DllImport("user32.dll")] public static extern uint GetDpiForWindow(IntPtr h);
    [DllImport("user32.dll")] public static extern bool SetProcessDpiAwarenessContext(IntPtr v);
    [DllImport("user32.dll")] public static extern bool PrintWindow(IntPtr h, IntPtr hdc, uint flags);
    [DllImport("user32.dll")] public static extern bool AttachThreadInput(uint a, uint b, bool attach);
    [DllImport("kernel32.dll")] public static extern uint GetCurrentThreadId();

    // Menus.
    [DllImport("user32.dll")] public static extern IntPtr GetMenu(IntPtr h);
    [DllImport("user32.dll")] public static extern int GetMenuItemCount(IntPtr m);
    [DllImport("user32.dll")] public static extern IntPtr GetSubMenu(IntPtr m, int pos);
    [DllImport("user32.dll")] public static extern uint GetMenuItemID(IntPtr m, int pos);
    [DllImport("user32.dll")] public static extern uint GetMenuState(IntPtr m, uint id, uint flags);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] static extern int GetMenuStringW(IntPtr m, uint id, StringBuilder b, int n, uint flags);
    [DllImport("user32.dll")] public static extern bool GetMenuItemRect(IntPtr h, IntPtr m, uint item, out RECT r);
    [DllImport("user32.dll")] public static extern bool EndMenu();

    [StructLayout(LayoutKind.Sequential)]
    public struct GUITHREADINFO {
        public int cbSize, flags;
        public IntPtr hwndActive, hwndFocus, hwndCapture, hwndMenuOwner, hwndMoveSize, hwndCaret;
        public RECT rcCaret;
    }
    [DllImport("user32.dll")] static extern bool GetGUIThreadInfo(uint tid, ref GUITHREADINFO info);

    [StructLayout(LayoutKind.Sequential)] struct MOUSEINPUT { public int dx, dy; public uint data, flags, time; public UIntPtr extra; }
    [StructLayout(LayoutKind.Sequential)] struct KEYBDINPUT { public ushort vk, scan; public uint flags, time; public UIntPtr extra; }
    [StructLayout(LayoutKind.Explicit)] struct INPUTUNION { [FieldOffset(0)] public MOUSEINPUT mi; [FieldOffset(0)] public KEYBDINPUT ki; }
    [StructLayout(LayoutKind.Sequential)] struct INPUT { public uint type; public INPUTUNION u; }
    [DllImport("user32.dll")] static extern uint SendInput(uint n, INPUT[] inputs, int size);

    [DllImport("kernel32.dll")] static extern IntPtr OpenProcess(uint access, bool inherit, uint pid);
    [DllImport("kernel32.dll")] static extern bool CloseHandle(IntPtr h);
    [DllImport("kernel32.dll")] static extern IntPtr VirtualAllocEx(IntPtr p, IntPtr a, UIntPtr size, uint type, uint protect);
    [DllImport("kernel32.dll")] static extern bool VirtualFreeEx(IntPtr p, IntPtr a, UIntPtr size, uint type);
    [DllImport("kernel32.dll")] static extern bool WriteProcessMemory(IntPtr p, IntPtr a, byte[] b, UIntPtr n, out UIntPtr w);
    [DllImport("kernel32.dll")] static extern bool ReadProcessMemory(IntPtr p, IntPtr a, byte[] b, UIntPtr n, out UIntPtr r);

    public const uint LEFTDOWN = 0x0002, LEFTUP = 0x0004, RIGHTDOWN = 0x0008, RIGHTUP = 0x0010;

    // ---------------------------------------------------------------------------------------------------------
    // Windows

    public static string ClassName(IntPtr h) { var b = new StringBuilder(256); GetClassNameW(h, b, 256); return b.ToString(); }
    public static void SetText(IntPtr h, string s) { SendText(h, 0x000C, IntPtr.Zero, s); }
    public static string GetText(IntPtr h) {
        var b = new StringBuilder(65536);
        // WM_GETTEXT, with a timeout so a hung app can't hang the test.
        if (SendMessageTimeoutText(h, b) == IntPtr.Zero) return "";
        return b.ToString();
    }
    [DllImport("user32.dll", CharSet = CharSet.Unicode, EntryPoint = "SendMessageTimeoutW")]
    static extern IntPtr SendMessageTimeoutStr(IntPtr h, uint msg, IntPtr w, StringBuilder l, uint flags, uint ms, out IntPtr result);
    static IntPtr SendMessageTimeoutText(IntPtr h, StringBuilder b) {
        IntPtr r;
        return SendMessageTimeoutStr(h, 0x000D, (IntPtr)b.Capacity, b, 0x0002, 5000, out r);
    }
    public static uint Pid(IntPtr h) { uint p; GetWindowThreadProcessId(h, out p); return p; }
    public static uint Tid(IntPtr h) { uint p; return GetWindowThreadProcessId(h, out p); }
    public static long Style(IntPtr h) { return GetWindowLongPtr(h, -16).ToInt64(); }
    public static long ExStyle(IntPtr h) { return GetWindowLongPtr(h, -20).ToInt64(); }
    public static RECT Rect(IntPtr h) { RECT r; GetWindowRect(h, out r); return r; }
    public static RECT ClientScreenRect(IntPtr h) {
        RECT c; GetClientRect(h, out c);
        POINT p = new POINT(); ClientToScreen(h, ref p);
        c.Left += p.X; c.Right += p.X; c.Top += p.Y; c.Bottom += p.Y;
        return c;
    }
    public static IntPtr Owner(IntPtr h) { return GetWindow(h, 4); } // GW_OWNER

    /// Visible top-level windows of one process.
    public static IntPtr[] TopWindows(uint pid) {
        var list = new List<IntPtr>();
        EnumWindows(delegate (IntPtr h, IntPtr l) {
            if (Pid(h) == pid && IsWindowVisible(h)) list.Add(h);
            return true;
        }, IntPtr.Zero);
        return list.ToArray();
    }

    /// Every descendant window (hidden ones too).
    public static IntPtr[] Children(IntPtr parent) {
        var list = new List<IntPtr>();
        EnumChildWindows(parent, delegate (IntPtr h, IntPtr l) { list.Add(h); return true; }, IntPtr.Zero);
        return list.ToArray();
    }

    /// Milliseconds the window's thread takes to answer WM_NULL, or -1 if it does not answer within `limit`.
    public static int Ping(IntPtr h, uint limit) {
        var sw = System.Diagnostics.Stopwatch.StartNew();
        IntPtr r;
        if (SendMessageTimeout(h, 0, IntPtr.Zero, IntPtr.Zero, 0x0002, limit, out r) == IntPtr.Zero) return -1;
        return (int)sw.ElapsedMilliseconds;
    }

    public static IntPtr Focus(IntPtr anyWindowOfThread) {
        var info = new GUITHREADINFO(); info.cbSize = Marshal.SizeOf(typeof(GUITHREADINFO));
        if (!GetGUIThreadInfo(Tid(anyWindowOfThread), ref info)) return IntPtr.Zero;
        return info.hwndFocus;
    }
    public static bool InMenuMode(IntPtr anyWindowOfThread) {
        var info = new GUITHREADINFO(); info.cbSize = Marshal.SizeOf(typeof(GUITHREADINFO));
        if (!GetGUIThreadInfo(Tid(anyWindowOfThread), ref info)) return false;
        return (info.flags & 0x4) != 0; // GUI_INMENUMODE
    }

    /// Brings a window to the front even when this process is not the foreground one.
    public static void Front(IntPtr h) {
        if (GetForegroundWindow() == h) return;
        keybd_event(0x12, 0, 0, UIntPtr.Zero);   // a key press lifts the foreground lock
        keybd_event(0x12, 0, 2, UIntPtr.Zero);
        uint fg = Tid(GetForegroundWindow()), me = GetCurrentThreadId();
        AttachThreadInput(me, fg, true);
        BringWindowToTop(h);
        SetForegroundWindow(h);
        AttachThreadInput(me, fg, false);
    }

    // ---------------------------------------------------------------------------------------------------------
    // Input

    public static void Click(int x, int y, bool right) {
        SetCursorPos(x, y);
        System.Threading.Thread.Sleep(60);
        mouse_event(right ? RIGHTDOWN : LEFTDOWN, 0, 0, 0, UIntPtr.Zero);
        System.Threading.Thread.Sleep(30);
        mouse_event(right ? RIGHTUP : LEFTUP, 0, 0, 0, UIntPtr.Zero);
    }

    public static void Key(byte vk, bool ctrl, bool shift, bool alt) {
        if (ctrl) keybd_event(0x11, 0, 0, UIntPtr.Zero);
        if (shift) keybd_event(0x10, 0, 0, UIntPtr.Zero);
        if (alt) keybd_event(0x12, 0, 0, UIntPtr.Zero);
        // Extended keys (arrows, Home/End, Delete, ...) need the flag or they arrive as numpad keys.
        uint ext = (vk >= 0x21 && vk <= 0x2E) ? 1u : 0u;
        keybd_event(vk, 0, ext, UIntPtr.Zero);
        keybd_event(vk, 0, ext | 2, UIntPtr.Zero);
        if (alt) keybd_event(0x12, 0, 2, UIntPtr.Zero);
        if (shift) keybd_event(0x10, 0, 2, UIntPtr.Zero);
        if (ctrl) keybd_event(0x11, 0, 2, UIntPtr.Zero);
    }

    /// Types text as Unicode key events, so the keyboard layout does not matter.
    public static void Type(string s) {
        foreach (char c in s) {
            var down = new INPUT(); down.type = 1; down.u.ki.scan = c; down.u.ki.flags = 0x0004;
            var up = new INPUT(); up.type = 1; up.u.ki.scan = c; up.u.ki.flags = 0x0004 | 0x0002;
            SendInput(2, new INPUT[] { down, up }, Marshal.SizeOf(typeof(INPUT)));
            System.Threading.Thread.Sleep(5);
        }
    }

    // ---------------------------------------------------------------------------------------------------------
    // Menus

    public static string MenuText(IntPtr m, int pos) {
        var b = new StringBuilder(512); GetMenuStringW(m, (uint)pos, b, 512, 0x400); return b.ToString();
    }

    // ---------------------------------------------------------------------------------------------------------
    // Cross-process buffers

    static List<int> fixups = new List<int>();

    /// Marks an 8-byte field of the next Remote() input as a pointer relative to the buffer start.
    public static void FixUp(int offset) { fixups.Add(offset); }

    /// Sends `msg` with lParam pointing to a copy of `input` inside the target process and returns `outLen`
    /// bytes of that buffer afterwards.
    public static byte[] Remote(IntPtr hwnd, uint msg, IntPtr wparam, byte[] input, int outLen) {
        uint pid = Pid(hwnd);
        IntPtr proc = OpenProcess(0x0008 | 0x0010 | 0x0020 | 0x0400, false, pid);
        int size = Math.Max(input.Length, outLen);
        IntPtr mem = VirtualAllocEx(proc, IntPtr.Zero, (UIntPtr)size, 0x3000, 0x04);
        try {
            UIntPtr n;
            foreach (int off in fixups) {
                long rel = BitConverter.ToInt64(input, off);
                Array.Copy(BitConverter.GetBytes(mem.ToInt64() + rel), 0, input, off, 8);
            }
            WriteProcessMemory(proc, mem, input, (UIntPtr)input.Length, out n);
            IntPtr r;
            SendMessageTimeout(hwnd, msg, wparam, mem, 0x0002, 5000, out r);
            lastResult = r.ToInt64();
            byte[] output = new byte[outLen];
            ReadProcessMemory(proc, mem, output, (UIntPtr)outLen, out n);
            return output;
        } finally {
            fixups.Clear();
            VirtualFreeEx(proc, mem, UIntPtr.Zero, 0x8000);
            CloseHandle(proc);
        }
    }
    public static long lastResult;

    static string Utf16(byte[] b, int offset) {
        string s = Encoding.Unicode.GetString(b, offset, b.Length - offset);
        int z = s.IndexOf('\0');
        return z >= 0 ? s.Substring(0, z) : s;
    }
    static RECT ToRect(byte[] b, int o) {
        RECT r; r.Left = BitConverter.ToInt32(b, o); r.Top = BitConverter.ToInt32(b, o + 4);
        r.Right = BitConverter.ToInt32(b, o + 8); r.Bottom = BitConverter.ToInt32(b, o + 12); return r;
    }

    // List view -------------------------------------------------------------------------------------------------

    public static int ListCount(IntPtr list) { return (int)SendMessage(list, 0x1004, IntPtr.Zero, IntPtr.Zero); }
    public static int ListSelected(IntPtr list) { return (int)SendMessage(list, 0x100C, (IntPtr)(-1), (IntPtr)2); }
    public static int ListTop(IntPtr list) { return (int)SendMessage(list, 0x1027, IntPtr.Zero, IntPtr.Zero); }
    public static int ListPerPage(IntPtr list) { return (int)SendMessage(list, 0x1028, IntPtr.Zero, IntPtr.Zero); }
    public static void ListEnsureVisible(IntPtr list, int i) { SendMessage(list, 0x1013, (IntPtr)i, IntPtr.Zero); }

    /// LVM_GETITEMTEXTW with a 64-bit LVITEMW followed by the text buffer at offset 128.
    public static string ItemText(IntPtr list, int item, int sub) {
        byte[] b = new byte[128 + 2048];
        Array.Copy(BitConverter.GetBytes(sub), 0, b, 8, 4);
        Array.Copy(BitConverter.GetBytes(128L), 0, b, 24, 8); FixUp(24);
        Array.Copy(BitConverter.GetBytes(1023), 0, b, 32, 4);
        return Utf16(Remote(list, 0x1073, (IntPtr)item, b, b.Length), 128);
    }

    /// LVM_GETITEMRECT (LVIR_BOUNDS), in list client coordinates.
    public static RECT ListItemRect(IntPtr list, int item) {
        return ToRect(Remote(list, 0x100E, (IntPtr)item, new byte[16], 16), 0);
    }

    // Header ----------------------------------------------------------------------------------------------------

    public static int HeaderCount(IntPtr header) { return (int)SendMessage(header, 0x1200, IntPtr.Zero, IntPtr.Zero); }
    public static RECT HeaderItemRect(IntPtr header, int index) {
        return ToRect(Remote(header, 0x1207, (IntPtr)index, new byte[16], 16), 0);
    }
    /// HDM_GETITEMW with HDI_FORMAT; fmt is at offset 28 of the 64-bit HDITEMW.
    public static int HeaderFormat(IntPtr header, int index) {
        byte[] b = new byte[72];
        Array.Copy(BitConverter.GetBytes(0x0004), 0, b, 0, 4);
        return BitConverter.ToInt32(Remote(header, 0x120B, (IntPtr)index, b, 72), 28);
    }
    /// HDM_GETITEMW with HDI_TEXT; the text buffer follows the struct at offset 72.
    public static string HeaderText(IntPtr header, int index) {
        byte[] b = new byte[72 + 1024];
        Array.Copy(BitConverter.GetBytes(0x0002), 0, b, 0, 4);
        Array.Copy(BitConverter.GetBytes(72L), 0, b, 8, 8); FixUp(8);
        Array.Copy(BitConverter.GetBytes(511), 0, b, 24, 4);
        return Utf16(Remote(header, 0x120B, (IntPtr)index, b, b.Length), 72);
    }

    // Status bar ------------------------------------------------------------------------------------------------

    public static int StatusParts(IntPtr sb) { return (int)SendMessage(sb, 0x0406, IntPtr.Zero, IntPtr.Zero); }
    public static string StatusPart(IntPtr sb, int part) {
        return Utf16(Remote(sb, 0x040D, (IntPtr)part, new byte[4096], 4096), 0);
    }
    public static RECT StatusPartRect(IntPtr sb, int part) {
        return ToRect(Remote(sb, 0x040A, (IntPtr)part, new byte[16], 16), 0);
    }

    // Tree view -------------------------------------------------------------------------------------------------

    public static IntPtr TreeNext(IntPtr tree, IntPtr item, int code) {
        return SendMessage(tree, 0x110A, (IntPtr)code, item);
    }
    public static void TreeExpand(IntPtr tree, IntPtr item) { SendMessage(tree, 0x1102, (IntPtr)2, item); }
    public static void TreeEnsureVisible(IntPtr tree, IntPtr item) { SendMessage(tree, 0x1114, IntPtr.Zero, item); }
    /// TVM_GETITEMW with a 64-bit TVITEMW; the text buffer follows at offset 64.
    public static string TreeText(IntPtr tree, IntPtr item) {
        byte[] b = new byte[64 + 1024];
        Array.Copy(BitConverter.GetBytes(0x0001 | 0x0010), 0, b, 0, 4);
        Array.Copy(BitConverter.GetBytes(item.ToInt64()), 0, b, 8, 8);
        Array.Copy(BitConverter.GetBytes(64L), 0, b, 24, 8); FixUp(24);
        Array.Copy(BitConverter.GetBytes(511), 0, b, 32, 4);
        return Utf16(Remote(tree, 0x113E, IntPtr.Zero, b, b.Length), 64);
    }
    /// TVM_GETITEMRECT for the item's text, in tree client coordinates; Left = Right = 0 if it is not visible.
    public static RECT TreeItemRect(IntPtr tree, IntPtr item) {
        byte[] b = new byte[16];
        Array.Copy(BitConverter.GetBytes(item.ToInt64()), 0, b, 0, 8);
        byte[] r = Remote(tree, 0x1104, (IntPtr)1, b, 16);
        if (lastResult == 0) { RECT z = new RECT(); return z; }
        return ToRect(r, 0);
    }

    // Combo box -------------------------------------------------------------------------------------------------

    public static int ComboCount(IntPtr c) { return (int)SendMessage(c, 0x0146, IntPtr.Zero, IntPtr.Zero); }
    public static int ComboSel(IntPtr c) { return (int)SendMessage(c, 0x0147, IntPtr.Zero, IntPtr.Zero); }
    public static int ComboDroppedWidth(IntPtr c) { return (int)SendMessage(c, 0x015F, IntPtr.Zero, IntPtr.Zero); }
    public static string ComboItem(IntPtr c, int i) {
        // Windows marshals CB_* text itself, so this takes a buffer of ours, not one in the app.
        var b = new StringBuilder(1024); GetTextMsg(c, 0x0148, (IntPtr)i, b); return b.ToString();
    }

    // Buttons ---------------------------------------------------------------------------------------------------

    public static int Checked(IntPtr b) { return (int)SendMessage(b, 0x00F0, IntPtr.Zero, IntPtr.Zero); }
    public static void Command(IntPtr h, int id) { PostMessage(h, 0x0111, (IntPtr)id, IntPtr.Zero); }

    // ---------------------------------------------------------------------------------------------------------
    // Pictures

    /// The window as the app draws it, even when something covers it.
    public static System.Drawing.Bitmap Capture(IntPtr h) {
        RECT r = Rect(h);
        int w = Math.Max(1, r.Right - r.Left), ht = Math.Max(1, r.Bottom - r.Top);
        var bmp = new System.Drawing.Bitmap(w, ht);
        using (var g = System.Drawing.Graphics.FromImage(bmp)) {
            IntPtr dc = g.GetHdc();
            bool ok = PrintWindow(h, dc, 2); // PW_RENDERFULLCONTENT
            g.ReleaseHdc(dc);
            if (!ok) g.CopyFromScreen(r.Left, r.Top, 0, 0, bmp.Size);
        }
        return bmp;
    }

    /// Fraction of sampled pixels that are pure black, inside a rectangle of `bmp`.
    public static double BlackFraction(System.Drawing.Bitmap bmp, int x0, int y0, int x1, int y1) {
        int n = 0, black = 0;
        x0 = Math.Max(0, x0); y0 = Math.Max(0, y0);
        x1 = Math.Min(bmp.Width, x1); y1 = Math.Min(bmp.Height, y1);
        for (int y = y0 + 1; y < y1 - 1; y += 3)
            for (int x = x0 + 1; x < x1 - 1; x += 3) {
                var c = bmp.GetPixel(x, y); n++;
                if (c.R < 8 && c.G < 8 && c.B < 8) black++;
            }
        return n == 0 ? 0 : (double)black / n;
    }
}
