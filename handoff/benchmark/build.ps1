param([ValidateSet('control','candidate','diagnostics')][string]$Variant='control')
$ErrorActionPreference='Stop'
$lab=Split-Path $PSScriptRoot -Parent
$env:PATH="$lab\tools\rust\bin;$lab\tools\mingw64\bin;$env:PATH"
$env:CARGO_HOME="$lab\tools\cargo-home"
$env:CARGO_ENCODED_RUSTFLAGS=@('-C',"linker=$lab\tools\rust\lib\rustlib\x86_64-pc-windows-gnu\bin\rust-lld.exe",'-C','link-self-contained=yes') -join [char]31
Push-Location "$lab\$Variant"
try {
    if ($Variant -eq 'diagnostics') { cargo build --offline --locked --profile diag --features diagnostics -p victory }
    else { cargo build --offline --locked --release -p victory }
    if ($LASTEXITCODE) { throw 'Сборка не удалась' }
} finally { Pop-Location }
