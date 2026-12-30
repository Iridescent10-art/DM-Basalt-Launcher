# Build a clean, portable distribution ZIP (excludes personal launcher_settings.json)
$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $MyInvocation.MyCommand.Path
$distRoot = Join-Path $root "dist"
$stageDir = Join-Path $distRoot "DM-Basalt-Launcher-v2.0-win-x64"
$zipPath = Join-Path $distRoot "DM-Basalt-Launcher-v2.0-win-x64.zip"

$relDir = Join-Path $root "src-tauri\target\release"
$exeSrc = Join-Path $relDir "basalt-ada-launcher.exe"
$dllSrc = Join-Path $relDir "WebView2Loader.dll"

if (!(Test-Path $exeSrc)) { throw "Release EXE not found at $exeSrc. Run cargo build --release first." }
if (Test-Path $stageDir) { Remove-Item $stageDir -Recurse -Force }
if (Test-Path $zipPath) { Remove-Item $zipPath -Force }

New-Item -ItemType Directory -Path $stageDir -Force | Out-Null
Copy-Item $exeSrc (Join-Path $stageDir "DM-Basalt-Launcher.exe") -Force
if (Test-Path $dllSrc) { Copy-Item $dllSrc (Join-Path $stageDir "WebView2Loader.dll") -Force }
Copy-Item (Join-Path $root "README.md") (Join-Path $stageDir "README.md") -Force

# Verify NO personal settings or local usernames leaked into stage
if (Test-Path (Join-Path $stageDir "launcher_settings.json")) {
  throw "ABORT: launcher_settings.json must NOT be included in release package!"
}

Compress-Archive -Path "$stageDir\*" -DestinationPath $zipPath -CompressionLevel Optimal
$fi = Get-Item $zipPath
Write-Output ("Portable ZIP created: " + $fi.FullName + " (" + [math]::Round($fi.Length / 1MB, 2) + " MB)")
