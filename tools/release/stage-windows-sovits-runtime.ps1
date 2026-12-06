#requires -Version 7.0
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$SourceRoot,
    [string]$ResourceRoot,
    [switch]$VerifyOnly,
    [switch]$LocalOnly
)

& (Join-Path $PSScriptRoot 'stage-windows-sovits-native-files.ps1') `
    -Kind runtime -SourceRoot $SourceRoot -ResourceRoot $ResourceRoot -VerifyOnly:$VerifyOnly -LocalOnly:$LocalOnly
