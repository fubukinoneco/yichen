#requires -Version 7.0

[CmdletBinding()]
param(
    [ValidateRange(1, 60)]
    [int]$StartupTimeoutSeconds = 30,
    [string]$ExecutablePath,
    [switch]$ValidateFrontend,
    [switch]$KeepArtifacts,
    [switch]$IsolateSealedProgram
)

$ErrorActionPreference = "Stop"

$projectRoot = (Resolve-Path (Join-Path $PSScriptRoot "..\..")).Path
if ([string]::IsNullOrWhiteSpace($ExecutablePath)) {
    $executable = Join-Path $projectRoot "target\debug\yichen-desktop.exe"
} elseif ([System.IO.Path]::IsPathRooted($ExecutablePath)) {
    $executable = [System.IO.Path]::GetFullPath($ExecutablePath)
} else {
    $executable = [System.IO.Path]::GetFullPath((Join-Path $projectRoot $ExecutablePath))
}
if (-not (Test-Path -LiteralPath $executable -PathType Leaf)) {
    throw "Desktop executable is unavailable: $executable"
}
$executableRoot = Split-Path -Parent $executable
if (-not (Test-Path -LiteralPath $executableRoot -PathType Container)) {
    throw "Desktop executable root is unavailable: $executableRoot"
}

