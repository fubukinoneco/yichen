#requires -Version 7.0

[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$ToolPackageRoot
)

$ErrorActionPreference = "Stop"
Set-StrictMode -Version Latest
$projectRoot = (Resolve-Path (Join-Path $PSScriptRoot "..\..")).Path
. (Join-Path $projectRoot "tools\powershell\file-hash.ps1")

if ([System.IO.Path]::IsPathRooted($ToolPackageRoot)) {
    $toolPackageRoot = [System.IO.Path]::GetFullPath($ToolPackageRoot)
} else {
    $toolPackageRoot = [System.IO.Path]::GetFullPath((Join-Path (Get-Location).Path $ToolPackageRoot))
}
if (-not (Test-Path -LiteralPath $toolPackageRoot -PathType Container)) {
    throw "Resource tool-package root is unavailable: $toolPackageRoot"
}
$rootItem = Get-Item -LiteralPath $toolPackageRoot -Force
if (($rootItem.Attributes -band [System.IO.FileAttributes]::ReparsePoint) -ne 0) {
    throw "Resource tool-package root must not be a reparse point: $toolPackageRoot"
}

$stage1V4FactHintMarker = -join @(
    [char]0x6682,
    [char]0x65e0,
    [char]0x4f7f,
    [char]0x7528
)
$stage1V5FactHintMarker = -join @(
    [char]0x7f3a,
    [char]0x5931,
    [char]0x6765,
    [char]0x6e90
)
$stage1V3FactHintMarker = "dirty=2" + [char]0x3001 + "value=null"
$stage1V2FactHintMarker = (
    "dirty=2 " +
    [char]0x7684 +
    " value " +
    (-join @(
        [char]0x5fc5,
        [char]0x987b,
        [char]0x662f,
        [char]0x65e0,
        [char]0x5f15,
        [char]0x53f7
    )) +
    " JSON null"
)
$stage1Expected = @(
    [ordered]@{
        RelativePath = "resource_index.stage1\manifest.json"
        PackageVersion = 5
        PackageDigest = "a5abc394dbcd04fb5b6cc324e8be7661f812f4b953a7a2b5e56ff1434a6945b0"
        FileSha256 = "d00142f118ccc38eeca2f0910756f53a0a1366d28cafd698003bf515ba591b16"
        FactHintMarker = $stage1V5FactHintMarker
    },
    [ordered]@{
        RelativePath = "resource_index.stage1\versions\4\manifest.json"
        PackageVersion = 4
        PackageDigest = "94b2e92b67525b2d512711d2f276d1432350c8ff1579456b2f3dbd83882cb636"
        FileSha256 = "8d4ff6cbb636a6a36c611c2d0a1270f46553d13e3407b5be57d78c346e9f69eb"
        FactHintMarker = $stage1V4FactHintMarker
    },
    [ordered]@{
        RelativePath = "resource_index.stage1\versions\3\manifest.json"
        PackageVersion = 3
        PackageDigest = "f6f52c81010524d1886905dc96cc3384a09f7ce274a74920e4f9a4d446b2a1e5"
        FileSha256 = "c71750e1d496764f3bc81b9c4bd833498b552e0cff2226f08c55bb9e57d3cf15"
        FactHintMarker = $stage1V3FactHintMarker
    },
    [ordered]@{
        RelativePath = "resource_index.stage1\versions\2\manifest.json"
        PackageVersion = 2
        PackageDigest = "ec9df8ad6815d98b4615b6d0024cfc548f32284a48ca7ec55c1de281d3fd6506"
        FileSha256 = "f29afeca3b03a7730d7e5294653a840237f9c20e48d9966506520be8650692bf"
        FactHintMarker = $stage1V2FactHintMarker
    },
    [ordered]@{
        RelativePath = "resource_index.stage1\versions\1\manifest.json"
        PackageVersion = 1
        PackageDigest = "e7478392d20e42c0e1d333c2320469b14bf51390eb8b0ef7773418a9e2c5cfb6"
        FileSha256 = "01be924e9ccc6708a329f22a05535498f62f4f63021fbba15bddd19ac7ed952f"
        FactHintMarker = "resource_stage1_submit_fact_row"
    }
)
$stage2Expected = @(
    [ordered]@{
        RelativePath = "resource_index.stage2\manifest.json"
        PackageVersion = 6
        PackageDigest = "3632df142cc0ea7d810041378e08bae332882da722dd81141feed49155337177"
        FileSha256 = "9543997fe37071f089814e3b6b98be0d852ce2db53550f5edab3fac0624773f1"
        CompletionPredicateRequired = $true
    },
    [ordered]@{
        RelativePath = "resource_index.stage2\versions\5\manifest.json"
        PackageVersion = 5
        PackageDigest = "f2efd8932a2a3899ccfeb504d73f679fcce7ad7e8278efa4458fe6365a3d3d38"
        FileSha256 = "db827676a7ed829d7beed2ad7550ea69eb2ba7ff1b50beee8e17cb09d0786f23"
        CompletionPredicateRequired = $false
    }
)
$stage3Expected = @(
    [ordered]@{
        RelativePath = "resource_index.stage3\manifest.json"
        PackageVersion = 3
        PackageDigest = "772681cdb193cb27112686d40cbb4083197083b595ecf11922dfda856e2bb79f"
        FileSha256 = "88c26982adcfcea3c8a34a798402a2b08bc8d1d0bee52e36fc85d6f8bd6ad5a2"
        CompletionPredicateRequired = $true
    },
    [ordered]@{
        RelativePath = "resource_index.stage3\versions\2\manifest.json"
        PackageVersion = 2
        PackageDigest = "7fa1e2128392337f7f8b63df0e3a616b00dafef7d61f514ee1a1cf939299a18c"
        FileSha256 = "a1fb68646a5b4cb73f839bd26d6ba780b77befa1c056a2f12e9fa846c0a91705"
        CompletionPredicateRequired = $true
    },
    [ordered]@{
        RelativePath = "resource_index.stage3\versions\1\manifest.json"
        PackageVersion = 1
        PackageDigest = "164b2a126c481412f09211da32428990b8f19ae8fb34512afb5855a435f37fb6"
        FileSha256 = "f893f5d73395ccbdd05f71b7dcd59c14a3ae363df6480f811cc61449d4cc7d3e"
        CompletionPredicateRequired = $false
    }
)
$strictUtf8 = New-Object System.Text.UTF8Encoding($false, $true)
$stage1ExpectedHandlers = [ordered]@{
    resource_stage1_read_directory = "resource.stage1.read_directory"
    resource_stage1_read_directory_full_page = "resource.stage1.read_directory_full_page"
    resource_stage1_complete_structure = "resource.stage1.complete_structure"
    resource_stage1_submit_fact_row = "resource.stage1.submit_fact_row"
}
$stage2ExpectedHandlers = [ordered]@{
    search_baidu_baike = "resource.stage2.search_baidu_baike"
    read_baidu_baike = "resource.stage2.read_baidu_baike"
    search_wikipedia = "resource.stage2.search_wikipedia"
    read_wikipedia_page = "resource.stage2.read_wikipedia_page"
    read_web_page_full = "resource.stage2.read_web_page_full"
    submit_stage2_node_result = "resource.stage2.submit_stage2_node_result"
}
$stage3ExpectedHandlers = [ordered]@{
    resource_stage3_read = "resource.stage3.resource_stage3_read"
    resource_stage3_write = "resource.stage3.resource_stage3_write"
}

