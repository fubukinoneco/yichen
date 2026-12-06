[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$CompilerPath,
    [Parameter(Mandatory)][string]$EvidenceRoot,
    [switch]$RunIsolated,
    [ValidateSet('all', 'remaining', 'result_pages', 'fresh_contract', 'update_navigation', 'platform_gate')][string]$Cases = 'all'
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
$root = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..\..'))
$evidence = [IO.Path]::GetFullPath($EvidenceRoot, $root)
if (-not $evidence.StartsWith((Join-Path $root '.validation\'), [StringComparison]::OrdinalIgnoreCase) -or
    (Test-Path -LiteralPath $evidence) -or $evidence.IndexOfAny([char[]]'$"') -ge 0) {
    throw 'The fixture requires a new ordinary directory under this checkout .validation.'
}
$cursor = [IO.Path]::GetDirectoryName($evidence)
while ($cursor) {
    if ((Get-Item -LiteralPath $cursor -Force).Attributes -band [IO.FileAttributes]::ReparsePoint) {
        throw 'Fixture evidence must not traverse a reparse point.'
    }
    $cursor = [IO.Path]::GetDirectoryName($cursor)
}
[void][IO.Directory]::CreateDirectory($evidence)
$events = [Collections.Generic.List[object]]::new()
$owned = [Collections.Generic.List[Diagnostics.Process]]::new()

Add-Type -TypeDefinition @'
using System;
using System.Collections.Generic;
using System.IO;
using System.Runtime.InteropServices;
using System.Text;
public static class InstallerFixtureWindow {
    public delegate bool EnumProc(IntPtr window, IntPtr parameter);
    public static IntPtr Desktop;
    public static string DesktopName;
    [DllImport("user32.dll", CharSet=CharSet.Unicode, SetLastError=true)] public static extern IntPtr CreateDesktop(string name, IntPtr device, IntPtr mode, uint flags, uint access, IntPtr security);
    [DllImport("user32.dll")] public static extern bool CloseDesktop(IntPtr desktop);
    [DllImport("user32.dll")] public static extern bool EnumDesktopWindows(IntPtr desktop, EnumProc callback, IntPtr parameter);
    [DllImport("user32.dll")] public static extern bool EnumChildWindows(IntPtr parent, EnumProc callback, IntPtr parameter);
    [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr window, out uint process);
    [DllImport("user32.dll")] public static extern IntPtr GetDlgItem(IntPtr parent, int id);
    [DllImport("user32.dll")] public static extern IntPtr GetParent(IntPtr window);
    [DllImport("user32.dll")] public static extern int GetDlgCtrlID(IntPtr window);
    [DllImport("user32.dll")] public static extern bool IsWindowEnabled(IntPtr window);
    [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr window);
    [DllImport("user32.dll")] public static extern int GetWindowLong(IntPtr window, int index);
    [DllImport("user32.dll", CharSet=CharSet.Unicode)] public static extern int GetWindowText(IntPtr window, StringBuilder text, int count);
    [DllImport("user32.dll", CharSet=CharSet.Unicode)] public static extern int GetClassName(IntPtr window, StringBuilder text, int count);
    [DllImport("user32.dll")] public static extern bool PostMessage(IntPtr window, uint message, IntPtr wparam, IntPtr lparam);
    [DllImport("user32.dll", CharSet=CharSet.Unicode)] public static extern IntPtr SendMessageTimeout(IntPtr window, uint message, IntPtr wparam, IntPtr lparam, uint flags, uint timeout, out IntPtr result);
    [DllImport("user32.dll", CharSet=CharSet.Unicode, EntryPoint="SendMessageTimeoutW")] public static extern IntPtr SetText(IntPtr window, uint message, IntPtr wparam, string text, uint flags, uint timeout, out IntPtr result);
    [DllImport("user32.dll", CharSet=CharSet.Unicode, EntryPoint="SendMessageTimeoutW")] public static extern IntPtr ReadText(IntPtr window, uint message, IntPtr wparam, StringBuilder text, uint flags, uint timeout, out IntPtr result);
    [StructLayout(LayoutKind.Sequential, CharSet=CharSet.Unicode)] public struct Startup {
        public int cb; public string reserved; public string desktop; public string title;
        public uint x,y,xSize,ySize,xChars,yChars,fill,flags; public ushort show,reservedSize;
        public IntPtr reservedData,input,output,error;
    }
    [StructLayout(LayoutKind.Sequential)] public struct ProcessInfo { public IntPtr process,thread; public uint pid,tid; }
    [DllImport("kernel32.dll", CharSet=CharSet.Unicode, SetLastError=true)] public static extern bool CreateProcess(string application, StringBuilder command, IntPtr processSecurity, IntPtr threadSecurity, bool inherit, uint flags, IntPtr environment, string directory, ref Startup startup, out ProcessInfo process);
    [DllImport("kernel32.dll")] public static extern bool CloseHandle(IntPtr handle);
    public static System.Diagnostics.Process StartIsolated(string executable, string arguments) {
        if(Desktop==IntPtr.Zero) throw new InvalidOperationException("An isolated desktop is required; no visible fallback is allowed.");
        var startup=new Startup(); startup.cb=Marshal.SizeOf(startup); startup.desktop="winsta0\\"+DesktopName;
        var command=new StringBuilder("\""+executable+"\" "+arguments); ProcessInfo process;
        if(!CreateProcess(executable,command,IntPtr.Zero,IntPtr.Zero,false,0x08000000,IntPtr.Zero,System.IO.Path.GetDirectoryName(executable),ref startup,out process)) throw new System.ComponentModel.Win32Exception(Marshal.GetLastWin32Error());
        try {
            var owned=System.Diagnostics.Process.GetProcessById((int)process.pid);
            var lifetime=owned.Handle;
            return owned;
        } finally { CloseHandle(process.thread); CloseHandle(process.process); }
    }
    public static string Text(IntPtr window) { var b = new StringBuilder(16384); IntPtr result; ReadText(window,13,(IntPtr)b.Capacity,b,2,500,out result); return b.ToString(); }
    public static string Class(IntPtr window) { var b = new StringBuilder(128); GetClassName(window,b,b.Capacity); return b.ToString(); }
    public static IntPtr Find(uint pid) {
        IntPtr found=IntPtr.Zero;
        if(Desktop==IntPtr.Zero) throw new InvalidOperationException("Only isolated desktop windows may be inspected.");
        EnumDesktopWindows(Desktop,(w,p) => { uint id; GetWindowThreadProcessId(w,out id); if(id==pid && Class(w)=="#32770" && GetDlgItem(w,1)!=IntPtr.Zero && GetDlgItem(w,3)!=IntPtr.Zero) { found=w; return false; } return true; },IntPtr.Zero);
        return found;
    }
    public static bool ConfirmOwnedAbort(uint pid) {
        bool found=false;
        EnumDesktopWindows(Desktop,(w,p)=>{ uint id; GetWindowThreadProcessId(w,out id); var yes=GetDlgItem(w,6); if(id==pid && yes!=IntPtr.Zero) { PostMessage(w,0x111,(IntPtr)6,yes); found=true; return false; } return true; },IntPtr.Zero);
        return found;
    }
    public static IntPtr[] Children(IntPtr parent) {
        var list=new List<IntPtr>(); EnumChildWindows(parent,(w,p)=>{list.Add(w);return true;},IntPtr.Zero); return list.ToArray();
    }
}
public sealed class InstallerFixtureWrites : IDisposable {
    readonly FileSystemWatcher watcher;
    readonly List<string> names = new List<string>();
    public InstallerFixtureWrites(string path) {
        watcher = new FileSystemWatcher(path) {
            IncludeSubdirectories = true,
            NotifyFilter = NotifyFilters.FileName | NotifyFilters.DirectoryName | NotifyFilters.LastWrite | NotifyFilters.Size
        };
        watcher.Changed += (s,e) => Record("changed:" + e.Name);
        watcher.Created += (s,e) => Record("created:" + e.Name);
        watcher.Deleted += (s,e) => Record("deleted:" + e.Name);
        watcher.Renamed += (s,e) => { Record("renamed:" + e.OldName); Record("renamed:" + e.Name); };
        watcher.Error += (s,e) => Record("watcher_error: " + e.GetException().Message);
        watcher.EnableRaisingEvents = true;
    }
    void Record(string name) { lock(names) { if(!names.Contains(name)) names.Add(name); } }
    public string[] Read() { lock(names) { return names.ToArray(); } }
    public void Dispose() { watcher.Dispose(); }
}
'@

function Record([string]$Name, $Data) {
    $events.Add([ordered]@{ event = $Name; utc = [DateTime]::UtcNow.ToString('o'); data = $Data })
}
function Read-ObservedText([string]$Path) {
    $stream = [IO.FileStream]::new($Path, [IO.FileMode]::Open, [IO.FileAccess]::Read, [IO.FileShare]::ReadWrite)
    $reader = [IO.StreamReader]::new($stream)
    try { return $reader.ReadToEnd() } finally { $reader.Dispose() }
}
function Need([bool]$Value, [string]$Message) {
    if (-not $Value) { throw $Message }
}
function Compile([string]$Name, [string[]]$Definitions, [string]$Source) {
    $info = [Diagnostics.ProcessStartInfo]::new($CompilerPath)
    $info.UseShellExecute = $false
    $info.CreateNoWindow = $true
    $info.RedirectStandardOutput = $true
    $info.RedirectStandardError = $true
    foreach ($argument in (@('/NOCONFIG', '/INPUTCHARSET', 'UTF8', '/V3') + $Definitions + @($Source))) {
        $info.ArgumentList.Add($argument)
    }
    $process = [Diagnostics.Process]::Start($info)
    $stdout = $process.StandardOutput.ReadToEndAsync()
    $stderr = $process.StandardError.ReadToEndAsync()
    $process.WaitForExit()
    [IO.File]::WriteAllText((Join-Path $evidence "$Name.compile.stdout.log"), $stdout.GetAwaiter().GetResult())
    [IO.File]::WriteAllText((Join-Path $evidence "$Name.compile.stderr.log"), $stderr.GetAwaiter().GetResult())
    Need ($process.ExitCode -eq 0) "Fixture compiler failed: $Name"
    Record 'compiled' @{ name = $Name; exit = $process.ExitCode }
    $process.Dispose()
}
function Wait-For([scriptblock]$Condition, [string]$Description, [int]$Timeout = 15000) {
    $watch = [Diagnostics.Stopwatch]::StartNew()
    do {
        if (& $Condition) { return }
        Start-Sleep -Milliseconds 100
    } while ($watch.ElapsedMilliseconds -lt $Timeout)
    throw "Fixture timed out: $Description"
}
function Controls([IntPtr]$Window) {
    foreach ($handle in [InstallerFixtureWindow]::Children($Window)) {
        [pscustomobject]@{ Handle = $handle; Id = [InstallerFixtureWindow]::GetDlgCtrlID($handle)
            Class = [InstallerFixtureWindow]::Class($handle); Text = [InstallerFixtureWindow]::Text($handle)
            Visible = [InstallerFixtureWindow]::IsWindowVisible($handle) }
    }
}
function Has-Text([IntPtr]$Window, [string]$Text) {
    return @((Controls $Window) | Where-Object { $_.Text.Contains($Text) }).Count -gt 0
}
function Click-Next([IntPtr]$Window) {
    [void][InstallerFixtureWindow]::PostMessage($Window, 0x111, [IntPtr]1, [IntPtr]::Zero)
}
function Command-Count([string]$Command) {
    $path = Join-Path $evidence 'commands.txt'
    if (-not (Test-Path -LiteralPath $path)) { return 0 }
    return @((Read-ObservedText $path) -split '\r?\n' | Where-Object { $_ -ceq $Command }).Count
}
function Marker([string]$Name, [bool]$Present) {
    $path = Join-Path $evidence $Name
    if ($Present) { [IO.File]::WriteAllText($path, 'owned inert fixture marker') }
    elseif (Test-Path -LiteralPath $path) { Remove-Item -LiteralPath $path }
}
function Start-IsolatedDesktop {
    [InstallerFixtureWindow]::DesktopName = 'YichenInstallerFixture-' + [Guid]::NewGuid().ToString('N')
    [InstallerFixtureWindow]::Desktop = [InstallerFixtureWindow]::CreateDesktop([InstallerFixtureWindow]::DesktopName, [IntPtr]::Zero, [IntPtr]::Zero, 0, 0xCF, [IntPtr]::Zero)
    Need ([InstallerFixtureWindow]::Desktop -ne [IntPtr]::Zero) 'Could not create a private test desktop; no visible fallback is allowed.'
    Record 'isolated_desktop_created_never_switched' @{ name = [InstallerFixtureWindow]::DesktopName }
}
function Test-PlatformWrapper([string]$Output, [string]$Wrapper, [string]$HostCase, [string]$Mode, [int]$Expected) {
    $name = "$HostCase-$Mode-silent"
    $guarded = Join-Path $Output $name
    $data = Join-Path $guarded 'existing\Data'
    $target = Join-Path $guarded 'existing'
    $temp = Join-Path $guarded 'temp'
    [void][IO.Directory]::CreateDirectory($data)
    [void][IO.Directory]::CreateDirectory($temp)
    $sentinel = Join-Path $data 'profile.txt'
    [IO.File]::WriteAllText($sentinel, 'synthetic existing install data')
    $diagnostic = Join-Path $guarded 'diagnostic.ini'
    $arguments = '/S /DIAGNOSTIC="' + $diagnostic + '"'
    switch ($Mode) {
        'fresh' { $arguments += ' /D=' + (Join-Path $guarded 'fresh') }
        'update' { $arguments += ' /UPDATE /CONFIRMUPDATE /TARGET="' + $target + '" /BACKUP="' + (Join-Path $guarded 'backup') +
            '" /RECEIPT="' + (Join-Path $guarded 'receipt.json') + '" /RESULT="' + (Join-Path $guarded 'result.json') + '"' }
        'repair' { $arguments += ' /REPAIR /TARGET="' + $target + '"' }
    }
    $environment = @{}
    foreach ($variable in @('TEMP', 'TMP', 'PROCESSOR_ARCHITECTURE')) {
        $environment[$variable] = [Environment]::GetEnvironmentVariable($variable)
    }
    $watcher = [InstallerFixtureWrites]::new($guarded)
    try {
        [Environment]::SetEnvironmentVariable('TEMP', $temp)
        [Environment]::SetEnvironmentVariable('TMP', $temp)
        # An inherited process-architecture string must not be used as native hardware evidence.
        [Environment]::SetEnvironmentVariable('PROCESSOR_ARCHITECTURE', $(if ($HostCase -eq 'native_win11') { 'ARM64' } else { 'AMD64' }))
        $process = [InstallerFixtureWindow]::StartIsolated($Wrapper, $arguments)
        $owned.Add($process)
        Need ($process.WaitForExit(8000)) "$name did not exit without further input."
        Need ($process.ExitCode -eq $Expected) "$name expected exit $Expected, got $($process.ExitCode)."
        if ($Expected -eq 50) {
            # Directory LastWrite notices can arrive late from fixture setup or the stub TEMP probe.
            Start-Sleep -Milliseconds 150
            $changes = $watcher.Read()
            $probePath = 'temp\\ns[a-z][0-9A-F]+\.tmp'
            $unexpected = @($changes | Where-Object { $_ -cnotmatch "^(?:(?:created|changed|deleted):$probePath|changed:(?:temp|existing(?:\\Data)?))$" })
            Need ($unexpected.Count -eq 0) "$name wrote paths: $($unexpected -join ', ')."
            $created = @($changes | Where-Object { $_ -cmatch "^created:$probePath$" })
            Need ($created.Count -eq 1 -and $changes -ccontains ('deleted:' + $created[0].Substring(8))) "$name did not observe the expected transient NSIS TEMP probe."
            $members = @(Get-ChildItem -LiteralPath $guarded -Force -Recurse | ForEach-Object { [IO.Path]::GetRelativePath($guarded, $_.FullName) })
            Need (-not (Compare-Object @('existing', 'existing\Data', 'existing\Data\profile.txt', 'temp') $members)) "$name changed the guarded directory tree."
            Need ([IO.File]::ReadAllText($sentinel) -ceq 'synthetic existing install data') "$name changed existing data."
            Record 'unsupported_platform' @{ name = $name; exit = $process.ExitCode; filesystem_events = @($changes) }
        } else {
            Need ([IO.File]::ReadAllText($diagnostic).Contains('installer.invalid_options')) "$name did not proceed to the normal options handler."
            Record 'normal_initialization' @{ name = $name; exit = $process.ExitCode; next_step = 'installer.invalid_options' }
        }
    } finally {
        $watcher.Dispose()
        foreach ($variable in $environment.Keys) { [Environment]::SetEnvironmentVariable($variable, $environment[$variable]) }
    }
}
function Run-PlatformGate {
    $scratch = $env:YICHEN_ARTIFACT_OUTPUT
    Need ($scratch -and $scratch.StartsWith((Join-Path $root '.tmp\managed-runs\'), [StringComparison]::OrdinalIgnoreCase) -and
        (Test-Path -LiteralPath $scratch -PathType Container)) 'Use the artifacts:run wrapper for this fixture.'
    $output = Join-Path $scratch 'platform-gate'
    $compilerVersion = (& $CompilerPath '/VERSION' | Out-String).Trim()
    Need ($LASTEXITCODE -eq 0 -and $compilerVersion -ceq 'v3.13') 'The portable NSIS 3.13 compiler is required.'
    Record 'platform_fixture_compiler' @{ version = $compilerVersion }
    $sourceRoot = Join-Path $root 'tools\release'
    $source = Join-Path $sourceRoot 'windows-test-installer.nsi'
    $injected = Join-Path $output 'injected'
    $payload = Join-Path $output 'inert-payload'
    [void][IO.Directory]::CreateDirectory($injected)
    [void][IO.Directory]::CreateDirectory((Join-Path $payload 'runtime\maintenance'))
    [IO.File]::WriteAllText((Join-Path $payload 'runtime\maintenance\yichen-updater.exe'), 'inert test data; never executable')
    $descriptor = Join-Path $output 'inert-descriptor.json'
    [IO.File]::WriteAllText($descriptor, '{}')
    $common = @("/DPAYLOAD_ROOT=$payload", '/DPAYLOAD_INTERNAL=1', '/DPAYLOAD_PROGRAM_ARCHIVE=1',
        '/DPAYLOAD_BUILD_ID=bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb',
        '/DPAYLOAD_REQUIRED_BYTES=1048576', '/DPAYLOAD_REQUIRED_KIB=1024',
        "/DPAYLOAD_PROGRAM_DESCRIPTOR=$descriptor",
        '/DPAYLOAD_PROGRAM_DESCRIPTOR_SHA256=eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee')
    foreach ($file in @('windows-test-installer.nsi', 'windows-test-installer-contract.nsh')) {
        Copy-Item -LiteralPath (Join-Path $sourceRoot $file) -Destination $injected
    }
    $platform = 'windows-test-installer-platform.nsh'
    $gate = [IO.File]::ReadAllText((Join-Path $sourceRoot $platform))
    $pattern = [regex]'(?ms)^Function ReadSetupHostIdentity\r?\n.*?^FunctionEnd'
    Need ($pattern.Matches($gate).Count -eq 1) 'Expected exactly one replaceable Windows identity reader.'
    # Substitute the reader only in the isolated compiler input, never in the product.
    $fakeReader = @'
Function ReadSetupHostIdentity
  StrCpy $0 "${TEST_MAJOR}"
  StrCpy $1 "${TEST_MINOR}"
  StrCpy $2 "${TEST_BUILD}"
  StrCpy $3 "${TEST_PRODUCT}"
  StrCpy $4 "${TEST_MACHINE_BUILD}"
  StrCpy $5 "${TEST_MACHINE_ARCH}"
FunctionEnd
'@
    [IO.File]::WriteAllText((Join-Path $injected $platform), $pattern.Replace($gate, [Text.RegularExpressions.MatchEvaluator]{ param($match) $fakeReader }))
    $cases = [ordered]@{
        win10 = @('10', '0', '19045', '129', '19045', 'AMD64')
        below_floor = @('10', '0', '21999', '129', '21999', 'AMD64')
        build_floor = @('10', '0', '22000', '129', '22000', 'AMD64')
        server_2025 = @('10', '0', '26100', '131', '26100', 'AMD64')
        domain_controller = @('10', '0', '26100', '130', '26100', 'AMD64')
        arm64 = @('10', '0', '26200', '129', '26200', 'ARM64')
        x86 = @('10', '0', '26200', '1', '26200', 'x86')
        missing_arch = @('10', '0', '26200', '129', '26200', '')
        inconsistent_build = @('10', '0', '26200', '129', '19045', 'AMD64')
        other_major = @('11', '0', '26200', '129', '26200', 'AMD64')
        other_minor = @('10', '1', '26200', '129', '26200', 'AMD64')
    }
    $wrappers = @{}
    $names = @('native_win11', 'legacy_020') + @($cases.Keys)
    foreach ($name in $names) {
        $version = if ($name -eq 'legacy_020') { '0.2.0' } else { '0.2.1' }
        $wrapper = Join-Path $output "$name.exe"
        $platformFlag = if ($name -eq 'legacy_020') { 0 } else { 1 }
        $definitions = $common + @("/DOUTPUT_EXE=$wrapper", "/DPAYLOAD_VERSION=$version", "/DPAYLOAD_FILE_VERSION=$version.0",
            "/DPAYLOAD_REQUIRES_WINDOWS_11=$platformFlag")
        $inputSource = $source
        if ($cases.Contains($name) -or $name -eq 'legacy_020') {
            $inputSource = Join-Path $injected 'windows-test-installer.nsi'
        }
        if ($cases.Contains($name)) {
            $fields = @('MAJOR', 'MINOR', 'BUILD', 'PRODUCT', 'MACHINE_BUILD', 'MACHINE_ARCH')
            for ($i = 0; $i -lt $fields.Count; ++$i) { $definitions += "/DTEST_$($fields[$i])=$($cases[$name][$i])" }
        }
        Compile $name $definitions $inputSource
        $wrappers[$name] = $wrapper
    }
    if (-not $RunIsolated) {
        Record 'compiled_not_runtime_verified' @{ gui_started = $false; platform_gate_runtime_verified = $false }
        return
    }
    Start-IsolatedDesktop
    $os = Get-ItemProperty -LiteralPath 'HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion'
    $machine = Get-ItemProperty -LiteralPath 'HKLM:\SYSTEM\CurrentControlSet\Control\Session Manager\Environment'
    Record 'actual_host' @{ major = $os.CurrentMajorVersionNumber; minor = $os.CurrentMinorVersionNumber; build = $os.CurrentBuildNumber
        installation_type = $os.InstallationType; architecture = $machine.PROCESSOR_ARCHITECTURE; scope = 'host not simulated' }
    foreach ($name in @('native_win11', 'legacy_020', 'build_floor')) {
        Test-PlatformWrapper $output $wrappers[$name] $name 'repair' 2
    }
    foreach ($name in $cases.Keys | Where-Object { $_ -ne 'build_floor' }) {
        foreach ($mode in $(if ($name -in @('win10', 'server_2025')) { @('fresh', 'update', 'repair') } else { @('fresh') })) {
            Test-PlatformWrapper $output $wrappers[$name] $name $mode 50
        }
    }
    Record 'platform_gate_passed' @{ phase = 'silent'; payload = 'inert archive wrapper'; cases = @($names); interactive_ui_verified = $false }
}
function Start-Wrapper([string]$Name, [bool]$Update) {
    $diagnostic = Join-Path $evidence "$Name.diagnostic.ini"
    $arguments = '/DIAGNOSTIC="' + $diagnostic + '"'
    if ($Update) { $arguments += ' /UPDATE' }
    else { $arguments += ' /D=' + (Join-Path $evidence 'fresh-never-published') }
    $process = [InstallerFixtureWindow]::StartIsolated((Join-Path $evidence 'wrapper.exe'), $arguments)
    $owned.Add($process)
    Record 'owned_process_created' @{ case = $Name; pid = $process.Id; expected_exe = (Join-Path $evidence 'wrapper.exe') }
    Wait-For { $process.Refresh(); $process.Path -ieq (Join-Path $evidence 'wrapper.exe') } 'owned executable identity after loader initialization' 5000
    Wait-For { [InstallerFixtureWindow]::Find($process.Id) -ne [IntPtr]::Zero } "$Name main window"
    $window = [InstallerFixtureWindow]::Find($process.Id)
    Wait-For { @((Controls $window) | Where-Object { $_.Visible -and $_.Text -eq '选择操作' }).Count -eq 1 } "$Name initial page ready"
    Record 'owned_window' @{ case = $Name; pid = $process.Id; window = $window.ToInt64() }
    return @{ Process = $process; Window = $window; Diagnostic = $diagnostic }
}
function Responsive([IntPtr]$Window, [string]$Stage, [string]$Name) {
    Need (Has-Text $Window $Stage) "$Name did not show the real wrapper stage: $Stage"
    $latencies = @()
    for ($index = 0; $index -lt 3; $index++) {
        $result = [IntPtr]::Zero
        $watch = [Diagnostics.Stopwatch]::StartNew()
        $success = [InstallerFixtureWindow]::SendMessageTimeout($Window, 0, [IntPtr]::Zero, [IntPtr]::Zero, 2, 500, [ref]$result)
        Need ($success -ne [IntPtr]::Zero) "$Name UI did not answer WM_NULL within 500 ms."
        $latencies += $watch.Elapsed.TotalMilliseconds
        Start-Sleep -Milliseconds 60
    }
    foreach ($id in @(1, 2, 3)) {
        Need (-not [InstallerFixtureWindow]::IsWindowEnabled([InstallerFixtureWindow]::GetDlgItem($Window, $id))) "$Name enabled a transaction navigation/cancel button."
    }
    $bar = @((Controls $Window) | Where-Object { $_.Class -eq 'msctls_progress32' })
    Need ($bar.Count -eq 1) "$Name must have exactly one native progress bar."
    Need (([InstallerFixtureWindow]::GetWindowLong($bar[0].Handle, -16) -band 8) -ne 0) "$Name displayed a script-instruction percentage, not marquee."
    Need (-not (Has-Text $Window 'Please wait while Setup is loading')) "$Name retained the overlapping Banner resource text."
    Record 'responsive_while_helper_running' @{ case = $Name; phase = $Stage; wm_null_ms = $latencies; marquee = $true; navigation_disabled = $true }
}
function Enter-UpdateTarget($Case) {
    Click-Next $Case.Window
    Wait-For { Has-Text $Case.Window '已有安装目录' } 'update target page'
    Need (-not (Has-Text $Case.Window '独立备份')) 'The old independent backup picker is still present.'
    $edit = @((Controls $Case.Window) | Where-Object { $_.Class -eq 'Edit' })
    Need ($edit.Count -eq 1) 'Only the installation target may be entered on the update page.'
    $result = [IntPtr]::Zero
    $success = [InstallerFixtureWindow]::SetText($edit[0].Handle, 0xC, [IntPtr]::Zero, (Join-Path $evidence 'owned-target'), 2, 500, [ref]$result)
    Need ($success -ne [IntPtr]::Zero) 'Could not set the owned fixture target.'
    Click-Next $Case.Window
}
function Finish-Case($Case, [string]$Title, [int]$Exit) {
    Wait-For { (Has-Text $Case.Window $Title) -and (Has-Text $Case.Window '诊断详情') } "$Title concise result page"
    $controls = @(Controls $Case.Window)
    $details = @($controls | Where-Object { $_.Text -eq '诊断详情' })[0]
    $summary = @($controls | Where-Object { $_.Class -eq 'Edit' })[0]
    Need (-not [InstallerFixtureWindow]::IsWindowVisible($summary.Handle)) 'Technical details are visible by default.'
    Need ([InstallerFixtureWindow]::Text([InstallerFixtureWindow]::GetDlgItem($Case.Window, 1)) -eq '完成') 'The main completion button is not concise.'
    foreach ($control in $controls | Where-Object Visible) {
        Need (-not ($control.Text -match 'phase：|session：|journal：|active build：|退出码：')) 'The default result exposes technical fields.'
    }
    if ($Title -eq '更新成功') { Need (Has-Text $Case.Window '受保护的数据与本次恢复点已保留。') 'Successful update lost its concise recovery-point message.' }
    [void][InstallerFixtureWindow]::PostMessage([InstallerFixtureWindow]::GetParent($details.Handle), 0x111, [IntPtr]$details.Id, $details.Handle)
    Wait-For { [InstallerFixtureWindow]::IsWindowVisible($summary.Handle) } 'opt-in diagnostic details'
    Need ([InstallerFixtureWindow]::Text($summary.Handle).Contains("退出码：$Exit")) 'Expanded diagnostics lost the real business exit.'
    if ($Title -eq '更新未执行') {
        foreach ($emptyField in @('phase：', 'session：', 'journal：', '本次恢复点状态', '旧备份替换', '恢复状态：')) {
            Need (-not (Has-Text $Case.Window $emptyField)) 'A preparation rejection displayed empty transaction fields.'
        }
    }
    Need (-not [InstallerFixtureWindow]::IsWindowEnabled([InstallerFixtureWindow]::GetDlgItem($Case.Window, 3))) 'A completed attempt can be replayed with Back.'
    [void][InstallerFixtureWindow]::PostMessage([InstallerFixtureWindow]::GetParent($details.Handle), 0x111, [IntPtr]$details.Id, $details.Handle)
    Wait-For { -not [InstallerFixtureWindow]::IsWindowVisible($summary.Handle) } 'diagnostic details collapsed'
    Record 'compact_result_with_optional_details' @{ title = $Title; main_button = '完成'; default_technical_fields = $false; expanded_exit = $Exit }
    Click-Next $Case.Window
    Need ($Case.Process.WaitForExit(5000)) 'The owned fixture did not exit naturally.'
    Need ($Case.Process.ExitCode -eq $Exit) "Unexpected fixture business exit: $($Case.Process.ExitCode)"
    $diagnostic = [IO.File]::ReadAllText($Case.Diagnostic)
    Need ($diagnostic.Contains("business_exit=$Exit")) 'The preparation stage finalized the wrong business exit.'
    Record 'natural_exit' @{ exit = $Case.Process.ExitCode; title = $Title; diagnostic_complete = $diagnostic.Contains('complete=true') }
}

$failure = $null
try {
    if ($Cases -eq 'platform_gate') {
        Run-PlatformGate
        Write-Output "Installer platform fixture complete: $evidence"
        return
    }
    $payload = Join-Path $evidence 'inert-payload'
    [void][IO.Directory]::CreateDirectory((Join-Path $payload 'runtime\maintenance'))
    [void][IO.Directory]::CreateDirectory((Join-Path $evidence 'owned-target'))
    Compile 'helper' @("/DOUTPUT_EXE=$(Join-Path $payload 'runtime\maintenance\yichen-updater.exe')", "/DEVIDENCE_ROOT=$evidence") (Join-Path $PSScriptRoot 'fixtures\windows-installer-ui-helper.nsi')
    $definitions = @("/DOUTPUT_EXE=$(Join-Path $evidence 'wrapper.exe')", "/DPAYLOAD_ROOT=$payload",
        '/DPAYLOAD_BUILD_ID=bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb',
        '/DPAYLOAD_REQUIRED_BYTES=1048576', '/DPAYLOAD_REQUIRED_KIB=1024', '/DPAYLOAD_CPU_DATA=1',
        '/DPAYLOAD_CPU_DATA_SHA256=dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd', '/DPAYLOAD_CPU_DATA_LENGTH=1')
    Compile 'wrapper' $definitions (Join-Path $root 'tools\release\windows-test-installer.nsi')
    [IO.File]::WriteAllText((Join-Path $evidence 'wrapper.exe.cpu-data.zip'), 'inert synthetic archive marker; not a product archive')
    $contractEvidence = Join-Path $evidence 'contract'
    [void][IO.Directory]::CreateDirectory($contractEvidence)
    Compile 'contract' @("/DOUTPUT_EXE=$(Join-Path $evidence 'contract.exe')", "/DEVIDENCE_ROOT=$contractEvidence",
        "/DCONTRACT_INCLUDE=$(Join-Path $root 'tools\release\windows-test-installer-contract.nsh')") (Join-Path $PSScriptRoot 'fixtures\windows-installer-contract.nsi')
    if (-not $RunIsolated) {
        # Compile the archive-only fresh/update/repair branches without asserting a real archive or helper capability.
        $inertDescriptor = Join-Path $evidence 'inert-program-descriptor.json'
        [IO.File]::WriteAllText($inertDescriptor, '{}')
        $archiveDefinitions = @("/DOUTPUT_EXE=$(Join-Path $evidence 'archive-wrapper.exe')", "/DPAYLOAD_ROOT=$payload",
            '/DPAYLOAD_BUILD_ID=bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb',
            '/DPAYLOAD_REQUIRED_BYTES=1048576', '/DPAYLOAD_REQUIRED_KIB=1024', '/DPAYLOAD_PROGRAM_ARCHIVE=1',
            "/DPAYLOAD_PROGRAM_DESCRIPTOR=$inertDescriptor",
            '/DPAYLOAD_PROGRAM_DESCRIPTOR_SHA256=eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee')
        Compile 'archive-wrapper' $archiveDefinitions (Join-Path $root 'tools\release\windows-test-installer.nsi')
        Record 'compiled_not_runtime_verified' @{ gui_started = $false; archive_repair_syntax_only = $true; native_capabilities_verified = $false }
        Write-Output "Compiled only; no fixture GUI was started: $evidence"
        return
    }
    Start-IsolatedDesktop

    if ($Cases -in @('all', 'update_navigation')) {
    Marker 'hold-prepare-installer-cpu-data' $true
    Marker 'hold-installer-preview' $true
    Marker 'hold-installer-update' $true
    $case = Start-Wrapper 'update-success' $true
    Enter-UpdateTarget $case
    Wait-For { (Command-Count 'prepare-installer-cpu-data') -eq 1 } 'CPU preparation child'
    Wait-For { (Test-Path -LiteralPath (Join-Path $evidence 'raw-arguments.txt')) -and
        (Read-ObservedText (Join-Path $evidence 'raw-arguments.txt')).Contains('command=prepare-installer-cpu-data') } 'raw child argv first gate'
    $raw = Read-ObservedText (Join-Path $evidence 'raw-arguments.txt')
    Need ($raw.Contains('parameters=prepare-installer-cpu-data --candidate-root "') -and
        $raw.Contains('command=prepare-installer-cpu-data') -and $raw.Contains('--installer-report "') -and
        $raw.Contains('--sha256 "dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd"')) 'The owned child did not receive its original quoted arguments.'
    Record 'raw_command_line_and_child_parameters_verified' @{ command = 'prepare-installer-cpu-data'; quoted_arguments = $true }
    Wait-For { Has-Text $case.Window '已用' } 'CPU elapsed time'
    Responsive $case.Window '校验并展开 CPU 数据包' 'CPU preparation'
    Click-Next $case.Window
    [void][InstallerFixtureWindow]::PostMessage($case.Window, 0x10, [IntPtr]::Zero, [IntPtr]::Zero)
    Start-Sleep -Milliseconds 200
    Need (-not $case.Process.HasExited) 'Unsafe cancellation ended the wrapper during CPU preparation.'
    Marker 'hold-prepare-installer-cpu-data' $false
    Wait-For { (Command-Count 'installer-preview') -eq 1 } 'read-only preview child'
    Responsive $case.Window '只读检查已有安装' 'read-only preview'
    Marker 'hold-installer-preview' $false
    Wait-For { Has-Text $case.Window '确认以上安装' } 'actual preview confirmation'
    Need ((Command-Count 'installer-update') -eq 0) 'Preparation executed maintenance before confirmation.'
    Need (-not (Read-ObservedText $case.Diagnostic).Contains('[final]')) 'Preparation falsely finalized the complete installation.'
    [void][InstallerFixtureWindow]::PostMessage($case.Window, 0x111, [IntPtr]3, [IntPtr]::Zero)
    Wait-For { Has-Text $case.Window '已有安装目录' } 'Back skips the completed preparation page'
    Click-Next $case.Window
    Wait-For { Has-Text $case.Window '确认以上安装' } 'unchanged target returns to confirmation'
    Need ((Command-Count 'prepare-installer-cpu-data') -eq 1 -and (Command-Count 'installer-preview') -eq 1) 'Back/Next repeated extraction or preview outputs.'
    $confirm = @((Controls $case.Window) | Where-Object { $_.Text.StartsWith('确认以上安装') })[0]
    $result = [IntPtr]::Zero
    [void][InstallerFixtureWindow]::SendMessageTimeout($confirm.Handle, 0xF1, [IntPtr]1, [IntPtr]::Zero, 2, 500, [ref]$result)
    Click-Next $case.Window
    Wait-For { (Command-Count 'installer-update') -eq 1 } 'confirmed update child'
    Wait-For { Has-Text $case.Window '正在检查程序、数据与维护条件' } 'real helper checking stage'
    Responsive $case.Window '正在检查程序、数据与维护条件' 'confirmed update'
    [IO.File]::WriteAllText((Join-Path $evidence 'stage.ini'), "[fixture]`r`nstage=backing_up`r`n")
    Wait-For { Has-Text $case.Window '正在建立恢复点' } 'real helper backup stage'
    [IO.File]::WriteAllText((Join-Path $evidence 'stage.ini'), "[fixture]`r`nstage=partial_unknowable`r`n")
    Start-Sleep -Milliseconds 1200
    Need (Has-Text $case.Window '正在建立恢复点') 'A torn or unknown progress snapshot discarded the last confirmed phase.'
    Click-Next $case.Window
    [void][InstallerFixtureWindow]::PostMessage($case.Window, 0x10, [IntPtr]::Zero, [IntPtr]::Zero)
    Start-Sleep -Milliseconds 200
    Need ((Command-Count 'installer-update') -eq 1 -and -not $case.Process.HasExited) 'The running maintenance was replayed or cancelled.'
    Marker 'hold-installer-update' $false
    Finish-Case $case '更新成功' 0
    }

    if ($Cases -eq 'result_pages') {
        $case = Start-Wrapper 'update-result-page' $true
        Enter-UpdateTarget $case
        Wait-For { Has-Text $case.Window '确认以上安装' } 'preview needed by update result page fixture'
        $confirm = @((Controls $case.Window) | Where-Object { $_.Text.StartsWith('确认以上安装') })[0]
        $result = [IntPtr]::Zero
        [void][InstallerFixtureWindow]::SendMessageTimeout($confirm.Handle, 0xF1, [IntPtr]1, [IntPtr]::Zero, 2, 500, [ref]$result)
        Click-Next $case.Window
        Finish-Case $case '更新成功' 0
    }

    if ($Cases -notin @('fresh_contract', 'update_navigation')) {
    $updatesBeforeRejection = Command-Count 'installer-update'
    Marker 'reject-preview' $true
    $case = Start-Wrapper 'preview-rejected' $true
    Enter-UpdateTarget $case
    Wait-For { Has-Text $case.Window 'installer.synthetic_preview_rejected' } 'bounded UTF-8 helper diagnostic summary'
    Finish-Case $case '更新未执行' 2
    Need ((Command-Count 'installer-update') -eq $updatesBeforeRejection) 'Failed preparation fell through into maintenance.'
    Marker 'reject-preview' $false
    }

    if ($Cases -ne 'update_navigation') {
    Marker 'hold-install-fresh' $true
    Marker 'hold-check-dependencies' $true
    $case = Start-Wrapper 'fresh' $false
    Click-Next $case.Window
    Wait-For { @((Controls $case.Window) | Where-Object { $_.Visible -and $_.Text.Contains('请选择尚不存在的新目录') }).Count -gt 0 -and
        [InstallerFixtureWindow]::IsWindowEnabled([InstallerFixtureWindow]::GetDlgItem($case.Window, 1)) } 'fresh directory page ready'
    Click-Next $case.Window
    Wait-For { (Command-Count 'install-fresh') -eq 1 } 'inert fresh helper'
    Responsive $case.Window '安装到新目录' 'fresh publication'
    Marker 'hold-install-fresh' $false
    Wait-For { (Command-Count 'check-dependencies') -eq 1 } 'inert dependency helper'
    Responsive $case.Window '正在检查离线依赖' 'fresh dependency report'
    Marker 'hold-check-dependencies' $false
    Finish-Case $case '安装成功' 0
    Need (-not (Test-Path -LiteralPath (Join-Path $evidence 'fresh-never-published'))) 'The inert fixture unexpectedly published an installation.'

    Marker 'dependency-timeout' $true
    $case = Start-Wrapper 'fresh-dependency-timeout' $false
    Click-Next $case.Window
    Wait-For { @((Controls $case.Window) | Where-Object { $_.Visible -and $_.Text.Contains('请选择尚不存在的新目录') }).Count -gt 0 -and
        [InstallerFixtureWindow]::IsWindowEnabled([InstallerFixtureWindow]::GetDlgItem($case.Window, 1)) } 'dependency timeout directory page ready'
    Click-Next $case.Window
    Finish-Case $case '安装成功，依赖检查未完成' 3
    Need ((Command-Count 'install-fresh') -eq 2 -and (Command-Count 'check-dependencies') -eq 2) 'Dependency timeout replayed or skipped an installer stage.'
    Need (([IO.File]::ReadAllText($case.Diagnostic)).Contains('maintenance.dependencies.inspection_timeout')) 'Dependency timeout lost its safe diagnostic code.'
    Need (-not (Test-Path -LiteralPath (Join-Path $evidence 'fresh-never-published'))) 'The timeout fixture unexpectedly published an installation.'
    Marker 'dependency-timeout' $false

    $process = [InstallerFixtureWindow]::StartIsolated((Join-Path $evidence 'contract.exe'), '')
    $owned.Add($process)
    Need ($process.WaitForExit(15000)) 'The shared result renderer fixture did not finish.'
    Need ($process.ExitCode -eq 0) 'The shared result renderer rejected its fixture matrix.'
    Record 'shared_contract_natural_exit' @{ exit = $process.ExitCode }
    }
} catch {
    $failure = $_
    Record 'failed' @{ message = $_.Exception.Message }
    foreach ($process in $owned | Where-Object { -not $_.HasExited }) {
        $window = [InstallerFixtureWindow]::Find($process.Id)
        if ($window -ne [IntPtr]::Zero) {
            Record 'failure_window_snapshot' @{ pid = $process.Id; controls = @((Controls $window) | ForEach-Object {
                @{ id = $_.Id; class = $_.Class; visible = $_.Visible; enabled = [InstallerFixtureWindow]::IsWindowEnabled($_.Handle); text = $_.Text }
            }) }
        }
    }
} finally {
    foreach ($name in @('hold-prepare-installer-cpu-data', 'hold-installer-preview', 'hold-installer-update', 'hold-install-fresh', 'hold-check-dependencies', 'reject-preview')) {
        Marker $name $false
    }
    foreach ($process in $owned) {
        $watch = [Diagnostics.Stopwatch]::StartNew()
        while (-not $process.HasExited -and $watch.ElapsedMilliseconds -lt 15000) {
            if ([InstallerFixtureWindow]::ConfirmOwnedAbort($process.Id)) {
                Start-Sleep -Milliseconds 100
                continue
            }
            $window = [InstallerFixtureWindow]::Find($process.Id)
            if ($window -ne [IntPtr]::Zero -and [InstallerFixtureWindow]::IsWindowEnabled($window)) {
                if (Has-Text $window '诊断详情') { Click-Next $window }
                elseif ([InstallerFixtureWindow]::IsWindowEnabled([InstallerFixtureWindow]::GetDlgItem($window, 2))) {
                    [void][InstallerFixtureWindow]::PostMessage($window, 0x10, [IntPtr]::Zero, [IntPtr]::Zero)
                } elseif ([InstallerFixtureWindow]::IsWindowEnabled([InstallerFixtureWindow]::GetDlgItem($window, 1))) { Click-Next $window }
            }
            Start-Sleep -Milliseconds 100
        }
        if (-not $process.HasExited) {
            Record 'owned_fixture_still_running' @{ pid = $process.Id }
            Write-Warning "Owned inert fixture PID $($process.Id) remains isolated. No process was killed."
        } else {
            Record 'owned_fixture_closed_naturally' @{ pid = $process.Id; exit = $process.ExitCode }
            $process.Dispose()
        }
    }
    if ([InstallerFixtureWindow]::Desktop -ne [IntPtr]::Zero) { [void][InstallerFixtureWindow]::CloseDesktop([InstallerFixtureWindow]::Desktop) }
    [IO.File]::WriteAllText((Join-Path $evidence 'events.json'), ($events | ConvertTo-Json -Depth 12))
}
if ($failure) { throw $failure }
Write-Output "Inert installer UI and renderer fixture passed: $evidence"
