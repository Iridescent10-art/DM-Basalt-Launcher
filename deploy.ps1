# 一键部署：构建 → 停止旧进程 → 替换根目录副本 → 启动
# 用法：pwsh -File deploy.ps1 [-SkipBuild]
param([switch]$SkipBuild)

$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $MyInvocation.MyCommand.Path

if (-not $SkipBuild) {
    $ErrorActionPreference = "Continue"
    cargo build --release --manifest-path "$root\src-tauri\Cargo.toml" 2>&1 | Out-Host
    $code = $LASTEXITCODE
    $ErrorActionPreference = "Stop"
    if ($code -ne 0) { throw "cargo build 失败" }
}

Stop-Process -Name DM-Basalt-Launcher -Force -ErrorAction SilentlyContinue
Start-Sleep -Seconds 1.5
Copy-Item "$root\src-tauri\target\release\basalt-ada-launcher.exe" "$root\DM-Basalt-Launcher.exe" -Force
Start-Process "$root\DM-Basalt-Launcher.exe"
Write-Host "已部署并重启 DM-Basalt-Launcher"