foreach ($contract in $stage1Expected) {
    $manifestPath = Join-Path $toolPackageRoot $contract.RelativePath
    if (-not (Test-Path -LiteralPath $manifestPath -PathType Leaf)) {
        throw "Required resource tool-package manifest is unavailable: $manifestPath"
    }
    $manifestItem = Get-Item -LiteralPath $manifestPath -Force
    if (($manifestItem.Attributes -band [System.IO.FileAttributes]::ReparsePoint) -ne 0) {
        throw "Resource tool-package manifest must not be a reparse point: $manifestPath"
    }
    $actualFileSha256 = Get-Sha256Hex -LiteralPath $manifestPath
    if ($actualFileSha256 -ne $contract.FileSha256) {
        throw "Resource tool-package manifest bytes do not match the immutable release contract: $manifestPath"
    }

    $bytes = [System.IO.File]::ReadAllBytes($manifestPath)
    if (
        $bytes.Length -ge 3 -and
        $bytes[0] -eq 0xef -and
        $bytes[1] -eq 0xbb -and
        $bytes[2] -eq 0xbf
    ) {
        throw "Resource tool-package manifest must be UTF-8 without BOM: $manifestPath"
    }
    try {
        $manifest = ($strictUtf8.GetString($bytes) | ConvertFrom-Json -ErrorAction Stop)
    } catch {
        throw "Resource tool-package manifest is not valid strict UTF-8 JSON: $manifestPath"
    }
    if (
        [string]$manifest.schema_id -ne "yichen.llm_workbench.tool_package.v1" -or
        [int]$manifest.schema_version -ne 1 -or
        [string]$manifest.package_id -ne "resource_index.stage1" -or
        [int]$manifest.package_version -ne [int]$contract.PackageVersion -or
        [string]$manifest.package_digest -ne [string]$contract.PackageDigest -or
        [string]$manifest.owner_module -ne "resource_index"
    ) {
        throw "Resource Stage 1 tool-package identity does not match the release contract: $manifestPath"
    }

    $tools = @($manifest.tools)
    if ($tools.Count -ne $stage1ExpectedHandlers.Count) {
        throw "Resource Stage 1 tool-package handler set is incomplete: $manifestPath"
    }
    foreach ($toolName in $stage1ExpectedHandlers.Keys) {
        $matches = @($tools | Where-Object { [string]$_.name -ceq $toolName })
        if (
            $matches.Count -ne 1 -or
            [string]$matches[0].handler_ref -cne [string]$stage1ExpectedHandlers[$toolName] -or
            [string]$matches[0].host_operation -cne "llm.workbench.tool_packages.call"
        ) {
            throw "Resource Stage 1 tool-package handler contract is invalid: $manifestPath"
        }
    }
    $factTool = @($tools | Where-Object { [string]$_.name -ceq "resource_stage1_submit_fact_row" })[0]
    if ([string]$factTool.exposure_planning_hint -cnotlike "*$($contract.FactHintMarker)*") {
        throw "Resource Stage 1 fact hint does not match the release contract: $manifestPath"
    }
}

