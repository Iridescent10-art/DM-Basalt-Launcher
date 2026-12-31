# DM-Basalt-Launcher

基于 **Rust + Tauri v2** 构建的本地大模型桌面启动器，面向 **Basalt** 引擎（官方 Basalt / Basalt-Ada / Basalt-Ampere 三分支），采用 Win11 Fluent Design / 原生 DWM 云母 (Mica) 视觉设计。单文件 exe，开箱即用。

## 界面截图

| 启动台 | 模型下载 |
|---|---|
| ![启动台](docs/screenshots/home.png) | ![模型下载](docs/screenshots/download.png) |

| 引擎与设置 | 接入 Agent |
|---|---|
| ![引擎与设置](docs/screenshots/settings.png) | ![接入 Agent](docs/screenshots/agent.png) |

## 特性

- **一键部署底座**：按显卡架构自动匹配（或手动选择）官方 Basalt（RTX 50 系）/ Basalt-Ada（RTX 40 系）/ Basalt-Ampere（RTX 30 系）分支，拉取其 GitHub Release 的 Windows x64 包 → 流式下载 → 解压 → 自动用 junction 挂载现有 `models/`、`.venv`，复制 `basalt_config.json`，补齐旧底座 `bin` 中的 cuBLAS 13 运行时 DLL → 切换引擎目录并停止旧服务。
- **下载节点延迟显示**：底座安装 / 更新使用的 GitHub 加速节点支持智能测速优选；下拉框直接显示各节点实测 **延迟与下载速度**（如 `GH-Proxy — 123ms · 4.2 MB/s`），选中节点旁同步显示当前节点延迟，启动时自动后台测速一次。
- **底座多版本管理**：部署时可「获取版本列表」手动挑选底座版本；已安装底座列表支持扫描、原地更新到最新版、回退到任意旧版本、卸载（保留模型数据）。
- **自定义路径**：底座部署根目录、模型保存目录均可自定义；配置自定义模型目录后，模型列表合并显示底座 `models/` 与自定义目录。
- **系统托盘**：最小化/关闭收进托盘，左键恢复窗口，右键「显示主窗口 / 退出并停止服务」。
- **启动器自更新**：从 GitHub 检测最新 Release 一键更新（下载、替换、重启），支持启动时自动检查与弹窗；下载走所选加速节点。
- **模型下载**：Hugging Face 原生 `hf_xet` 分块并发下载（需 [uv](https://docs.astral.sh/uv/)）；镜像源可切换官方 huggingface.co / hf-mirror.com / 自定义；内置精选仓库；模型可单独卸载。
- **智能硬件预设**：根据显存与内存推荐启动参数（默认 128K 上下文、视觉编码器按需动态加载 `--vision dynamic`）；支持保存自定义预设与配置 JSON 导入/导出。
- **接入 Agent**：一键复制 Base URL / API Key / 各客户端配置模板，支持 OpenAI 兼容、OpenAI Responses、Anthropic 兼容协议，内置协议检测与模型测速。
- **监控与日志**：nvidia-smi 显存/负载/温度、内存与磁盘监控、实时终端日志、清空 KV 缓存、回收内存。

## 使用方法

1. 下载 Release 的 `DM-Basalt-Launcher.exe`（或 zip 解压）——**单文件即可运行**。
2. 双击运行；首次启动自动探测 Basalt 引擎目录，也可在「引擎与设置」手动选择，或在「模型下载」页一键部署底座。
3. 模型下载需安装 [uv](https://docs.astral.sh/uv/)；代理可在设置中选择系统代理 / 自定义代理 / GitHub 加速节点。

> 说明：程序使用 GNU/gnullvm 工具链构建，`webview2-com-sys` 已 vendor 到 `src-tauri/vendor/`，WebView2Loader.dll 内嵌在 exe 中、首次运行释放到 `%TEMP%` 动态加载，发布物是真正的单文件 exe。系统需安装 Microsoft Edge WebView2 Runtime（Win11 自带）。

## 从源码构建

```powershell
cd src-tauri
cargo build --release
cd ..
powershell -ExecutionPolicy Bypass -File .\build_release.ps1   # 生成 dist/DM-Basalt-Launcher-v2.1.17-win-x64.zip
```

## 系统要求

- Windows 10 1903+ / Windows 11 x64
- Microsoft Edge WebView2 Runtime（Win11 默认自带）
- NVIDIA 显卡与对应驱动

## 致谢 · 本项目使用到的第三方项目

| 项目 | 用途 |
|---|---|
| [jesdga95/basalt](https://github.com/jesdga95/basalt) | Basalt 引擎官方分支（RTX 50 系），底座 Release 来源 |
| [KurrynDev13/Basalt-Ada](https://github.com/KurrynDev13/Basalt-Ada) | Basalt-Ada 引擎分支（RTX 40 系），底座 Release 来源 |
| [dunkman/Basalt-Ampere](https://github.com/dunkman/Basalt-Ampere) | Basalt-Ampere 引擎分支（RTX 30 系），底座 Release 来源 |
| [Tauri](https://github.com/tauri-apps/tauri) (v2) | 桌面应用框架（Rust + WebView2） |
| [Microsoft Edge WebView2](https://developer.microsoft.com/en-us/microsoft-edge/webview2/) | 应用窗口渲染运行时 |
| [hf_xet / huggingface_hub](https://github.com/huggingface/hf_xet) | Hugging Face Xet 分块并发下载 |
| [uv](https://github.com/astral-sh/uv) (Astral) | 模型下载所需的 Python 包运行器 |
| [gh-proxy.com](https://gh-proxy.com/) / [ghfast.top](https://ghfast.top/) / [ghproxy.net](https://ghproxy.net/) | GitHub Release 下载加速镜像节点（可选测速优选） |
| [hf-mirror.com](https://hf-mirror.com/) | Hugging Face 国内镜像源（可选） |

模型仓库（内置精选）：[svpak](https://huggingface.co/svpak)、[florian862-art](https://huggingface.co/florian862-art) 发布的 Qwen4-35B-A3B / Muse Glimmer STQ Basalt 量化模型。
