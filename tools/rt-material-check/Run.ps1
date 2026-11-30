param(
    [string]$Dxc = 'dxc.exe',
    [string]$Dxv = 'dxv.exe'
)

$ErrorActionPreference = 'Stop'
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
& $probe $signature (Join-Path $shaderDirectory 'material.dxil')
if ($LASTEXITCODE) { throw 'Material parity failed' }

$negative = & $probe $signature (Join-Path $shaderDirectory 'material-negative.dxil') 2>&1
if ($LASTEXITCODE -eq 0 -or ($negative -join [Environment]::NewLine) -notmatch '2 GPU results differed') {
    $negative
    throw 'The negative control did not report the two material mismatches'
}
Write-Output 'Negative control detected two missing material acceptances.'
exit 0