foreach ($contract in $stage2Expected) {
    $manifestPath = Join-Path $toolPackageRoot $contract.RelativePath
    if (-not (Test-Path -LiteralPath $manifestPath -PathType Leaf)) {
        throw "Required resource tool-package manifest is unavailable: $manifestPath"
    }
    $manifestItem = Get-Item -LiteralPath $manifestPath -Force
    if (($manifestItem.Attributes -band [System.IO.FileAttributes]::ReparsePoint) -ne 0) {
        throw "Resource tool-package manifest must not be a reparse point: $manifestPath"
    }
    $actualFileSha256 = Get-Sha256Hex -LiteralPath $manifestPath
    if ($actualFileSha256 -ne $contract.FileSha256) {
        throw "Resource tool-package manifest bytes do not match the immutable release contract: $manifestPath"
    }

    $bytes = [System.IO.File]::ReadAllBytes($manifestPath)
    if (
        $bytes.Length -ge 3 -and
        $bytes[0] -eq 0xef -and
        $bytes[1] -eq 0xbb -and
        $bytes[2] -eq 0xbf
    ) {
        throw "Resource tool-package manifest must be UTF-8 without BOM: $manifestPath"
    }
    try {
        $manifest = ($strictUtf8.GetString($bytes) | ConvertFrom-Json -ErrorAction Stop)
    } catch {
        throw "Resource tool-package manifest is not valid strict UTF-8 JSON: $manifestPath"
    }
    if (
        [string]$manifest.schema_id -ne "yichen.llm_workbench.tool_package.v1" -or
        [int]$manifest.schema_version -ne 1 -or
        [string]$manifest.package_id -ne "resource_index.stage2" -or
        [int]$manifest.package_version -ne [int]$contract.PackageVersion -or
        [string]$manifest.package_digest -ne [string]$contract.PackageDigest -or
        [string]$manifest.owner_module -ne "resource_index"
    ) {
        throw "Resource Stage 2 tool-package identity does not match the release contract: $manifestPath"
    }

    $tools = @($manifest.tools)
    if ($tools.Count -ne $stage2ExpectedHandlers.Count) {
        throw "Resource Stage 2 tool-package handler set is incomplete: $manifestPath"
    }
    foreach ($toolName in $stage2ExpectedHandlers.Keys) {
        $matches = @($tools | Where-Object { [string]$_.name -ceq $toolName })
        if (
            $matches.Count -ne 1 -or
            [string]$matches[0].handler_ref -cne [string]$stage2ExpectedHandlers[$toolName] -or
            [string]$matches[0].host_operation -cne "llm.workbench.tool_packages.call"
        ) {
            throw "Resource Stage 2 tool-package handler contract is invalid: $manifestPath"
        }
    }

    $submitTool = @($tools | Where-Object { [string]$_.name -ceq "submit_stage2_node_result" })[0]
    $completionProperty = $submitTool.PSObject.Properties["completes_run_on_success_when"]
    $legacyCompletionProperty = $submitTool.PSObject.Properties["completes_run_on_success"]
    if ($contract.CompletionPredicateRequired) {
        if (
            $null -eq $completionProperty -or
            [string]$completionProperty.Value.result_json_pointer -cne "/accepted" -or
            $completionProperty.Value.equals -ne $true
        ) {
            throw "Resource Stage 2 completion predicate is unavailable: $manifestPath"
        }
    } elseif (
        $null -ne $completionProperty -or
        $null -eq $legacyCompletionProperty -or
        [bool]$legacyCompletionProperty.Value -ne $true
    ) {
        throw "Immutable Resource Stage 2 v5 completion semantics changed: $manifestPath"
    }
}

