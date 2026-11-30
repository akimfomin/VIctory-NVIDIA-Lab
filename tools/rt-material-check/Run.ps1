param(
    [string]$Dxc = 'dxc.exe',
    [string]$Dxv = 'dxv.exe',
    [switch]$Refit,
    [switch]$QueueOrder,
    [switch]$LateBinding,
    [switch]$Fallback,
    [switch]$ReplayGate
)

$ErrorActionPreference = 'Stop'
if (@($Refit, $QueueOrder, $LateBinding, $Fallback, $ReplayGate).Where({ $_ }).Count -gt 1) { throw 'Choose only one scenario' }
$PSNativeCommandUseErrorActionPreference = $false
$root = $PSScriptRoot
$target = Join-Path $root '../../target/rt-material-check'
$shaderDirectory = Join-Path $target 'shaders'
[IO.Directory]::CreateDirectory($shaderDirectory) | Out-Null

$source = Join-Path $root 'query.hlsl'
$variants = if ($Fallback) { @('material', 'fallback') } else { @('material', 'material-negative') }
foreach ($name in $variants) {
    $defines = @()
    if ($name -eq 'material-negative') { $defines = @('-D', 'PROBE_MATERIAL_NEGATIVE=1') }
    if ($Fallback) {
        $defines = if ($name -eq 'material') { @('-D', 'PROBE_SELECTION=1') } else { @('-D', 'PROBE_FALLBACK=1') }
    }
    $shader = Join-Path $shaderDirectory "$name.dxil"
    & $Dxc -T cs_6_5 -E main -O3 @defines -Fo $shader $source
    if ($LASTEXITCODE) { throw "Shader compile failed for $name" }
    & $Dxv $shader
    if ($LASTEXITCODE) { throw "DXIL validation failed for $name" }
}
if ($Fallback) {
    $gateSource = Join-Path $root 'scene-gate.hlsl'
    $gateShader = Join-Path $shaderDirectory 'scene-gate.dxil'
    $gateRoot = Join-Path $shaderDirectory 'scene-gate-root.bin'
    & $Dxc -T cs_6_5 -E main -O3 -Fo $gateShader $gateSource
    if ($LASTEXITCODE) { throw 'Scene predicate compilation failed' }
    & $Dxv $gateShader
    if ($LASTEXITCODE) { throw 'Scene predicate validation failed' }
    & $Dxc -T cs_6_5 -E main -extractrootsignature -Fo $gateRoot $gateSource
    if ($LASTEXITCODE) { throw 'Scene predicate root signature extraction failed' }
}
$signature = Join-Path $shaderDirectory 'root.bin'
$rootDefines = @()
if ($Fallback) { $rootDefines = @('-D', 'PROBE_SELECTION=1') }
& $Dxc -T cs_6_5 -E main @rootDefines -extractrootsignature -Fo $signature $source
if ($LASTEXITCODE) { throw 'Root signature extraction failed' }

cargo build --locked --release --manifest-path (Join-Path $root 'Cargo.toml') --target-dir $target
if ($LASTEXITCODE) { throw 'Material test build failed' }
$probe = Join-Path $target 'release/bvh64-native-check.exe'
if ($ReplayGate) {
    & $probe $signature (Join-Path $shaderDirectory 'material.dxil') 'replay-gate'
    if ($LASTEXITCODE) { throw 'Queue-ordered replay predicate failed' }
    exit 0
}
if ($Fallback) {
    $native = Join-Path $shaderDirectory 'material.dxil'
    $reference = Join-Path $shaderDirectory 'fallback.dxil'
    $previousFallback = $env:VICTORY_RT_CHECK_FALLBACK_SHADER
    $previousSwap = $env:VICTORY_RT_CHECK_SWAP_TLAS
    try {
        $env:VICTORY_RT_CHECK_FALLBACK_SHADER = $reference
        $env:VICTORY_RT_CHECK_SWAP_TLAS = '0'
        & $probe $signature $native 'queue-indirect'
        if ($LASTEXITCODE) { throw 'Exact GPU path selection failed' }
        $wrong = & $probe $signature $native 'queue-indirect-stale' 2>&1
        if ($LASTEXITCODE -eq 0 -or ($wrong -join [Environment]::NewLine) -notmatch '\b6 GPU results differed in queue order\b') {
            $wrong
            throw 'Wrongly accepting the old scene did not change the expected six hits'
        }
        $env:VICTORY_RT_CHECK_SWAP_TLAS = '1'
        $wrong = & $probe $signature $native 'queue-indirect' 2>&1
        if ($LASTEXITCODE -eq 0 -or ($wrong -join [Environment]::NewLine) -notmatch '\b28 GPU results differed in queue order\b') {
            $wrong
            throw 'Swapping two distinct scene bindings did not change the expected results'
        }
        $wrong
    } finally {
        $env:VICTORY_RT_CHECK_FALLBACK_SHADER = $previousFallback
        $env:VICTORY_RT_CHECK_SWAP_TLAS = $previousSwap
    }
    Write-Output 'Negative controls detected a stale generation and swapped scene bindings.'
    exit 0
}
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
