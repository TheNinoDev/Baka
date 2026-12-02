param(
    [string]$Directory = (Join-Path $PSScriptRoot "..\models\smollm2-360m-instruct-q4_k_m")
)

$ErrorActionPreference = "Stop"

$expectedTotal = 270590880
$expectedFullHash = "2fa3f013dcdd7b99f9b237717fa0b12d75bbb89984cc1274be1471a465bac9c2"
$expectedParts = @{
    "smollm2-360m-instruct-q4_k_m.gguf.part01" = "311d8ce48c09bdadd5941ae723cd8c81d434ed9556729ee1bfdf149459f2ba74"
    "smollm2-360m-instruct-q4_k_m.gguf.part02" = "f078eb9a729a02a7e24934974cb0bc9b9637bda4888eae7421536bf42eaa0f37"
    "smollm2-360m-instruct-q4_k_m.gguf.part03" = "835f723b11ef287812d07dccbca4007e4697a16d70e081f38f6d3b69f2ceba08"
    "smollm2-360m-instruct-q4_k_m.gguf.part04" = "cca96cf0246a9ba229c96eaae7b3c3a97c1949caa00335534612bcd673a8ccec"
    "smollm2-360m-instruct-q4_k_m.gguf.part05" = "9ac77ee2fd7dedc958ca23532ebde119ee15878926bbb44474fe6a92d0ac72cd"
    "smollm2-360m-instruct-q4_k_m.gguf.part06" = "a7ba1e86657b62ec26d111656d328180a46b21ea4dd98d0582fe00d7b9025367"
}

$Directory = [IO.Path]::GetFullPath($Directory)
$partsFile = Join-Path $Directory "parts.txt"
if (-not (Test-Path -LiteralPath $partsFile -PathType Leaf)) {
    throw "parts.txt not found in $Directory"
}

$names = @(Get-Content -LiteralPath $partsFile |
    ForEach-Object { $_.Trim() } |
    Where-Object { $_ -and -not $_.StartsWith("#") })
if ($names.Count -ne $expectedParts.Count) {
    throw "parts.txt lists $($names.Count) parts, expected $($expectedParts.Count)"
}

$total = 0L
foreach ($name in $names) {
    $path = Join-Path $Directory $name
    if (-not (Test-Path -LiteralPath $path -PathType Leaf)) {
        throw "missing part $name"
    }
    $hash = (Get-FileHash -LiteralPath $path -Algorithm SHA256).Hash.ToLowerInvariant()
    if ($hash -ne $expectedParts[$name]) {
        throw "$name has SHA-256 $hash, expected $($expectedParts[$name])"
    }
    $total += (Get-Item -LiteralPath $path).Length
}
if ($total -ne $expectedTotal) {
    throw "parts total $total bytes, expected $expectedTotal"
}

$output = Join-Path (Split-Path -Parent $Directory) "smollm2-360m-instruct-q4_k_m.gguf"
$temp = "$output.tmp"
if (Test-Path -LiteralPath $temp) {
    Remove-Item -LiteralPath $temp -Force
}

$stream = [IO.File]::Create($temp)
try {
    foreach ($name in $names) {
        $input = [IO.File]::OpenRead((Join-Path $Directory $name))
        try {
            $input.CopyTo($stream)
        } finally {
            $input.Dispose()
        }
    }
} finally {
    $stream.Dispose()
}

$fullHash = (Get-FileHash -LiteralPath $temp -Algorithm SHA256).Hash.ToLowerInvariant()
if ($fullHash -ne $expectedFullHash) {
    Remove-Item -LiteralPath $temp -Force
    throw "assembled file has SHA-256 $fullHash, expected $expectedFullHash"
}

Move-Item -LiteralPath $temp -Destination $output -Force
Write-Host "assembled $output ($total bytes, SHA-256 $fullHash)"
