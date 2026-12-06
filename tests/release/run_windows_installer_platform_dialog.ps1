[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$FixturePath,
    [Parameter(Mandatory)][string]$EvidenceRoot
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
$root = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..\..'))
$runs = Join-Path $root '.tmp\managed-runs'
$fixture = [IO.Path]::GetFullPath($FixturePath, $root)
$evidence = [IO.Path]::GetFullPath($EvidenceRoot, $root)
$scratch = [IO.Path]::GetFullPath($env:YICHEN_ARTIFACT_OUTPUT)
$fixtureRelative = [IO.Path]::GetRelativePath($runs, $fixture)
if ($fixtureRelative -cnotmatch '^[0-9a-f]{32}\\scratch\\platform-gate\\win10\.exe$' -or
    [IO.Path]::GetRelativePath($runs, $scratch) -cnotmatch '^[0-9a-f]{32}\\scratch$' -or
    -not $evidence.StartsWith((Join-Path $root '.validation\'), [StringComparison]::OrdinalIgnoreCase) -or
    (Test-Path -LiteralPath $evidence) -or $scratch.Contains('"')) {
    throw 'Use artifacts:run, its own earlier win10.exe fixture, and a new .validation evidence directory.'
}
foreach ($path in @($fixture, $scratch, [IO.Path]::GetDirectoryName($evidence))) {
    $cursor = $path
    while ($cursor) {
        if ((Get-Item -LiteralPath $cursor -Force).Attributes -band [IO.FileAttributes]::ReparsePoint) {
            throw 'Fixture, scratch, and evidence paths must not traverse reparse points.'
        }
        $cursor = [IO.Path]::GetDirectoryName($cursor)
    }
}
$image = Get-Item -LiteralPath $fixture
if ($image.Length -gt 256KB -or $image.VersionInfo.ProductVersion -cne '0.2.1') {
    throw 'Not the minimal 0.2.1 compiler fixture.'
}

Add-Type -TypeDefinition @'
using System;
using System.Collections.Generic;
using System.ComponentModel;
using System.Diagnostics;
using System.IO;
using System.Runtime.InteropServices;
using System.Text;
using System.Threading;

public static class SetupPlatformDialogFixture {
    delegate bool WindowCallback(IntPtr hwnd, IntPtr parameter);
    [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
    struct Startup {
        public int size;
        public string reserved, desktop, title;
        public uint x, y, xSize, ySize, xChars, yChars, fill, flags;
        public ushort show, reservedSize;
        public IntPtr reservedData, input, output, error;
    }
    [StructLayout(LayoutKind.Sequential)] struct Child {
        public IntPtr process, thread;
        public uint pid, tid;
    }
    [DllImport("user32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    static extern IntPtr CreateDesktop(string name, IntPtr device, IntPtr mode, uint flags, uint access, IntPtr security);
    [DllImport("user32.dll", SetLastError = true)] static extern bool CloseDesktop(IntPtr desktop);
    [DllImport("user32.dll", SetLastError = true)] static extern bool SetThreadDesktop(IntPtr desktop);
    [DllImport("user32.dll")] static extern IntPtr GetProcessWindowStation();
    [DllImport("user32.dll")] static extern IntPtr GetThreadDesktop(uint tid);
    [DllImport("user32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    static extern bool GetUserObjectInformation(IntPtr handle, int index, StringBuilder value, uint length, out uint needed);
    [DllImport("user32.dll", SetLastError = true)]
    static extern bool EnumDesktopWindows(IntPtr desktop, WindowCallback callback, IntPtr parameter);
    [DllImport("user32.dll")] static extern bool EnumChildWindows(IntPtr parent, WindowCallback callback, IntPtr parameter);
    [DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr window, out uint process);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)]
    static extern int GetClassName(IntPtr window, StringBuilder value, int length);
    [DllImport("user32.dll")] static extern IntPtr GetDlgItem(IntPtr window, int id);
    [DllImport("user32.dll")] static extern int GetDlgCtrlID(IntPtr window);
    [DllImport("user32.dll")] static extern bool IsWindowVisible(IntPtr window);
    [DllImport("user32.dll")] static extern bool IsWindowEnabled(IntPtr window);
    [DllImport("user32.dll", EntryPoint = "SendMessageTimeoutW", SetLastError = true)]
    static extern IntPtr SendCommand(IntPtr window, uint message, IntPtr wparam, IntPtr lparam, uint flags, uint timeout, out IntPtr result);
    [DllImport("user32.dll", EntryPoint = "SendMessageTimeoutW", CharSet = CharSet.Unicode)]
    static extern IntPtr ReadText(IntPtr window, uint message, IntPtr wparam, StringBuilder value, uint flags, uint timeout, out IntPtr result);
    [DllImport("kernel32.dll")] static extern uint GetCurrentThreadId();
    [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    static extern bool CreateProcess(string executable, StringBuilder command, IntPtr processSecurity, IntPtr threadSecurity,
        bool inherit, uint creationFlags, IntPtr environment, string directory, ref Startup startup, out Child child);
    [DllImport("kernel32.dll")] static extern uint WaitForSingleObject(IntPtr handle, uint milliseconds);
    [DllImport("kernel32.dll", SetLastError = true)] static extern bool GetExitCodeProcess(IntPtr process, out uint exit);
    [DllImport("kernel32.dll")] static extern bool TerminateProcess(IntPtr process, uint exit);
    [DllImport("kernel32.dll")] static extern bool CloseHandle(IntPtr handle);

    static string ObjectName(IntPtr handle) {
        var text = new StringBuilder(512);
        if (handle == IntPtr.Zero || !GetUserObjectInformation(handle, 2, text, 1024, out _)) return null;
        return text.ToString();
    }
    static string Class(IntPtr window) {
        var text = new StringBuilder(128);
        GetClassName(window, text, text.Capacity);
        return text.ToString();
    }
    static string Text(IntPtr window) {
        var text = new StringBuilder(4096);
        ReadText(window, 0x000D, (IntPtr)text.Capacity, text, 2, 500, out _);
        return text.ToString();
    }
    public static Dictionary<string, object> Run(string fixture, string scratch, string phrase, string assurance) {
        var result = new Dictionary<string, object>();
        var name = "Yichen-Setup-Private-" + Guid.NewGuid().ToString("N");
        var station = ObjectName(GetProcessWindowStation());
        if (station == null) throw new InvalidOperationException("Cannot identify the process window station.");
        // The handle does not have DESKTOP_SWITCHDESKTOP access and is not inheritable.
        IntPtr desktop = CreateDesktop(name, IntPtr.Zero, IntPtr.Zero, 0, 0xC3, IntPtr.Zero);
        if (desktop == IntPtr.Zero) throw new Win32Exception(Marshal.GetLastWin32Error(), "Cannot create a private desktop.");
        result["window_station"] = station;
        result["private_desktop"] = name;
        var worker = new Thread(() => {
            Child child = default;
            try {
                if (!SetThreadDesktop(desktop) || ObjectName(GetThreadDesktop(GetCurrentThreadId())) != name)
                    throw new InvalidOperationException("The observer could not attach to the private desktop.");
                result["observer_desktop_verified"] = true;
                var startup = new Startup { size = Marshal.SizeOf<Startup>(), desktop = station + "\\" + name };
                var diagnostic = Path.Combine(scratch, "diagnostic.ini");
                var fresh = Path.Combine(scratch, "never-installed");
                var command = new StringBuilder("\"" + fixture + "\" /DIAGNOSTIC=\"" + diagnostic + "\" /D=" + fresh);
                if (!CreateProcess(fixture, command, IntPtr.Zero, IntPtr.Zero, false, 0x08000000,
                                   IntPtr.Zero, scratch, ref startup, out child))
                    throw new Win32Exception(Marshal.GetLastWin32Error(), "Cannot launch the inert installer.");
                result["pid"] = child.pid;
                var windows = new SortedSet<string>();
                result["owned_window_classes"] = windows;
                IntPtr dialog = IntPtr.Zero;
                IntPtr button = IntPtr.Zero;
                string body = null;
                var elapsed = Stopwatch.StartNew();
                while (elapsed.ElapsedMilliseconds < 8000 && WaitForSingleObject(child.process, 0) == 0x102) {
                    uint pid = child.pid;
                    bool enumerated = EnumDesktopWindows(desktop, (window, parameter) => {
                        if (dialog != IntPtr.Zero) return true;
                        GetWindowThreadProcessId(window, out uint owner);
                        if (owner != pid) return true;
                        var kind = Class(window);
                        windows.Add(kind);
                        if (kind != "#32770") return true;
                        var text = new StringBuilder();
                        var controls = new List<object>();
                        var buttons = new List<IntPtr>();
                        EnumChildWindows(window, (control, ignored) => {
                            string controlClass = Class(control), controlText = Text(control);
                            bool visible = IsWindowVisible(control);
                            controls.Add(new { kind = controlClass, id = GetDlgCtrlID(control), text = controlText, visible });
                            if (controlClass == "Static" && visible) text.AppendLine(controlText);
                            if (controlClass == "Button" && visible && IsWindowEnabled(control)) buttons.Add(control);
                            return true;
                        }, IntPtr.Zero);
                        body = text.ToString().Trim();
                        result["last_owned_dialog_caption"] = Text(window);
                        result["last_owned_dialog_text"] = body;
                        result["last_owned_dialog_controls"] = controls;
                        result["dialog_visible_flag"] = IsWindowVisible(window);
                        if (body.Contains(phrase) && body.Contains(assurance) && buttons.Count == 1) {
                            dialog = window;
                            button = buttons[0];
                        }
                        return true;
                    }, IntPtr.Zero);
                    if (!enumerated) result["enum_win32_error"] = Marshal.GetLastWin32Error();
                    if (dialog != IntPtr.Zero) break;
                    Thread.Sleep(70);
                }
                if (dialog == IntPtr.Zero) throw new InvalidOperationException("The native Chinese denial was not observed on the private desktop.");
                // The exact native process window came from enumeration of our private desktop handle.
                result["dialog_desktop_verified"] = true;
                result["dialog_caption"] = Text(dialog);
                result["dialog_body"] = body;
                result["button"] = Text(button);
                int controlId = GetDlgCtrlID(button);
                result["button_control_id"] = controlId;
                if (controlId <= 0 || GetDlgItem(dialog, controlId) != button)
                    throw new InvalidOperationException("Cannot bind the unique confirmation control.");
                // The OS may give its only confirmation button an ID other than IDOK.
                result["confirmations_sent"] = 1;
                bool delivered = SendCommand(dialog, 0x0111, (IntPtr)controlId, button, 2, 1500, out _) != IntPtr.Zero;
                result["command_delivered"] = delivered;
                if (!delivered) result["command_win32_error"] = Marshal.GetLastWin32Error();
                if (WaitForSingleObject(child.process, 5000) != 0)
                    throw new InvalidOperationException("The installer did not close after its one confirmation.");
                if (!GetExitCodeProcess(child.process, out uint exit))
                    throw new Win32Exception(Marshal.GetLastWin32Error(), "Cannot read the installer exit status.");
                result["exit_code"] = exit;
                result["diagnostic_created"] = File.Exists(diagnostic);
                result["install_created"] = Directory.Exists(fresh);
                result["passed"] = delivered && exit == 50 && !File.Exists(diagnostic) && !Directory.Exists(fresh);
            } catch (Exception error) {
                result["failure"] = error.Message;
                result["passed"] = false;
            } finally {
                if (child.process != IntPtr.Zero) {
                    if (WaitForSingleObject(child.process, 0) == 0x102) {
                        result["owned_fixture_terminated"] = TerminateProcess(child.process, 1);
                        WaitForSingleObject(child.process, 2000);
                    }
                    CloseHandle(child.thread);
                    CloseHandle(child.process);
                }
            }
        });
        worker.IsBackground = true;
        worker.Start();
        if (!worker.Join(25000)) throw new TimeoutException("Private desktop controller did not finish.");
        result["desktop_closed"] = CloseDesktop(desktop);
        return result;
    }
}
'@

[void][IO.Directory]::CreateDirectory($evidence)
$working = Join-Path $scratch 'platform-dialog'
[void][IO.Directory]::CreateDirectory($working)
$result = [SetupPlatformDialogFixture]::Run($fixture, $working,
    '易辰 0.2.1 仅支持 Windows 11（x64）', '现有程序和数据未更改')
$result['fixture_source'] = '0.2.1 NSIS minimal archive wrapper; Win10 host facts substituted at compile time'
$result['fixture_sha256'] = (Get-FileHash -LiteralPath $fixture -Algorithm SHA256).Hash.ToLowerInvariant()
$path = Join-Path $evidence 'dialog.json'
[IO.File]::WriteAllText($path, ($result | ConvertTo-Json -Depth 8))
Write-Output "Dialog evidence: $path"
if (-not $result['passed']) { throw "Installer dialog not verified: $($result['failure'])" }
