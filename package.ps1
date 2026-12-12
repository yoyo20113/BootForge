# Builds the version to share with other people:
#   dist\BootForge-<version>.zip  (BootForge.exe + LISEZMOI.txt)
# The exe needs nothing else installed (C runtime built in) and contains no path of this PC
# (user name, folders). Run:  powershell -ExecutionPolicy Bypass -File .\package.ps1
param([switch]$KeepBuild)
$ErrorActionPreference = 'Stop'
$root = $PSScriptRoot
Set-Location $root

$version = (Select-String -Path Cargo.toml -Pattern '^version = "(.+)"').Matches[0].Groups[1].Value
$build = Join-Path $root 'target\dist'

# --- Build ------------------------------------------------------------------
# crt-static: no "VCRUNTIME140.dll is missing" on a PC without the Visual C++ Redistributable.
# remap-path-prefix: the paths of this PC are replaced in the exe (the last match wins, so the
# project folder, inside the user folder, is listed after it).
$flags = @('-C', 'target-feature=+crt-static', "--remap-path-prefix=$env:USERPROFILE=~")
if ($env:CARGO_HOME) { $flags += "--remap-path-prefix=$env:CARGO_HOME=cargo" }
$flags += "--remap-path-prefix=$root=bootforge"
$env:CARGO_ENCODED_RUSTFLAGS = $flags -join [char]0x1f
$env:CARGO_TARGET_DIR = $build
Remove-Item Env:BOOTFORGE_NO_ADMIN -ErrorAction SilentlyContinue # the real version asks for admin rights
cargo build --release
if ($LASTEXITCODE -ne 0) { throw "Build failed." }
$exe = Join-Path $build 'release\bootforge.exe'

# --- Checks -----------------------------------------------------------------
$text = [Text.Encoding]::GetEncoding(28591).GetString([IO.File]::ReadAllBytes($exe))
foreach ($s in @($env:USERPROFILE, $root, "\$env:USERNAME\", "/$env:USERNAME/")) {
    if ($text.IndexOf($s, [StringComparison]::OrdinalIgnoreCase) -ge 0) { throw "The exe still contains '$s'." }
}
if ($text.IndexOf('VCRUNTIME140.dll', [StringComparison]::OrdinalIgnoreCase) -ge 0) { throw "The exe still needs VCRUNTIME140.dll." }

# --- Zip --------------------------------------------------------------------
$dist = Join-Path $root 'dist'
$name = "BootForge-$version"
$stage = Join-Path $dist $name
if (Test-Path $stage) { Remove-Item $stage -Recurse -Force }
New-Item -ItemType Directory -Force $stage | Out-Null
Copy-Item $exe (Join-Path $stage 'BootForge.exe')
Copy-Item (Join-Path $root 'packaging\LISEZMOI.txt') $stage
$zip = Join-Path $dist "$name.zip"
Compress-Archive -Path "$stage\*" -DestinationPath $zip -Force
Remove-Item $stage -Recurse -Force
$hash = (Get-FileHash $zip -Algorithm SHA256).Hash.ToLower()
"$hash  $name.zip" | Set-Content -Encoding ascii (Join-Path $dist "$name.zip.sha256")

# The exe at the root becomes the same clean version.
try { Copy-Item $exe (Join-Path $root 'BootForge.exe') -Force } catch { Write-Warning "BootForge.exe is open, not replaced: $($_.Exception.Message)" }

if (-not $KeepBuild) { Remove-Item $build -Recurse -Force }

""
"Ready to share: $zip"
"Size:    {0:N1} MB" -f ((Get-Item $zip).Length / 1MB)
"SHA-256: $hash"
