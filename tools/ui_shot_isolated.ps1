param(
    [Parameter(Mandatory=$true)][string]$Exe,
    [string]$AppArgs = '',
    [Parameter(Mandatory=$true)][string]$OutPng,
    [string]$DesktopName = 'StarArcShotDesk'
)

Add-Type -AssemblyName System.Drawing
Add-Type -TypeDefinition @'
using System;
using System.IO;
using System.Runtime.InteropServices;
using System.Text;

public static class IsolatedShot {
    [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
    public struct STARTUPINFO {
        public int cb;
        public IntPtr lpReserved;
        public IntPtr lpDesktop;
        public IntPtr lpTitle;
        public int dwX, dwY, dwXSize, dwYSize, dwXCountChars, dwYCountChars, dwFillAttribute, dwFlags;
        public short wShowWindow, cbReserved2;
        public IntPtr lpReserved2, hStdInput, hStdOutput, hStdError;
    }

    [StructLayout(LayoutKind.Sequential)]
    public struct PROCESS_INFORMATION {
        public IntPtr hProcess, hThread;
        public int dwProcessId, dwThreadId;
    }

    [StructLayout(LayoutKind.Sequential)]
    public struct RECT { public int Left, Top, Right, Bottom; }

    [StructLayout(LayoutKind.Sequential)]
    public struct BITMAPINFOHEADER {
        public uint biSize;
        public int biWidth, biHeight;
        public ushort biPlanes, biBitCount;
        public uint biCompression, biSizeImage;
        public int biXPelsPerMeter, biYPelsPerMeter;
        public uint biClrUsed, biClrImportant;
    }

    public delegate bool EnumWindowsProc(IntPtr hwnd, IntPtr lParam);

    [DllImport("user32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    public static extern IntPtr CreateDesktop(string name, IntPtr device, IntPtr devmode, int flags, uint access, IntPtr sa);
    [DllImport("user32.dll", SetLastError = true)]
    public static extern bool CloseDesktop(IntPtr hDesk);
    [DllImport("user32.dll", SetLastError = true)]
    public static extern bool EnumDesktopWindows(IntPtr hDesk, EnumWindowsProc cb, IntPtr lParam);
    [DllImport("user32.dll")]
    public static extern uint GetWindowThreadProcessId(IntPtr hwnd, out uint pid);
    [DllImport("user32.dll")]
    public static extern bool IsWindowVisible(IntPtr hwnd);
    [DllImport("user32.dll")]
    public static extern bool GetWindowRect(IntPtr hwnd, out RECT rect);
    [DllImport("user32.dll")]
    public static extern bool PrintWindow(IntPtr hwnd, IntPtr hdc, uint flags);
    [DllImport("user32.dll")]
    public static extern IntPtr GetDC(IntPtr hwnd);
    [DllImport("user32.dll")]
    public static extern int ReleaseDC(IntPtr hwnd, IntPtr hdc);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)]
    public static extern int GetWindowText(IntPtr hwnd, StringBuilder text, int maxCount);
    [DllImport("user32.dll", SetLastError = true)]
    public static extern bool PostMessage(IntPtr hwnd, uint msg, IntPtr wParam, IntPtr lParam);
    [DllImport("gdi32.dll")]
    public static extern IntPtr CreateCompatibleDC(IntPtr hdc);
    [DllImport("gdi32.dll")]
    public static extern IntPtr CreateCompatibleBitmap(IntPtr hdc, int w, int h);
    [DllImport("gdi32.dll")]
    public static extern IntPtr SelectObject(IntPtr hdc, IntPtr obj);
    [DllImport("gdi32.dll")]
    public static extern bool DeleteObject(IntPtr obj);
    [DllImport("gdi32.dll")]
    public static extern bool DeleteDC(IntPtr hdc);
    [DllImport("gdi32.dll")]
    public static extern bool BitBlt(IntPtr dst, int x, int y, int w, int h, IntPtr src, int sx, int sy, uint rop);
    [DllImport("gdi32.dll")]
    public static extern int GetDIBits(IntPtr hdc, IntPtr hbm, uint start, uint lines, byte[] bits, ref BITMAPINFOHEADER bmi, uint usage);
    [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    public static extern bool CreateProcess(string app, StringBuilder cmd, IntPtr pa, IntPtr ta, bool inherit, uint flags, IntPtr env, string cwd, ref STARTUPINFO si, out PROCESS_INFORMATION pi);
    [DllImport("kernel32.dll", SetLastError = true)]
    public static extern uint WaitForSingleObject(IntPtr handle, uint ms);
    [DllImport("kernel32.dll", SetLastError = true)]
    public static extern bool TerminateProcess(IntPtr handle, uint code);
    [DllImport("kernel32.dll", SetLastError = true)]
    public static extern bool CloseHandle(IntPtr handle);
    [DllImport("kernel32.dll")]
    public static extern void Sleep(uint ms);
    [DllImport("user32.dll")]
    public static extern IntPtr SetThreadDpiAwarenessContext(IntPtr ctx);

    public static string Capture(string exe, string appArgs, string outBmp, string deskName) {
        SetThreadDpiAwarenessContext(new IntPtr(-4));
        IntPtr desk = CreateDesktop(deskName, IntPtr.Zero, IntPtr.Zero, 0, 0x10000000, IntPtr.Zero);
        if (desk == IntPtr.Zero) return "CreateDesktop failed: " + Marshal.GetLastWin32Error();
        IntPtr deskNamePtr = Marshal.StringToHGlobalUni(deskName);
        var si = new STARTUPINFO();
        si.cb = Marshal.SizeOf(typeof(STARTUPINFO));
        si.lpDesktop = deskNamePtr;
        var pi = new PROCESS_INFORMATION();
        string cmd = "\"" + exe + "\"";
        if (!string.IsNullOrEmpty(appArgs)) cmd += " " + appArgs;
        var sb = new StringBuilder(cmd, 2048);
        bool ok = CreateProcess(null, sb, IntPtr.Zero, IntPtr.Zero, false, 0x00000400, IntPtr.Zero, Path.GetDirectoryName(exe), ref si, out pi);
        Marshal.FreeHGlobal(deskNamePtr);
        if (!ok) {
            int err = Marshal.GetLastWin32Error();
            CloseDesktop(desk);
            return "CreateProcess failed: " + err;
        }
        IntPtr hwnd = IntPtr.Zero;
        for (int i = 0; i < 60 && hwnd == IntPtr.Zero; i++) {
            Sleep(150);
            EnumDesktopWindows(desk, (h, l) => {
                uint pid;
                GetWindowThreadProcessId(h, out pid);
                if (pid == (uint)pi.dwProcessId && IsWindowVisible(h)) {
                    var title = new StringBuilder(256);
                    GetWindowText(h, title, 256);
                    if (title.Length > 0) { hwnd = h; return false; }
                }
                return true;
            }, IntPtr.Zero);
        }
        if (hwnd == IntPtr.Zero) {
            TerminateProcess(pi.hProcess, 1);
            CloseHandle(pi.hThread); CloseHandle(pi.hProcess); CloseDesktop(desk);
            return "window not found";
        }
        Sleep(3000);
        RECT r;
        GetWindowRect(hwnd, out r);
        int w = Math.Max(1, r.Right - r.Left);
        int hgt = Math.Max(1, r.Bottom - r.Top);
        IntPtr wdc = GetDC(hwnd);
        IntPtr mem = CreateCompatibleDC(wdc);
        IntPtr hbm = CreateCompatibleBitmap(wdc, w, hgt);
        IntPtr old = SelectObject(mem, hbm);
        bool printed = PrintWindow(hwnd, mem, 2);
        if (!printed) BitBlt(mem, 0, 0, w, hgt, wdc, 0, 0, 0x00CC0020);
        var bmi = new BITMAPINFOHEADER();
        bmi.biSize = (uint)Marshal.SizeOf(typeof(BITMAPINFOHEADER));
        bmi.biWidth = w;
        bmi.biHeight = hgt;
        bmi.biPlanes = 1;
        bmi.biBitCount = 32;
        bmi.biCompression = 0;
        int stride = w * 4;
        byte[] pixels = new byte[stride * hgt];
        GetDIBits(mem, hbm, 0, (uint)hgt, pixels, ref bmi, 0);
        SelectObject(mem, old);
        DeleteObject(hbm); DeleteDC(mem); ReleaseDC(hwnd, wdc);
        using (var fs = new FileStream(outBmp, FileMode.Create, FileAccess.Write)) {
            using (var bw = new BinaryWriter(fs)) {
                bw.Write((byte)'B'); bw.Write((byte)'M');
                bw.Write((uint)(14 + 40 + pixels.Length));
                bw.Write((uint)0); bw.Write((uint)(14 + 40));
                bw.Write((uint)40); bw.Write(w); bw.Write(hgt);
                bw.Write((ushort)1); bw.Write((ushort)32);
                bw.Write((uint)0); bw.Write((uint)pixels.Length);
                bw.Write(0); bw.Write(0); bw.Write((uint)0); bw.Write((uint)0);
                bw.Write(pixels);
            }
        }
        PostMessage(hwnd, 0x0010, IntPtr.Zero, IntPtr.Zero);
        uint wait = WaitForSingleObject(pi.hProcess, 2500);
        if (wait != 0) TerminateProcess(pi.hProcess, 0);
        Sleep(200);
        CloseHandle(pi.hThread); CloseHandle(pi.hProcess); CloseDesktop(desk);
        return "ok " + w + "x" + hgt;
    }
}
'@

$bmpPath = [IO.Path]::ChangeExtension($OutPng, '.bmp')
$result = [IsolatedShot]::Capture($Exe, $AppArgs, $bmpPath, $DesktopName)
Write-Output $result
if (-not $result.StartsWith('ok')) { exit 1 }
$img = [System.Drawing.Image]::FromFile($bmpPath)
$img.Save($OutPng, [System.Drawing.Imaging.ImageFormat]::Png)
$img.Dispose()
Remove-Item -LiteralPath $bmpPath -Force