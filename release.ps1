# Builds the two files a GitHub release needs, into dist\.
# The builder's folders are stripped from the program, so no user name ships in it.
$ErrorActionPreference = 'Stop'
Set-Location $PSScriptRoot

# These flags replace the ones in .cargo\config.toml, so crt-static is repeated.
# The separator lets folders with spaces through.
$env:CARGO_ENCODED_RUSTFLAGS = @(
    '-C', 'target-feature=+crt-static',
    "--remap-path-prefix=$env:USERPROFILE=~",
    "--remap-path-prefix=$PSScriptRoot=."
) -join [char]0x1f

cargo build --release --offline
if ($LASTEXITCODE -ne 0) { throw 'The build failed.' }

$target = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { Join-Path $PSScriptRoot 'target' }
New-Item -ItemType Directory -Force dist | Out-Null
Copy-Item (Join-Path $target 'release\lumen.exe') dist\LumenSetup.exe -Force

$bytes = [IO.File]::ReadAllBytes((Join-Path $PSScriptRoot 'dist\LumenSetup.exe'))
$text = [Text.Encoding]::GetEncoding(28591).GetString($bytes)
if ($text.IndexOf($env:USERPROFILE, [StringComparison]::OrdinalIgnoreCase) -ge 0) {
    Remove-Item dist\LumenSetup.exe
    throw 'Your user folder is still in the program, so it was not kept.'
}

$hash = (Get-FileHash dist\LumenSetup.exe -Algorithm SHA256).Hash.ToLower()
Set-Content dist\LumenSetup.exe.sha256 "$hash  LumenSetup.exe" -Encoding ascii
"Ready in dist\: LumenSetup.exe and LumenSetup.exe.sha256"