foreach ($contract in $stage3Expected) {
    $manifestPath = Join-Path $toolPackageRoot $contract.RelativePath
    if (-not (Test-Path -LiteralPath $manifestPath -PathType Leaf)) {
        throw "Required resource tool-package manifest is unavailable: $manifestPath"
    }
    $manifestItem = Get-Item -LiteralPath $manifestPath -Force
    if (($manifestItem.Attributes -band [System.IO.FileAttributes]::ReparsePoint) -ne 0) {
        throw "Resource tool-package manifest must not be a reparse point: $manifestPath"
    }
    $actualFileSha256 = Get-Sha256Hex -LiteralPath $manifestPath
    if ($actualFileSha256 -ne $contract.FileSha256) {
        throw "Resource tool-package manifest bytes do not match the immutable release contract: $manifestPath"
    }

    $bytes = [System.IO.File]::ReadAllBytes($manifestPath)
    if (
        $bytes.Length -ge 3 -and
        $bytes[0] -eq 0xef -and
        $bytes[1] -eq 0xbb -and
        $bytes[2] -eq 0xbf
    ) {
        throw "Resource tool-package manifest must be UTF-8 without BOM: $manifestPath"
    }
    try {
        $manifest = ($strictUtf8.GetString($bytes) | ConvertFrom-Json -ErrorAction Stop)
    } catch {
        throw "Resource tool-package manifest is not valid strict UTF-8 JSON: $manifestPath"
    }
    if (
        [string]$manifest.schema_id -ne "yichen.llm_workbench.tool_package.v1" -or
        [int]$manifest.schema_version -ne 1 -or
        [string]$manifest.package_id -ne "resource_index.stage3" -or
        [int]$manifest.package_version -ne [int]$contract.PackageVersion -or
        [string]$manifest.package_digest -ne [string]$contract.PackageDigest -or
        [string]$manifest.owner_module -ne "resource_index"
    ) {
        throw "Resource Stage 3 tool-package identity does not match the release contract: $manifestPath"
    }

    $tools = @($manifest.tools)
    if ($tools.Count -ne $stage3ExpectedHandlers.Count) {
        throw "Resource Stage 3 tool-package handler set is incomplete: $manifestPath"
    }
    foreach ($toolName in $stage3ExpectedHandlers.Keys) {
        $matches = @($tools | Where-Object { [string]$_.name -ceq $toolName })
        if (
            $matches.Count -ne 1 -or
            [string]$matches[0].handler_ref -cne [string]$stage3ExpectedHandlers[$toolName] -or
            [string]$matches[0].host_operation -cne "llm.workbench.tool_packages.call"
        ) {
            throw "Resource Stage 3 tool-package handler contract is invalid: $manifestPath"
        }
    }

    $writeTool = @($tools | Where-Object { [string]$_.name -ceq "resource_stage3_write" })[0]
    $completionProperty = $writeTool.PSObject.Properties["completes_run_on_success_when"]
    if ($contract.CompletionPredicateRequired) {
        if (
            $null -eq $completionProperty -or
            [string]$completionProperty.Value.result_json_pointer -cne "/finalized" -or
            $completionProperty.Value.equals -ne $true
        ) {
            throw "Resource Stage 3 completion predicate is unavailable: $manifestPath"
        }
    } elseif (
        $null -ne $completionProperty -or
        @($tools | Where-Object {
            $property = $_.PSObject.Properties["completes_run_on_success"]
            $null -ne $property -and [bool]$property.Value
        }).Count -ne 0
    ) {
        throw "Immutable Resource Stage 3 v1 completion semantics changed: $manifestPath"
    }
}

Write-Output "Resource Stage 1, Stage 2, and Stage 3 current and legacy tool-package compatibility passed: $toolPackageRoot"