function New-SealedDesktopSmokeProgram([string]$SourceRoot, [string]$ExecutableName, [string]$ReceiptPath) {
    $manifestPath = Join-Path $SourceRoot 'yichen-release-manifest.json'
    $manifestItem = Get-Item -LiteralPath $manifestPath -Force
    if ($manifestItem.PSIsContainer -or ($manifestItem.Attributes -band [IO.FileAttributes]::ReparsePoint) -or
        $manifestItem.Length -gt 128MB) {
        throw 'Desktop smoke requires a bounded ordinary sealed manifest.'
    }
    $manifestBytes = [IO.File]::ReadAllBytes($manifestPath)
    $manifest = [Text.UTF8Encoding]::new($false, $true).GetString($manifestBytes) | ConvertFrom-Json
    if ($manifest.schema_version -ne 2 -or $manifest.temporary_auth_bypass_capable -ne $false -or
        $manifest.executable -cne $ExecutableName -or $ExecutableName -cne 'yichen.exe' -or
        $manifest.build_id -cnotmatch '^[0-9a-f]{64}$') {
        throw 'Desktop smoke requires the sealed normal-auth program entrypoint.'
    }
    $hasher = [Security.Cryptography.SHA256]::Create()
    try {
        $manifestSha = [BitConverter]::ToString($hasher.ComputeHash($manifestBytes)).Replace('-', '').ToLowerInvariant()
    } finally { $hasher.Dispose() }

    $probeParent = Join-Path $projectRoot '.validation'
    if (-not (Test-Path -LiteralPath $probeParent)) { [void][IO.Directory]::CreateDirectory($probeParent) }
    $parentItem = Get-Item -LiteralPath $probeParent -Force
    if (-not $parentItem.PSIsContainer -or ($parentItem.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
        throw 'Desktop smoke projection requires an ordinary project validation directory.'
    }
    $target = Join-Path $probeParent ('ds-' + [guid]::NewGuid().ToString('N').Substring(0, 12))
    $helper = Join-Path $SourceRoot 'runtime\maintenance\yichen-updater.exe'
    Write-Host "Preparing the isolated sealed desktop smoke program: $target"
    $global:LASTEXITCODE = 0
    $result = & $helper install-fresh --source-root $SourceRoot --target-root $target
    if ($LASTEXITCODE -ne 0) { throw "Desktop smoke sealed projection failed with exit code $LASTEXITCODE" }
    $receiptText = $result -join "`n"
    $receipt = $receiptText | ConvertFrom-Json
    $receiptRoot = [string]$receipt.target_root
    if ($receiptRoot.StartsWith('\\?\', [StringComparison]::Ordinal)) { $receiptRoot = $receiptRoot.Substring(4) }
    if ($receipt.schema_version -ne 1 -or $receipt.status -cne 'installed' -or
        $receipt.build_id -cne $manifest.build_id -or $receipt.version -cne $manifest.version -or
        $receipt.manifest_sha256 -cne $manifestSha -or
        -not $receiptRoot.Equals($target, [StringComparison]::OrdinalIgnoreCase) -or
        $receipt.data_created -isnot [bool] -or $receipt.data_created -or
        $receipt.application_started -isnot [bool] -or $receipt.application_started -or
        $receipt.overwrote_existing -isnot [bool] -or $receipt.overwrote_existing -or
        -not (Test-Path -LiteralPath (Join-Path $target $ExecutableName) -PathType Leaf)) {
        throw 'Desktop smoke sealed projection receipt does not bind the requested program.'
    }
    $evidence = [ordered]@{
        schema_version = 1
        source_root = $SourceRoot
        target_root = $target
        install_fresh_stdout = $receiptText
    } | ConvertTo-Json
    $evidenceBytes = [Text.Encoding]::UTF8.GetBytes($evidence + "`n")
    $receiptFile = [IO.File]::Open($ReceiptPath, [IO.FileMode]::CreateNew, [IO.FileAccess]::Write)
    try { $receiptFile.Write($evidenceBytes, 0, $evidenceBytes.Length) } finally { $receiptFile.Dispose() }
    Write-Host "Native sealed install receipt retained at $ReceiptPath"
    Write-Host "Isolated sealed desktop smoke program retained at $target"
    return $target
}

$runtimeState = Join-Path $projectRoot "runtime_state"
New-Item -ItemType Directory -Path $runtimeState -Force | Out-Null
$smokeRoot = Join-Path $runtimeState ("desktop-launch-smoke-" + [guid]::NewGuid().ToString("N"))
New-Item -ItemType Directory -Path $smokeRoot -Force | Out-Null
$stdoutPath = Join-Path $smokeRoot "stdout.log"
$stderrPath = Join-Path $smokeRoot "stderr.log"
$previousDataRoot = $env:YICHEN_DATA_ROOT
$previousWebViewArguments = $env:WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS
$previousWebViewDataFolder = $env:WEBVIEW2_USER_DATA_FOLDER
$duplicateUpperPath = $null
$process = $null
$passed = $false
$observedFrontend = "not requested"
$sealedSourceRoot = $null
$frontendAutomationNotBefore = $null
$frontendSmokeToken = [guid]::NewGuid().ToString("N")
$frontendSmokeChallenge = Join-Path $smokeRoot "system\frontend-smoke-challenge"
$frontendSmokeMarker = Join-Path $smokeRoot "system\frontend-smoke-ready"
$frontendSmokeStageNames = @(
    "frontend-smoke-data-root-ready",
    "frontend-smoke-components-ready",
    "frontend-smoke-resources-ready",
    "frontend-smoke-capabilities-ready",
    "frontend-smoke-xingshi-ready",
    "frontend-smoke-beichen-ready",
    "frontend-smoke-builder-ready",
    "frontend-smoke-native-setup",
    "frontend-smoke-native-window-shown",
    "frontend-smoke-page-loaded",
    "frontend-smoke-invoked",
    "frontend-smoke-ready"
)
$expectedFrontendTitle = ([string][char]0x6613) + ([string][char]0x8fb0)
$expectedFrontendContentTitle = $expectedFrontendTitle + " - Web " + ([string][char]0x5185) + ([string][char]0x5bb9)

try {
    if ($IsolateSealedProgram) {
        # resource-data belongs to the installation root, not YICHEN_DATA_ROOT.
        $sealedSourceRoot = $executableRoot
        $executableName = [IO.Path]::GetFileName($executable)
        $receiptPath = Join-Path $smokeRoot 'sealed-program-install.json'
        $executableRoot = New-SealedDesktopSmokeProgram $sealedSourceRoot $executableName $receiptPath
        $executable = Join-Path $executableRoot $executableName
    }
    # Some CI hosts provide both PATH and Path. Windows accepts that raw
    # environment block, but PowerShell Start-Process rejects the duplicate.
    try {
        [void](Get-ChildItem Env:)
    } catch [System.ArgumentException] {
        $duplicateUpperPath = $env:PATH
        Remove-Item Env:PATH -ErrorAction Stop
    }
    $env:YICHEN_DATA_ROOT = $smokeRoot
    $env:WEBVIEW2_USER_DATA_FOLDER = Join-Path $smokeRoot "webview2-profile"
    New-Item -ItemType Directory -Path (Split-Path -Parent $frontendSmokeChallenge) -Force | Out-Null
    Set-Content -LiteralPath $frontendSmokeChallenge -Value $frontendSmokeToken -Encoding ASCII -NoNewline
    Remove-Item Env:WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS -ErrorAction SilentlyContinue
    if ($ValidateFrontend) {
        Add-Type -AssemblyName UIAutomationClient
        Add-Type -AssemblyName UIAutomationTypes
        $process = Start-Process -FilePath $executable -WorkingDirectory $executableRoot -PassThru -WindowStyle Hidden -RedirectStandardOutput $stdoutPath -RedirectStandardError $stderrPath
        $processWindowCondition = [System.Windows.Automation.PropertyCondition]::new(
            [System.Windows.Automation.AutomationElement]::ProcessIdProperty,
            $process.Id
        )
        $frontendTitleCondition = [System.Windows.Automation.PropertyCondition]::new(
            [System.Windows.Automation.AutomationElement]::NameProperty,
            $expectedFrontendContentTitle
        )
        $frontendAutomationNotBefore = (Get-Date).AddSeconds(
            [Math]::Max(1, $StartupTimeoutSeconds - 5)
        )
    } else {
        $process = Start-Process -FilePath $executable -ArgumentList "--background" -WorkingDirectory $executableRoot -PassThru -WindowStyle Hidden -RedirectStandardOutput $stdoutPath -RedirectStandardError $stderrPath
    }
    $deadline = (Get-Date).AddSeconds($StartupTimeoutSeconds)
    $directoriesReady = $false
    $frontendReady = -not $ValidateFrontend
    do {
        Start-Sleep -Milliseconds 250
        $process.Refresh()
        if ($process.HasExited) {
            $stderr = if (Test-Path -LiteralPath $stderrPath) {
                Get-Content -LiteralPath $stderrPath -Raw
            } else {
                ""
            }
            throw "Desktop exited during launch. ExitCode=$($process.ExitCode) stderr=$stderr"
        }
        $requiredDirectories = @(
            "system",
            "identities",
            "workspaces",
            "postgres",
            "servers",
            "sidecars\beichen",
            "transfers",
            "module-staging",
            "backups",
            "logs"
        )
        $missing = $requiredDirectories | Where-Object {
            -not (Test-Path -LiteralPath (Join-Path $smokeRoot $_) -PathType Container)
        }
        $directoriesReady = -not $missing
        if ($ValidateFrontend -and -not $frontendReady) {
            # The IPC marker proves that the packaged React frontend invoked the
            # native bootstrap command. Querying UI Automation while WebView2 is
            # still mounting can itself stall accessibility initialization, so
            # use it only as a delayed fallback for older candidates.
            if (Test-Path -LiteralPath $frontendSmokeMarker -PathType Leaf) {
                try {
                    $observedToken = (Get-Content -LiteralPath $frontendSmokeMarker -Raw -Encoding UTF8).Trim()
                    if ($observedToken -eq $frontendSmokeToken) {
                        $frontendReady = $true
                        $observedFrontend = "frontend bootstrap IPC marker"
                    }
                } catch {
                    # A marker may be observed between creation and its short write.
                }
            }
            if (
                -not $frontendReady -and
                $null -ne $frontendAutomationNotBefore -and
                (Get-Date) -ge $frontendAutomationNotBefore
            ) {
                try {
                    $appWindows = [System.Windows.Automation.AutomationElement]::RootElement.FindAll(
                        [System.Windows.Automation.TreeScope]::Children,
                        $processWindowCondition
                    )
                    $matchingElement = $null
                    $observedNames = @()
                    foreach ($appWindow in $appWindows) {
                        if (-not [string]::IsNullOrWhiteSpace($appWindow.Current.Name)) {
                            $observedNames += $appWindow.Current.Name
                        }
                        $descendants = $appWindow.FindAll(
                            [System.Windows.Automation.TreeScope]::Descendants,
                            [System.Windows.Automation.Condition]::TrueCondition
                        )
                        foreach ($descendant in $descendants) {
                            if (-not [string]::IsNullOrWhiteSpace($descendant.Current.Name)) {
                                $observedNames += $descendant.Current.Name
                            }
                        }
                        $candidate = $appWindow.FindFirst(
                            [System.Windows.Automation.TreeScope]::Descendants,
                            $frontendTitleCondition
                        )
                        if ($null -ne $candidate) {
                            $matchingElement = $candidate
                            break
                        }
                    }
                    if ($null -ne $matchingElement) {
                        $frontendReady = $true
                        $observedFrontend = $matchingElement.Current.Name
                    } else {
                        $nameSummary = @($observedNames | Select-Object -Unique -First 12) -join "; "
                        $observedFrontend = if ([string]::IsNullOrWhiteSpace($nameSummary)) {
                            "mounted frontend accessibility title not ready"
                        } else {
                            "observed accessibility names: $nameSummary"
                        }
                    }
                } catch {
                    $observedFrontend = "frontend accessibility tree not ready"
                }
            }
        }
        if ($directoriesReady -and $frontendReady) {
            $passed = $true
            break
        }
    } while ((Get-Date) -lt $deadline)

    if (-not $passed) {
        $missingSummary = @($missing) -join ","
        $observedStages = @($frontendSmokeStageNames | Where-Object {
            $stagePath = Join-Path $smokeRoot "system\$_"
            if (-not (Test-Path -LiteralPath $stagePath -PathType Leaf)) {
                return $false
            }
            try {
                return (Get-Content -LiteralPath $stagePath -Raw -Encoding UTF8).Trim() -eq $frontendSmokeToken
            } catch {
                return $false
            }
        }) -join ","
        throw "Desktop launch did not reach the required runtime and packaged frontend. DirectoriesReady=$directoriesReady Missing=$missingSummary FrontendReady=$frontendReady Frontend=$observedFrontend Stages=$observedStages"
    }
    if ($IsolateSealedProgram) {
        $createdState = @(Get-ChildItem -LiteralPath $sealedSourceRoot -Force | Where-Object {
            $_.Name.TrimEnd([char[]]'. ') -in @('data', 'resource-data', 'runtime_state')
        })
        if ($createdState.Count) { throw 'Desktop smoke found forbidden state in the sealed source program.' }
    }
    if ($ValidateFrontend) {
        Write-Output "Desktop packaged frontend smoke passed: $observedFrontend"
    } else {
        Write-Output "Desktop launch smoke passed."
    }
} finally {
    if ($null -ne $process) {
        $process.Refresh()
        if (-not $process.HasExited) {
            Stop-Process -Id $process.Id -Force
            $process.WaitForExit()
        }
    }
    if ($null -eq $previousDataRoot) {
        Remove-Item Env:YICHEN_DATA_ROOT -ErrorAction SilentlyContinue
    } else {
        $env:YICHEN_DATA_ROOT = $previousDataRoot
    }
    if ($null -eq $previousWebViewArguments) {
        Remove-Item Env:WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS -ErrorAction SilentlyContinue
    } else {
        $env:WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS = $previousWebViewArguments
    }
    if ($null -eq $previousWebViewDataFolder) {
        Remove-Item Env:WEBVIEW2_USER_DATA_FOLDER -ErrorAction SilentlyContinue
    } else {
        $env:WEBVIEW2_USER_DATA_FOLDER = $previousWebViewDataFolder
    }
    if ($null -ne $duplicateUpperPath) {
        $env:PATH = $duplicateUpperPath
    }
    if ($passed -and -not $KeepArtifacts -and -not $IsolateSealedProgram) {
        $resolvedRuntimeState = (Resolve-Path $runtimeState).Path
        $resolvedSmokeRoot = (Resolve-Path $smokeRoot).Path
        if (
            $resolvedSmokeRoot.StartsWith($resolvedRuntimeState, [StringComparison]::OrdinalIgnoreCase) -and
            $resolvedSmokeRoot -ne $resolvedRuntimeState
        ) {
            foreach ($attempt in 1..20) {
                try {
                    Remove-Item -LiteralPath $resolvedSmokeRoot -Recurse -Force
                    break
                } catch {
                    if ($attempt -eq 20) {
                        throw
                    }
                    Start-Sleep -Milliseconds 250
                }
            }
        }
    } elseif (Test-Path -LiteralPath $smokeRoot) {
        Write-Output "Desktop launch artifacts retained at $smokeRoot"
    }
}
