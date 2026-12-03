[CmdletBinding()]
param(
    [ValidateSet('Debug', 'Release')]
    [string] $Configuration = 'Release',
    [switch] $Offline,
    [switch] $SkipFrontendRestore
)

$ErrorActionPreference = 'Stop'
if ([Environment]::OSVersion.Platform -ne [PlatformID]::Win32NT) {
    throw 'This script builds the Windows x64 Tauri preview.'
}

$project = Split-Path -Parent $PSScriptRoot
$frontend = Join-Path $project 'fe'
$tauri = Join-Path $project 'src-tauri'
$manifest = Join-Path $tauri 'Cargo.toml'
$targetDir = Join-Path $tauri 'target'
$target = 'x86_64-pc-windows-msvc'
$npm = (Get-Command npm.cmd -CommandType Application).Source

$cargoCommand = Get-Command cargo.exe -CommandType Application -ErrorAction SilentlyContinue
if ($cargoCommand) {
    $cargo = $cargoCommand.Source
} else {
    $cargo = Join-Path $env:USERPROFILE '.cargo\bin\cargo.exe'
    if (-not (Test-Path -LiteralPath $cargo -PathType Leaf)) {
        throw 'Cargo was not found on PATH or in the default Rustup installation.'
    }
}

Push-Location $frontend
try {
    if ($SkipFrontendRestore) {
        if (-not (Test-Path -LiteralPath 'node_modules' -PathType Container)) {
            throw 'Run without -SkipFrontendRestore before reusing frontend dependencies.'
        }
    } else {
        $restoreArgs = @('ci', '--no-audit')
        if ($Offline) { $restoreArgs += '--offline' }
        & $npm @restoreArgs
        if ($LASTEXITCODE -ne 0) { throw 'Frontend dependency restore failed.' }
    }
    & $npm run build
    if ($LASTEXITCODE -ne 0) { throw 'Frontend build failed.' }
} finally {
    Pop-Location
}

# Cargo with custom-protocol embeds the Vite build without a dev server or
# invoking a Tauri installer/bundler. The preview uses its separate AppData ID.
$buildArgs = @(
    'build', '--locked', '--manifest-path', $manifest, '--target-dir', $targetDir,
    '--target', $target, '--features', 'tauri/custom-protocol'
)
if ($Configuration -eq 'Release') { $buildArgs += '--release' }
if ($Offline) { $buildArgs += '--offline' }

Push-Location $tauri
try {
    & $cargo @buildArgs
    if ($LASTEXITCODE -ne 0) { throw 'Rust/Tauri build failed.' }
} finally {
    Pop-Location
}

$profile = $Configuration.ToLowerInvariant()
$exe = Join-Path $targetDir "$target\$profile\phuc-son-desktop.exe"
if (-not (Test-Path -LiteralPath $exe -PathType Leaf)) {
    throw 'Cargo completed without producing the expected preview executable.'
}
$hash = Get-FileHash -LiteralPath $exe -Algorithm SHA256
Write-Host "Tauri preview executable: $exe"
Write-Host "SHA256: $($hash.Hash)"
