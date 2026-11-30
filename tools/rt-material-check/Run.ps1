param(
    [string]$Dxc = 'dxc.exe',
    [string]$Dxv = 'dxv.exe',
    [switch]$Refit,
    [switch]$QueueOrder,
    [switch]$LateBinding
)

$ErrorActionPreference = 'Stop'
if ($Refit -and ($QueueOrder -or $LateBinding)) { throw 'Choose only one scenario' }
$PSNativeCommandUseErrorActionPreference = $false
$root = $PSScriptRoot
$target = Join-Path $root '../../target/rt-material-check'
$shaderDirectory = Join-Path $target 'shaders'
[IO.Directory]::CreateDirectory($shaderDirectory) | Out-Null

$source = Join-Path $root 'query.hlsl'
foreach ($name in @('material', 'material-negative')) {
    $defines = @()
    if ($name -eq 'material-negative') { $defines = @('-D', 'PROBE_MATERIAL_NEGATIVE=1') }
    $shader = Join-Path $shaderDirectory "$name.dxil"
    & $Dxc -T cs_6_5 -E main -O3 @defines -Fo $shader $source
    if ($LASTEXITCODE) { throw "Shader compile failed for $name" }
    & $Dxv $shader
    if ($LASTEXITCODE) { throw "DXIL validation failed for $name" }
}
$signature = Join-Path $shaderDirectory 'root.bin'
& $Dxc -T cs_6_5 -E main -extractrootsignature -Fo $signature $source
if ($LASTEXITCODE) { throw 'Root signature extraction failed' }

cargo build --locked --release --manifest-path (Join-Path $root 'Cargo.toml') --target-dir $target
if ($LASTEXITCODE) { throw 'Material test build failed' }
$probe = Join-Path $target 'release/bvh64-native-check.exe'
$scenario = @()
$expectedMismatches = 2
if ($Refit) {
    $scenario = @('refit')
    $expectedMismatches = 3
}
if ($QueueOrder -or $LateBinding) {
    $queueMode = if ($LateBinding) { 'queue-indirect' } else { 'queue' }
    $scenario = @($queueMode)
    $expectedMismatches = 3
}
& $probe $signature (Join-Path $shaderDirectory 'material.dxil') @scenario
if ($LASTEXITCODE) { throw 'Material parity failed' }

$negative = & $probe $signature (Join-Path $shaderDirectory 'material-negative.dxil') @scenario 2>&1
if ($LASTEXITCODE -eq 0 -or ($negative -join [Environment]::NewLine) -notmatch "\b$expectedMismatches GPU results differed\b") {
    $negative
    throw "The negative control did not report $expectedMismatches material mismatches"
}
Write-Output "Negative control detected $expectedMismatches missing material acceptances."
if ($QueueOrder -or $LateBinding) {
    $stale = & $probe $signature (Join-Path $shaderDirectory 'material.dxil') "$queueMode-stale" 2>&1
    if ($LASTEXITCODE -eq 0 -or ($stale -join [Environment]::NewLine) -notmatch '\b2 GPU results differed in queue order\b') {
        $stale
        throw 'The stale scene control did not find two mismatches'
    }
    Write-Output 'Negative control detected two hits affected by using a stale scene.'
}
exit 0
