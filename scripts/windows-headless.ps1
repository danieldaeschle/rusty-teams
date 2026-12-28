# Runs a Windows build on a desktop of its own that is never shown: its windows cannot come to the
# front or take the keyboard, and the user keeps working.
#   start <exe> [arguments]        prints the process id
#   windows <pid>                  prints "<handle>|<width>x<height>|<title>" of its visible windows
#   shot <handle> <file.png>
#   click <handle> <x> <y>         in pixels of the picture, also: move, rightclick
#   scroll <handle> <x> <y> <steps>  down, a negative number scrolls up
#   text <handle> <text>
#   key <handle> <name>            enter, escape, tab, up, down, left, right, back, delete, home, end
#   pick <handle> <file>           fills in the name in a file dialog and confirms it
#   stop <pid>                     only a process started here
param([Parameter(Mandatory)][string]$Command, [Parameter(ValueFromRemainingArguments)][string[]]$Rest)
$ErrorActionPreference = 'Stop'
Add-Type -ReferencedAssemblies System.Drawing -TypeDefinition @'
using System;
using System.Collections.Generic;
using System.ComponentModel;
using System.Drawing;
using System.Runtime.InteropServices;
using System.Text;
using System.Threading;

public static class Headless {
    const string DesktopName = "RustyTeamsTest";
    const uint GenericAll = 0x10000000;

