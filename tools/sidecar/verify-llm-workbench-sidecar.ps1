#requires -Version 7.0

param(
    [string]$BundleRoot = "",
    [string]$ManifestPath = "",
    [ValidateSet('bundled', 'external')][string]$LocalRuntimeLayout = 'bundled',
    [string]$OcrRuntimeRoot = "",
    [string]$ExpectedVersion = ""
)

$ErrorActionPreference = "Stop"
Set-StrictMode -Version Latest
. (Join-Path $PSScriptRoot "..\powershell\file-hash.ps1")
$root = (Resolve-Path (Join-Path $PSScriptRoot "..\..")).Path
if (-not $ExpectedVersion) {
    $ExpectedVersion = (Get-Content -LiteralPath (Join-Path $root 'package.json') -Raw | ConvertFrom-Json).version
}
if (-not $BundleRoot) {
    $BundleRoot = Join-Path $root "build\runtime\llm-workbench-sidecar"
}
if (-not $ManifestPath) {
    $ManifestPath = Join-Path $root "build\runtime\llm-workbench-sidecar-manifest.json"
}
$bundle = (Resolve-Path -LiteralPath $BundleRoot).Path
$manifestFile = (Resolve-Path -LiteralPath $ManifestPath).Path
$executable = Join-Path $bundle "llm-workbench-sidecar.exe"
$resourceRoot = Join-Path $bundle "_internal"
foreach ($requiredRuntimePath in @(
    $executable,
    (Join-Path $resourceRoot "base_library.zip"),
    (Join-Path $resourceRoot "python313.dll"),
    (Join-Path $resourceRoot "tool_packages\browser.service\manifest.json"),
    (Join-Path $resourceRoot "tool_packages\beichen.target\manifest.json"),
    (Join-Path $resourceRoot "tool_packages\resource_index.structure\manifest.json")
)) {
    if (-not (Test-Path -LiteralPath $requiredRuntimePath -PathType Leaf)) {
        throw "LLM Workbench V2 runtime is missing: $requiredRuntimePath"
    }
}

$forbidden = @(
    "core\beichen_hub",
    "core\llm_core",
    "core\yichen_llm_workbench\frontend",
    "sherpa_onnx"
)
foreach ($relative in $forbidden) {
    if (Test-Path -LiteralPath (Join-Path $resourceRoot $relative)) {
        throw "LLM workbench bundle contains forbidden runtime content: $relative"
    }
}

