# Basalt Launcher · Fluent (v2.0)

基于 **Rust + Tauri v2** 构建的通用 **Basalt** 本地大模型桌面启动器，采用 **Win11 Fluent Design 2 / 原生 DWM 云母 (Mica)** 视觉设计。

## 特性亮点

- **通用支持 RTX 30 / 40 / 50 系**：
  - 自动识别显卡架构（Blackwell / Ada Lovelace / Ampere）并推荐对应引擎分支。
  - 设置页可自由切换更新源：**官方 Basalt (`jesdga95/basalt`)**、**Basalt-Ada (`KurrynDev13/Basalt-Ada`)**、**Basalt-Ampere (`dunkman/Basalt-Ampere`)**，绝不误覆盖。
- **智能硬件预设 & 自定义预设**：
  - 根据本机 **显存大小 (6–8GB / 12GB / 16GB / 24GB+)** 与 **系统内存** 自动推荐最佳启动参数。
  - 支持将当前调好的参数一键保存为「我的自定义预设」，以及配置 JSON 导入 / 导出。
- **接入 Agent 中心（开箱即用）**：
  - 提供 **名称 / ID / 完整模型名 (`id/alias`) / Base URL / API Key** 一键复制。
  - 原生切换 **OpenAI 兼容 (`/v1/chat/completions`)**、**OpenAI Responses (`/v1/responses`)**、**Anthropic 兼容 (`/v1/messages`)**，并支持本机 `127.0.0.1` / 局域网 IP 切换。
  - 内置 **检测协议**（并发探测 5 个接口状态与延迟）与 **检测模型 / 测速**（实测 TTFT、总耗时与 decode tok/s）。
  - 内置 **Codex (`config.toml`)**、**通用 Provider JSON**、**Claude Code 环境变量**、**OpenAI Python SDK**、**curl** 配置模板一键复制。
- **轻量高性能**：
  - 单文件可执行程序约 7 MB，常驻内存约 40 MB。
  - 集成实时 `nvidia-smi` 显存/负载/温度与内存/磁盘监控、实时终端日志、一键 **清空 KV 缓存 (`/v1/cache/clear`)** 与 **回收内存 (`/v1/trim`)**。
  - 集成 Hugging Face 原生 **`hf_xet`** 分块并发模型下载（需本机安装 `uv`）。

## 使用方法

1. 解压后保持 `Basalt-Launcher.exe` 与 `WebView2Loader.dll` 在同一目录。
2. 双击运行 `Basalt-Launcher.exe`。
3. 首次启动会自动搜索同级目录、桌面、`Downloads`、`C:\AI`、`D:\AI`、`E:\AI` 下的 Basalt 引擎目录（也可在「引擎与设置」中手动浏览选择）。
4. 如需使用「模型下载」页的高速 Xet 并发下载，请先安装 [uv](https://docs.astral.sh/uv/)。

## 系统要求

- Windows 10 1903+ / Windows 11 x64
- Microsoft Edge WebView2 Runtime（Win11 默认自带）
- NVIDIA 显卡与 R580+ 驱动
