param([string]$Wrapper, [string]$Python, [string]$Compiler, [string]$Evidence)
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
$tokens = $null
$errors = $null
$ast = [Management.Automation.Language.Parser]::ParseFile($Wrapper, [ref]$tokens, [ref]$errors)
if ($errors.Count) { throw 'Wrapper AST must be valid before any test child starts.' }
foreach ($name in @('Get-PlainAbsolutePath', 'Resolve-PackagingPython', 'Write-NewPackagingJson',
    'Write-PackagingEvent', 'Invoke-PackagingProcess', 'Read-PackagingJson')) {
    $function = $ast.Find({ param($node) $node -is [Management.Automation.Language.FunctionDefinitionAst] -and $node.Name -eq $name }, $true)
    if (-not $function) { throw 'Production function missing.' }
    . ([scriptblock]::Create($function.Extent.Text))
}
$projectRoot = [IO.Path]::GetDirectoryName([IO.Path]::GetDirectoryName([IO.Path]::GetDirectoryName($Wrapper)))
New-Item -ItemType Directory -Path $Evidence -ErrorAction Stop | Out-Null
$script:PackagingEvidence = $Evidence
$script:PackagingEventStream = [IO.FileStream]::new((Join-Path $Evidence 'events.jsonl'), [IO.FileMode]::CreateNew)
$oldPath = $env:PATH
try {
    $pythonDirectory = [IO.Path]::GetDirectoryName($Python)
    $duplicateDirectory = $pythonDirectory.Replace('\', '/')
    $env:PATH = "$pythonDirectory;$duplicateDirectory"
    $unique = Resolve-PackagingPython ''
    $alternate = Join-Path $Evidence 'other-python'
    New-Item -ItemType Directory -Path $alternate -ErrorAction Stop | Out-Null
    [IO.File]::Copy($Python, (Join-Path $alternate 'python.exe'))
    $env:PATH = "$pythonDirectory;$alternate;$duplicateDirectory"
    $commands = @(Get-Command python.exe -CommandType Application -All -ErrorAction Stop)
    if ($commands.Count -lt 2) { throw 'Fixture must expose a real multi-result Get-Command response.' }
    $ambiguousRejected = $false
    try { Resolve-PackagingPython '' | Out-Null } catch {
        if ($_.Exception.Message -notmatch 'ambiguous') { throw }
        $ambiguousRejected = $true
    }
    if (-not $ambiguousRejected) { throw 'Different real executable paths must require explicit selection.' }
    $missingRejected = $false
    try { Resolve-PackagingPython (Join-Path $Evidence 'missing-python.exe') | Out-Null } catch { $missingRejected = $true }
    if (-not $missingRejected) { throw 'A missing explicit interpreter must be rejected before any expensive stage.' }
    $resolved = Resolve-PackagingPython $Python
    if ($unique -cne $resolved) { throw 'Duplicate spellings must resolve to the same ordinary interpreter.' }
    $pythonVersion = Read-PackagingJson (Invoke-PackagingProcess 'fixture-python-version' $resolved @('-I', '-B', '-c',
        'import json,sys;print(json.dumps({"executable":sys.executable,"version":list(sys.version_info[:3])}))'))
    if (-not (Get-PlainAbsolutePath $pythonVersion.executable).Equals($resolved, [StringComparison]::OrdinalIgnoreCase)) {
        throw 'Actual child executable must be the explicit Python, not concatenated discovery results.'
    }
    $program = "import sys;sys.stdout.buffer.write((sys.argv[1]+'\n').encode('utf-8'));sys.stderr.buffer.write(b'explicit fixture failure\n');raise SystemExit(17)"
    $child = Invoke-PackagingProcess 'fixture-child' $resolved @('-I', '-B', '-c', $program, $Evidence)
    $version = Invoke-PackagingProcess 'fixture-version' $Compiler @('/VERSION')
    if (@($child).Count -ne 1 -or @($version).Count -ne 1 -or
        $child -isnot [pscustomobject] -or $version -isnot [pscustomobject]) {
        throw 'Invoke-PackagingProcess must return exactly one result, not Task void values.'
    }
    Write-NewPackagingJson (Join-Path $Evidence 'fixture-observation.json') @{ child_exit = $child.exit_code; version_exit = $version.exit_code;
        discovery_count = $commands.Count; ambiguous_rejected = $ambiguousRejected; missing_rejected = $missingRejected;
        selected_python = $resolved; actual_python_probed = $true }
} finally { $env:PATH = $oldPath; $script:PackagingEventStream.Dispose() }