$manifest = Get-Content -Raw -Encoding UTF8 -LiteralPath $manifestFile | ConvertFrom-Json
if (
    $manifest.schema_version -ne 1 -or
    $manifest.runtime_id -ne "llm-workbench-sidecar" -or
    $manifest.runtime_version -cne $ExpectedVersion
) {
    throw "LLM workbench manifest identity or release version is invalid."
}
$entries = @($manifest.files)
if ($entries.Count -lt 1) {
    throw "LLM workbench manifest contains no files."
}
$bundlePrefix = $bundle.TrimEnd([System.IO.Path]::DirectorySeparatorChar) + [System.IO.Path]::DirectorySeparatorChar
$manifestPaths = [System.Collections.Generic.HashSet[string]]::new([System.StringComparer]::OrdinalIgnoreCase)
foreach ($entry in $entries) {
    $relative = [string]$entry.path
    $segments = @($relative.Split([char]'/'))
    if (
        [string]::IsNullOrWhiteSpace($relative) -or
        [System.IO.Path]::IsPathRooted($relative) -or
        $relative.Contains('\') -or
        $relative.Contains(':') -or
        $segments.Count -lt 1 -or
        @($segments | Where-Object { $_ -in @("", ".", "..") }).Count -gt 0
    ) {
        throw "LLM workbench manifest path is invalid: $relative"
    }
    if (-not $manifestPaths.Add($relative)) {
        throw "LLM workbench manifest contains a duplicate path: $relative"
    }
    try {
        $expectedLength = [System.Convert]::ToInt64($entry.length)
    } catch {
        throw "LLM workbench manifest length is invalid: $relative"
    }
    $expectedHash = [string]$entry.sha256
    if ($expectedLength -lt 0 -or $expectedHash -notmatch '^[0-9a-fA-F]{64}$') {
        throw "LLM workbench manifest file metadata is invalid: $relative"
    }
    $path = [System.IO.Path]::GetFullPath((Join-Path $bundle ($relative.Replace('/', '\'))))
    if (-not $path.StartsWith($bundlePrefix, [System.StringComparison]::OrdinalIgnoreCase)) {
        throw "LLM workbench manifest path escaped the bundle: $relative"
    }
    if (-not (Test-Path -LiteralPath $path -PathType Leaf)) {
        throw "LLM workbench manifest file is missing: $relative"
    }
    $hash = Get-Sha256Hex -LiteralPath $path
    if ($hash -ne $expectedHash.ToLowerInvariant() -or (Get-Item -LiteralPath $path).Length -ne $expectedLength) {
        throw "LLM workbench manifest verification failed: $relative"
    }
}
$bundleFiles = @(Get-ChildItem -LiteralPath $bundle -File -Recurse)
if ($bundleFiles.Count -ne $entries.Count) {
    throw "LLM workbench manifest does not describe the complete bundle."
}
foreach ($file in $bundleFiles) {
    $relative = $file.FullName.Substring($bundle.Length).TrimStart([char]'\').Replace('\', '/')
    if (-not $manifestPaths.Contains($relative)) {
        throw "LLM workbench bundle contains an unlisted file: $relative"
    }
}

# Beichen owns the local model runtime and assets in both release layouts.
foreach ($relative in @('core/shared/local_llm', 'core/yichen_llm_workbench/local_deploy')) {
    if (Test-Path -LiteralPath (Join-Path $resourceRoot $relative)) {
        throw "LLM Workbench must not bundle Furnace-owned model assets: $relative"
    }
}
foreach ($relative in $manifestPaths) {
    if ($relative -match '(?:^|/)(?:[^/]+\.gguf|mmproj[^/]*|llama-server\.exe|llama-server-impl\.dll)(?:/|$)') {
        throw "LLM Workbench must not bundle Furnace-owned model assets: $relative"
    }
}

$workerStart = New-Object System.Diagnostics.ProcessStartInfo
$workerStart.FileName = $executable
$workerStart.Arguments = "--material-worker"
$workerStart.UseShellExecute = $false
$workerStart.CreateNoWindow = $true
$workerStart.RedirectStandardInput = $true
$workerStart.RedirectStandardOutput = $true
$workerStart.RedirectStandardError = $true
$workerProcess = New-Object System.Diagnostics.Process
$workerProcess.StartInfo = $workerStart
$workerStarted = $false
try {
    if (-not $workerProcess.Start()) {
        throw "Failed to start packaged LLM Workbench material worker."
    }
    $workerStarted = $true
    $workerStdoutTask = $workerProcess.StandardOutput.ReadToEndAsync()
    $workerStderrTask = $workerProcess.StandardError.ReadToEndAsync()
    $workerProbe = [ordered]@{
        protocol = "yichen.llm-workbench-material-worker.v1"
        operation = "probe"
        input_path = $PSCommandPath
        file_name = "verification.txt"
        max_input_bytes = 1048576
    } | ConvertTo-Json -Compress
    $workerProcess.StandardInput.Write($workerProbe)
    $workerProcess.StandardInput.Close()
    if (-not $workerProcess.WaitForExit(15000)) {
        throw "Packaged LLM Workbench material probe timed out; process $($workerProcess.Id) was not terminated."
    }
    $workerStdout = $workerStdoutTask.GetAwaiter().GetResult()
    $workerStderr = $workerStderrTask.GetAwaiter().GetResult()
    if ($workerProcess.ExitCode -ne 0) {
        throw "Packaged LLM Workbench material worker failed: $workerStderr"
    }
    if ($workerStderr.Trim().Length -ne 0) {
        throw "Packaged LLM Workbench material worker wrote unexpected stderr output."
    }
    $workerResult = $workerStdout | ConvertFrom-Json
    if (
        $workerResult.ok -ne $true -or
        $workerResult.route -ne "direct_text" -or
        $workerResult.pages -ne 1 -or
        $workerResult.sha256 -cne (Get-Sha256Hex -LiteralPath $PSCommandPath)
    ) {
        throw "Packaged LLM Workbench material probe response is invalid."
    }
} finally {
    if (-not $workerStarted -or $workerProcess.HasExited) {
        $workerProcess.Dispose()
    }
}

$verifyRoot = Join-Path $root "var\verify"
New-Item -ItemType Directory -Force -Path $verifyRoot | Out-Null
$verifyRootResolved = (Resolve-Path -LiteralPath $verifyRoot).Path.TrimEnd("\")
$dataRoot = Join-Path $verifyRootResolved ("yichen-llm-workbench-" + [guid]::NewGuid().ToString("N"))
$healthVerified = $false
try {
    $health = & $executable `
        --health-check `
        --data-root $dataRoot `
        --resource-root $resourceRoot
    if ($LASTEXITCODE -ne 0) {
        throw "LLM workbench packaged health check failed."
    }
    $result = $health | ConvertFrom-Json
    if ($result.protocol -ne "yichen-llm-workbench-bootstrap.v1" -or $result.status -ne "ready" -or
        $result.version -cne $ExpectedVersion) {
        throw "LLM workbench packaged health response is invalid."
    }
    $healthVerified = $true
} finally {
    if ($healthVerified -and (Test-Path -LiteralPath $dataRoot)) {
        $dataRootResolved = (Resolve-Path -LiteralPath $dataRoot).Path
        if (-not $dataRootResolved.StartsWith($verifyRootResolved + "\", [System.StringComparison]::OrdinalIgnoreCase)) {
            throw "Refusing to remove an LLM workbench verification path outside var\verify."
        }
        Remove-Item -LiteralPath $dataRootResolved -Recurse -Force
    } elseif (-not $healthVerified) {
        Write-Warning "LLM workbench health verification failed; isolated data retained at $dataRoot"
    }
}

function New-SidecarStagedArguments {
    param([string]$Resources, [string]$FixtureRoot, [string]$OcrRuntime)

    $person = 'a' * 64
    $data = Join-Path $FixtureRoot 'Data'
    $beichen = Join-Path $data "sidecars\beichen\$person"
    $paths = [ordered]@{
        '--data-root' = Join-Path $data "sidecars\llm-workbench\$person"
        '--resource-root' = $Resources
        '--channel-config-root' = Join-Path $beichen 'config\llm_core'
        '--search-channel-config' = Join-Path $beichen 'runtime_state\beichen_hub\search_channels.json'
        '--channel-permit-root' = Join-Path $data "system\beichen-channel-permits\$person"
    }
    if ($OcrRuntime) { $paths['--ocr-runtime-root'] = $OcrRuntime }
    '--staged-stdio'
    foreach ($name in $paths.Keys) {
        $absolute = [IO.Path]::GetFullPath($paths[$name])
        if ($absolute -cnotmatch '^[A-Za-z]:\\') { throw "Packaged Workbench smoke requires local Windows paths." }
        $name
        '\\?\' + $absolute
    }
}

$stdioDataRoot = Join-Path $verifyRootResolved ("ywb-" + [guid]::NewGuid().ToString("N"))
if ($OcrRuntimeRoot) {
    $OcrRuntimeRoot = (Resolve-Path -LiteralPath $OcrRuntimeRoot).Path
    if (-not (Test-Path -LiteralPath $OcrRuntimeRoot -PathType Container)) {
        throw "Packaged Workbench OCR runtime root is not a directory."
    }
}
$sessionToken = "c" * 64
$sidecarStart = New-Object System.Diagnostics.ProcessStartInfo
$sidecarStart.FileName = $executable
$sidecarStart.UseShellExecute = $false
$sidecarStart.CreateNoWindow = $true
$sidecarStart.RedirectStandardInput = $true
$sidecarStart.RedirectStandardOutput = $true
$sidecarStart.RedirectStandardError = $true
$sidecarStart.WorkingDirectory = $bundle
$sidecarStart.Environment["YICHEN_LLM_WORKBENCH_SESSION_TOKEN"] = $sessionToken
foreach ($argument in (New-SidecarStagedArguments -Resources $resourceRoot -FixtureRoot $stdioDataRoot -OcrRuntime $OcrRuntimeRoot)) {
    $sidecarStart.ArgumentList.Add($argument)
}
$sidecarProcess = New-Object System.Diagnostics.Process
$sidecarProcess.StartInfo = $sidecarStart
$sidecarStarted = $false
$stderrTask = $null
$stdioVerified = $false
$shutdownSent = $false
$stdinClosed = $false
$exitWaitAttempted = $false

function Write-SidecarFrame {
    param(
        [System.Diagnostics.Process]$Process,
        [System.Collections.IDictionary]$Frame
    )
    $Process.StandardInput.WriteLine(($Frame | ConvertTo-Json -Compress -Depth 12))
    $Process.StandardInput.Flush()
}

function Read-SidecarFrame {
    param([System.Diagnostics.Process]$Process, [int]$TimeoutMilliseconds = 60000)
    $read = $Process.StandardOutput.ReadLineAsync()
    if (-not $read.Wait($TimeoutMilliseconds)) {
        throw "Packaged LLM Workbench V2 sidecar response timed out."
    }
    $line = $read.GetAwaiter().GetResult()
    if ([string]::IsNullOrWhiteSpace($line)) {
        throw "Packaged LLM Workbench V2 sidecar exited before responding."
    }
    return $line | ConvertFrom-Json
}

function Get-SidecarResponseField {
    param([object]$Value, [string]$Name)
    if ($null -eq $Value) { return $null }
    $property = $Value.PSObject.Properties[$Name]
    if ($null -eq $property -or $property.Name -cne $Name) { return $null }
    return $property.Value
}

function Format-SidecarResponse {
    param([string]$Operation, [object]$Frame)
    $fields = foreach ($value in @(
        $Operation,
        (Get-SidecarResponseField -Value $Frame -Name "type"),
        (Get-SidecarResponseField -Value $Frame -Name "code")
    )) {
        if ($value -is [string] -and $value -cmatch '^[a-zA-Z0-9_.:-]{1,160}$') { $value }
        else { "<missing-or-invalid>" }
    }
    return "operation=$($fields[0]) type=$($fields[1]) code=$($fields[2])"
}

function Format-SidecarBootstrapDiagnostic {
    param([string]$Stderr)
    if ($Stderr.Length -gt 16384) { return }
    foreach ($line in ($Stderr -split '\r?\n')) {
        if ($line.Length -eq 0 -or $line.Length -gt 8192) { continue }
        try {
            $record = ConvertFrom-Json -InputObject $line -AsHashtable -NoEnumerate -Depth 8 -ErrorAction Stop
        } catch { continue }
        if ($record -isnot [System.Collections.IDictionary] -or
            $record['protocol'] -isnot [string] -or $record['protocol'] -cne 'yichen-llm-workbench-bootstrap.v1' -or
            $record['error'] -isnot [string] -or $record['error'] -cne 'workbench.bootstrap_failed' -or
            $record['diagnostic'] -isnot [System.Collections.IDictionary]) { continue }
        $detail = $record['diagnostic']
        $fields = @(foreach ($name in @('stage', 'exception_type', 'start_component', 'frame_owner', 'frame_function')) {
            $value = $detail[$name]
            if ($value -is [string] -and $value -cmatch '\A[a-zA-Z0-9_.-]{1,128}\z') { "$name=$value" }
        })
        if ($fields.Count -eq 0) { continue }
        $frameLine = $detail['frame_line']
        if (($frameLine -is [int] -or $frameLine -is [long]) -and $frameLine -gt 0 -and $frameLine -le [int]::MaxValue) {
            $fields += "frame_line=$frameLine"
        }
        return $fields -join ' '
    }
}

function Assert-SidecarFailure {
    param([string]$Operation, [object]$Frame, [string]$Code, [switch]$RejectAdoption)
    $type = Get-SidecarResponseField -Value $Frame -Name "type"
    $actualCode = Get-SidecarResponseField -Value $Frame -Name "code"
    if ($type -cne "failure" -or $actualCode -cne $Code) {
        throw "Packaged sidecar unexpected rejection: $(Format-SidecarResponse -Operation $Operation -Frame $Frame); expected failure/$Code."
    }
    if ($RejectAdoption) {
        $payload = Get-SidecarResponseField -Value $Frame -Name "payload"
        foreach ($value in @($Frame, $payload)) {
            if ($null -ne $value -and @($value.PSObject.Properties.Name | Where-Object { $_ -in @("admitted", "execution_ref") }).Count -gt 0) {
                throw "Packaged sidecar unconfigured Task response contains adoption fields: $(Format-SidecarResponse -Operation $Operation -Frame $Frame)"
            }
        }
    }
}

function Assert-SidecarRuntimeHealth {
    param([object]$RuntimeHealth)
    $health = Get-SidecarResponseField -Value $RuntimeHealth -Name "payload"
    if (
        (Get-SidecarResponseField -Value $RuntimeHealth -Name "type") -cne "result" -or
        (Get-SidecarResponseField -Value $health -Name "protocol") -cne "yichen.llm-workbench-sidecar.v2" -or
        (Get-SidecarResponseField -Value $health -Name "status") -cne "ready"
    ) {
        throw "Packaged sidecar ready health is invalid: $(Format-SidecarResponse -Operation 'system.health' -Frame $RuntimeHealth)"
    }
    if ((Get-SidecarResponseField -Value $health -Name "channel_configuration") -cne "beichen") {
        throw "Packaged sidecar is not bound to the canonical channel owner."
    }
    $ocr = Get-SidecarResponseField -Value $health -Name "ocr"
    if ((Get-SidecarResponseField -Value $ocr -Name "status") -cne "healthy") {
        throw "Packaged sidecar OCR health is not healthy."
    }
    foreach ($name in @("registered_models", "task_count", "active_tasks")) {
        $value = Get-SidecarResponseField -Value $ocr -Name $name
        $expected = if ($name -eq "registered_models") { 2 } else { 0 }
        if (($value -isnot [int] -and $value -isnot [long]) -or $value -ne $expected) {
            throw "Packaged sidecar OCR health $name is invalid."
        }
    }
    $chat = Get-SidecarResponseField -Value $health -Name "chat"
    if (
        $null -eq $chat -or @($chat.PSObject.Properties).Count -ne 2 -or
        (Get-SidecarResponseField -Value $chat -Name "status") -cne "unconfigured" -or
        (Get-SidecarResponseField -Value $chat -Name "diagnostic_code") -cne "llm.workbench.chat_unconfigured"
    ) {
        throw "Pristine packaged sidecar must report exactly unconfigured chat health."
    }
}

$requestSequence = 0
function Invoke-SidecarOperation {
    param(
        [System.Diagnostics.Process]$Process,
        [string]$Operation,
        [System.Collections.IDictionary]$Payload,
        [int]$TimeoutMilliseconds = 60000
    )
    $script:requestSequence += 1
    $requestId = "v2-package-$script:requestSequence"
    Write-SidecarFrame -Process $Process -Frame ([ordered]@{
        type = "request"
        protocol_version = 3
        request_id = $requestId
        operation = $Operation
        trace = [ordered]@{
            trace_id = "1" * 32
            span_id = "2" * 16
        }
        payload = $Payload
        max_output_bytes = 1048576
    })
    $clock = [Diagnostics.Stopwatch]::StartNew()
    while ($true) {
        $remaining = $TimeoutMilliseconds - $clock.ElapsedMilliseconds
        if ($remaining -le 0) { throw "Packaged sidecar operation timed out: $Operation" }
        $response = Read-SidecarFrame -Process $Process -TimeoutMilliseconds $remaining
        if ((Get-SidecarResponseField $response "type") -cne "host_request") { break }

        # Background host calls share stdout with operation replies. This smoke host has no services.
        $gatewayId = Get-SidecarResponseField $response "gateway_request_id"
        $parentId = Get-SidecarResponseField $response "parent_request_id"
        $callback = Get-SidecarResponseField $response "operation"
        if ((Get-SidecarResponseField $response "protocol_version") -ne 3 -or
            $gatewayId -isnot [string] -or $gatewayId -cnotmatch '\A[!-~]{1,128}\z' -or
            $parentId -isnot [string] -or $parentId -cnotmatch '\A[!-~]{1,128}\z' -or
            $callback -isnot [string] -or $callback.Length -gt 128 -or
            $callback -cnotmatch '\A[a-z0-9_]+(?:\.[a-z0-9_]+)+\z' -or
            (Get-SidecarResponseField $response "payload") -isnot [pscustomobject]) {
            throw "Packaged sidecar sent an invalid host request while awaiting $Operation."
        }
        Write-Verbose "Packaged sidecar host service unavailable: $callback"
        Write-SidecarFrame -Process $Process -Frame ([ordered]@{
            type = "host_failure"
            protocol_version = 3
            gateway_request_id = $gatewayId
            code = "sidecar.host_gateway_unavailable"
        })
    }
    if (
        (Get-SidecarResponseField -Value $response -Name "request_id") -cne $requestId -or
        (Get-SidecarResponseField -Value $response -Name "protocol_version") -ne 3
    ) {
        throw "Packaged sidecar response correlation failed: $(Format-SidecarResponse -Operation $Operation -Frame $response)"
    }
    return $response
}

function Invoke-SidecarContractChecks {
    param([System.Diagnostics.Process]$Process, [object]$RuntimeHealth)
    Assert-SidecarRuntimeHealth -RuntimeHealth $RuntimeHealth
    $snapshot = Invoke-SidecarOperation `
        -Process $Process `
        -Operation "llm.control.snapshot" `
        -Payload ([ordered]@{
            schema_version = "2.0"
            operation = "llm.control.snapshot"
        })
    if (
        $snapshot.type -ne "result" -or
        $snapshot.payload.operation -ne "llm.control.snapshot.result"
    ) {
        throw "Packaged sidecar standard Control snapshot failed."
    }
    if (@($snapshot.payload.model_options.options).Count -ne 0) {
        throw "Pristine sidecar must not expose models before the canonical owner publishes them."
    }

    $ocrCatalog = Invoke-SidecarOperation `
        -Process $Process `
        -Operation "llm.ocr.catalog" `
        -Payload @{}
    if (
        $ocrCatalog.type -ne "result" -or
        $ocrCatalog.payload.protocol -ne "yichen.llm-workbench.ocr.v1" -or
        @($ocrCatalog.payload.models).Count -ne 2
    ) {
        throw "Packaged sidecar standard OCR catalog failed."
    }
    $settingsRevision = [int]$snapshot.payload.settings.settings_revision
    $apply = Invoke-SidecarOperation `
        -Process $Process `
        -Operation "llm.control.apply" `
        -Payload ([ordered]@{
            schema_version = "2.0"
            operation = "llm.control.apply"
            caller_idempotency_key = "package-context-128k"
            expected_settings_revision = $settingsRevision
            patch = [ordered]@{ compression_target_tokens = 128000 }
        })
    if (
        $apply.type -ne "result" -or
        $apply.payload.operation -ne "llm.control.apply.result" -or
        $apply.payload.disposition -notin @("applied", "no-change", "replayed")
    ) {
        throw "Packaged sidecar standard Control apply failed."
    }

    $controlInjected = Invoke-SidecarOperation `
        -Process $Process `
        -Operation "llm.control.snapshot" `
        -Payload ([ordered]@{
            schema_version = "2.0"
            operation = "llm.control.snapshot"
            caller_grant = [ordered]@{ authenticated = $true }
        })
    Assert-SidecarFailure -Operation "llm.control.snapshot" -Frame $controlInjected -Code "llm.workbench.request_invalid"

    $injected = Invoke-SidecarOperation `
        -Process $Process `
        -Operation "llm.task.list" `
        -Payload ([ordered]@{
            schema_version = "2.0"
            operation = "llm.task.list"
            caller_grant = [ordered]@{ authenticated = $true }
        })
    Assert-SidecarFailure -Operation "llm.task.list" -Frame $injected -Code "llm.workbench.runtime_not_started"

    $submit = Invoke-SidecarOperation `
        -Process $Process `
        -Operation "llm.task.submit" `
        -Payload ([ordered]@{
            schema_version = "2.0"
            operation = "llm.task.submit"
            caller_idempotency_key = "package-submit-cancel"
            task_port_ref = "port:llm-workbench-sidecar-v2"
            goal = "Verify an unconfigured package rejects Task admission."
            acceptance_contract = [ordered]@{
                summary = "The Task port does not admit work without a configured model."
                criteria = @("No execution reference is created.")
            }
        })
    Assert-SidecarFailure -Operation "llm.task.submit" -Frame $submit -Code "llm.workbench.chat_unconfigured" -RejectAdoption
}

try {
    $initializationClock = [System.Diagnostics.Stopwatch]::StartNew()
    if (-not $sidecarProcess.Start()) {
        throw "Failed to start packaged LLM Workbench V2 sidecar."
    }
    $sidecarStarted = $true
    $stderrTask = $sidecarProcess.StandardError.ReadToEndAsync()
    Write-SidecarFrame -Process $sidecarProcess -Frame ([ordered]@{
        type = "hello"
        protocol_version = 3
        session_token = $sessionToken
    })
    $hello = Read-SidecarFrame -Process $sidecarProcess -TimeoutMilliseconds 8000
    if ($hello.type -ne "hello_accepted" -or $hello.protocol_version -ne 3) {
        throw "Packaged LLM Workbench V2 sidecar authentication failed."
    }

    while ($true) {
        $remaining = 180000 - $initializationClock.ElapsedMilliseconds
        if ($remaining -le 0) {
            throw "Packaged sidecar initialization deadline expired."
        }
        $runtimeHealth = Invoke-SidecarOperation `
            -Process $sidecarProcess `
            -Operation "system.health" `
            -Payload @{} `
            -TimeoutMilliseconds ([int][Math]::Min(8000, $remaining))
        if (
            $runtimeHealth.type -ne "result" -or
            $runtimeHealth.payload.protocol -ne "yichen.llm-workbench-sidecar.v2" -or
            $runtimeHealth.payload.status -notin @("starting", "ready")
        ) {
            throw "Packaged sidecar did not publish the V2 runtime."
        }
        if ($runtimeHealth.payload.status -eq "ready") { break }
        Start-Sleep -Milliseconds 250
    }

    Invoke-SidecarContractChecks -Process $sidecarProcess -RuntimeHealth $runtimeHealth

    Write-SidecarFrame -Process $sidecarProcess -Frame ([ordered]@{
        type = "shutdown"
        protocol_version = 3
    })
    $shutdownSent = $true
    $sidecarProcess.StandardInput.Close()
    $stdinClosed = $true
    $stdoutTask = $sidecarProcess.StandardOutput.ReadToEndAsync()
    $exitWaitAttempted = $true
    if (-not $sidecarProcess.WaitForExit(60000)) {
        throw "Packaged LLM Workbench V2 sidecar did not stop cleanly."
    }
    if (-not [System.Threading.Tasks.Task]::WaitAll([System.Threading.Tasks.Task[]]@($stdoutTask, $stderrTask), 8000)) {
        throw "Packaged LLM Workbench V2 sidecar output streams did not reach EOF."
    }
    $stdout = $stdoutTask.GetAwaiter().GetResult()
    $stderr = $stderrTask.GetAwaiter().GetResult()
    if ($sidecarProcess.ExitCode -ne 0) {
        throw "Packaged LLM Workbench V2 sidecar exited with code $($sidecarProcess.ExitCode)."
    }
    if ($stdout.Length -ne 0) {
        throw "Packaged LLM Workbench V2 sidecar wrote unexpected trailing stdout output."
    }
    if ($stderr.Trim().Length -ne 0) {
        throw "Packaged LLM Workbench V2 sidecar wrote unexpected stderr output."
    }
    $stdioVerified = $true
} finally {
    if ($sidecarStarted -and -not $sidecarProcess.HasExited) {
        if (-not $shutdownSent) {
            try {
                Write-SidecarFrame -Process $sidecarProcess -Frame ([ordered]@{ type = "shutdown"; protocol_version = 3 })
            } catch {
                Write-Warning "LLM Workbench verification shutdown frame could not be sent."
            }
        }
        if (-not $stdinClosed) {
            try { $sidecarProcess.StandardInput.Close() } catch {
                Write-Warning "LLM Workbench verification stdin could not be closed."
            }
        }
        if (-not $exitWaitAttempted) {
            try {
                if (-not $sidecarProcess.WaitForExit(60000)) {
                    Write-Warning "LLM Workbench verification process $($sidecarProcess.Id) did not exit naturally; it was not terminated."
                }
            } catch {
                Write-Warning "LLM Workbench verification natural exit could not be confirmed."
            }
        }
    }
    if (-not $stdioVerified -and $sidecarStarted -and $sidecarProcess.HasExited -and $null -ne $stderrTask) {
        try {
            if ($stderrTask.Wait(1000)) {
                $bootstrapDiagnostic = Format-SidecarBootstrapDiagnostic -Stderr ($stderrTask.GetAwaiter().GetResult())
                if ($bootstrapDiagnostic) { Write-Warning "Packaged Workbench startup diagnostic: $bootstrapDiagnostic" }
            }
        } catch {
            # Do not mask the original contract failure if diagnostics cannot be drained.
        }
    }
    if (-not $sidecarStarted -or $sidecarProcess.HasExited) {
        $sidecarProcess.Dispose()
    }
    if ($stdioVerified -and (Test-Path -LiteralPath $stdioDataRoot)) {
        $stdioDataRootResolved = (Resolve-Path -LiteralPath $stdioDataRoot).Path
        if (-not $stdioDataRootResolved.StartsWith($verifyRootResolved + "\", [System.StringComparison]::OrdinalIgnoreCase)) {
            throw "Refusing to remove an LLM Workbench V2 verification path outside var\verify."
        }
        Remove-Item -LiteralPath $stdioDataRootResolved -Recurse -Force
    } elseif (-not $stdioVerified) {
        Write-Warning "LLM Workbench verification failed; isolated data retained at $stdioDataRoot"
    }
}

Write-Output "LLM Workbench Task lifecycle unavailable: llm.workbench.chat_unconfigured; no admission or lifecycle success asserted."
Write-Output "YiChen LLM workbench sidecar bundle verified at $bundle"
