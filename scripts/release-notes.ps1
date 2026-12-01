param(
    [Parameter(Mandatory = $true)]
    [string]$Version,
    [string]$Changelog = "CHANGELOG.md",
    [string]$Output = "dist/release-notes.md"
)

$ErrorActionPreference = "Stop"

$clean = $Version -replace '^[vV]', ''
if ($clean -notmatch '^\d+\.\d+\.\d+') {
    throw "Unsupported version '$Version'; expected vX.Y.Z"
}

$text = Get-Content -Path $Changelog -Raw
$pattern = "(?ms)^## \[$([regex]::Escape($clean))\].*?(?=^## \[|\z)"
$match = [regex]::Match($text, $pattern)
if (-not $match.Success) {
    throw "$Changelog has no section for $clean"
}

$directory = Split-Path -Parent $Output
if ($directory) {
    New-Item -ItemType Directory -Force -Path $directory | Out-Null
}
$match.Value.TrimEnd() + "`n" | Set-Content -Path $Output -Encoding utf8
Write-Host "release notes for $clean written to $Output"