    [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
    struct StartupInfo {
        public int cb; public string reserved; public string desktop; public string title;
        public int x, y, width, height, columns, rows, fill, flags; public short show, reserved2;
        public IntPtr reserved3, input, output, error;
    }
    [StructLayout(LayoutKind.Sequential)]
    struct ProcessInfo { public IntPtr process, thread; public int processId, threadId; }
    [StructLayout(LayoutKind.Sequential)]
    public struct Rect { public int left, top, right, bottom; }
    delegate bool WindowCallback(IntPtr window, IntPtr parameter);

    [DllImport("user32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    static extern IntPtr CreateDesktopW(string name, IntPtr device, IntPtr mode, int flags, uint access, IntPtr security);
    [DllImport("user32.dll", SetLastError = true)] static extern bool SetThreadDesktop(IntPtr desktop);
    [DllImport("user32.dll")] static extern bool EnumDesktopWindows(IntPtr desktop, WindowCallback callback, IntPtr parameter);
    [DllImport("user32.dll")] static extern bool ClientToScreen(IntPtr window, ref Point point);
    [DllImport("user32.dll")] static extern bool IsWindowVisible(IntPtr window);
    [DllImport("user32.dll")] static extern bool GetClientRect(IntPtr window, out Rect rect);
    [DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr window, out int process);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] static extern int GetWindowTextW(IntPtr window, StringBuilder text, int length);
    [DllImport("user32.dll")] static extern bool PrintWindow(IntPtr window, IntPtr target, uint flags);
    [DllImport("user32.dll")] static extern bool PostMessageW(IntPtr window, uint message, IntPtr first, IntPtr second);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] static extern IntPtr SendDlgItemMessageW(IntPtr dialog, int item, uint message, IntPtr first, string text);
    [DllImport("user32.dll")] static extern bool SetProcessDpiAwarenessContext(IntPtr context);
    [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    static extern bool CreateProcessW(string program, StringBuilder line, IntPtr a, IntPtr b, bool inherit, uint flags, IntPtr environment, string folder, ref StartupInfo startup, out ProcessInfo process);

    static IntPtr Desktop() {
        SetProcessDpiAwarenessContext(new IntPtr(-4));
        IntPtr desktop = CreateDesktopW(DesktopName, IntPtr.Zero, IntPtr.Zero, 0, GenericAll, IntPtr.Zero);
        if (desktop == IntPtr.Zero) throw new Win32Exception();
        return desktop;
    }

    static T OnDesktop<T>(Func<IntPtr, T> work) {
        T result = default(T); Exception failure = null;
        Thread thread = new Thread(() => {
            try {
                IntPtr desktop = Desktop();
                if (!SetThreadDesktop(desktop)) throw new Win32Exception();
                result = work(desktop);
            } catch (Exception error) { failure = error; }
        });
        thread.Start(); thread.Join();
        if (failure != null) throw failure;
        return result;
    }

    public static int Start(string program, string arguments) {
        // The desktop goes away with its last user, also while an app restarts itself. A second one
        // waiting for the same signal ends at once.
        string system = Environment.GetFolderPath(Environment.SpecialFolder.System);
        Launch(system + "\\waitfor.exe", "/t 14400 " + DesktopName, 0x08000000);
        return Launch(program, arguments, 0);
    }

    static int Launch(string program, string arguments, uint flags) {
        Desktop();
        StartupInfo startup = new StartupInfo();
        startup.cb = Marshal.SizeOf(startup);
        startup.desktop = "WinSta0\\" + DesktopName;
        ProcessInfo process;
        StringBuilder line = new StringBuilder("\"" + program + "\" " + arguments);
        if (!CreateProcessW(program, line, IntPtr.Zero, IntPtr.Zero, false, flags, IntPtr.Zero, null, ref startup, out process)) throw new Win32Exception();
        Thread.Sleep(1500);
        return process.processId;
    }

    public static string[] Windows(int wanted) {
        return OnDesktop(desktop => {
            List<string> found = new List<string>();
            EnumDesktopWindows(desktop, (window, parameter) => {
                int process; GetWindowThreadProcessId(window, out process);
                if (process != wanted || !IsWindowVisible(window)) return true;
                Rect rect; GetClientRect(window, out rect);
                StringBuilder title = new StringBuilder(256); GetWindowTextW(window, title, 256);
                found.Add(window.ToInt64() + "|" + rect.right + "x" + rect.bottom + "|" + title);
                return true;
            }, IntPtr.Zero);
            return found.ToArray();
        });
    }

    public static bool Shot(long handle, string path) {
        return OnDesktop(desktop => {
            IntPtr window = new IntPtr(handle);
            Rect rect; GetClientRect(window, out rect);
            using (Bitmap picture = new Bitmap(Math.Max(rect.right, 1), Math.Max(rect.bottom, 1)))
            using (Graphics graphics = Graphics.FromImage(picture)) {
                IntPtr target = graphics.GetHdc();
                bool drawn = PrintWindow(window, target, 3);
                graphics.ReleaseHdc(target);
                picture.Save(path);
                return drawn;
            }
        });
    }

    /// The wheel message has the place on the screen, all others in the window.
    public static bool Scroll(long handle, int x, int y, int steps) {
        return OnDesktop(desktop => {
            Point at = new Point(x, y);
            ClientToScreen(new IntPtr(handle), ref at);
            long place = ((long)at.Y << 16) | (uint)(at.X & 0xffff);
            long wheel = (long)(-120 * steps) << 16;
            return PostMessageW(new IntPtr(handle), 0x20A, new IntPtr(wheel), new IntPtr(place));
        });
    }

    public static bool Pick(long handle, string path) {
        return OnDesktop(desktop => {
            IntPtr dialog = new IntPtr(handle);
            const int NameField = 0x47C;
            SendDlgItemMessageW(dialog, NameField, 0x0C, IntPtr.Zero, path);
            return PostMessageW(dialog, 0x111, new IntPtr(1), IntPtr.Zero);
        });
    }

    public static bool Post(long handle, uint message, long first, long second) {
        return OnDesktop(desktop => PostMessageW(new IntPtr(handle), message, new IntPtr(first), new IntPtr(second)));
    }
}
'@

$place = { param($x, $y) ([int]$y -shl 16) -bor ([int]$x -band 0xffff) }
switch ($Command) {
    'start' { [Headless]::Start($Rest[0], (($Rest | Select-Object -Skip 1) -join ' ')) }
    'windows' { [Headless]::Windows([int]$Rest[0]) }
    'shot' { [Headless]::Shot([long]$Rest[0], $Rest[1]) }
    { $_ -in 'move', 'click', 'rightclick' } {
        $at = & $place $Rest[1] $Rest[2]
        [void][Headless]::Post([long]$Rest[0], 0x200, 0, $at)
        Start-Sleep -Milliseconds 120
        if ($Command -eq 'click') {
            [void][Headless]::Post([long]$Rest[0], 0x201, 1, $at); [void][Headless]::Post([long]$Rest[0], 0x202, 0, $at)
        }
        if ($Command -eq 'rightclick') {
            [void][Headless]::Post([long]$Rest[0], 0x204, 2, $at); [void][Headless]::Post([long]$Rest[0], 0x205, 0, $at)
        }
    }
    'scroll' {
        [void][Headless]::Post([long]$Rest[0], 0x200, 0, (& $place $Rest[1] $Rest[2]))
        Start-Sleep -Milliseconds 120
        [void][Headless]::Scroll([long]$Rest[0], [int]$Rest[1], [int]$Rest[2], [int]$Rest[3])
    }
    'text' { foreach ($character in ($Rest[1..($Rest.Count - 1)] -join ' ').ToCharArray()) { [void][Headless]::Post([long]$Rest[0], 0x102, [int]$character, 1) } }
    'key' {
        $codes = @{ enter = 13; escape = 27; tab = 9; up = 38; down = 40; left = 37; right = 39; back = 8; delete = 46; home = 36; end = 35 }
        $code = $codes[$Rest[1]]; if (-not $code) { throw "unknown key $($Rest[1])" }
        [void][Headless]::Post([long]$Rest[0], 0x100, $code, 1); [void][Headless]::Post([long]$Rest[0], 0x101, $code, 0xC0000001L)
    }
    'pick' { [void][Headless]::Pick([long]$Rest[0], $Rest[1]) }
    'stop' { if ([Headless]::Windows([int]$Rest[0]).Count -eq 0) { throw 'no window of this process on the test desktop' }; Stop-Process -Id ([int]$Rest[0]) }
    default { throw "unknown command $Command" }
}
