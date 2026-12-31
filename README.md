# DM-Basalt-Launcher

基于 **Rust + Tauri v2** 构建的本地大模型桌面启动器，面向 **Basalt** 引擎（官方 Basalt / Basalt-Ada / Basalt-Ampere），采用 Win11 Fluent Design / 原生 DWM 云母 (Mica) 视觉设计。

## 特性

- **一键部署底座**：按显卡架构自动匹配（或手动选择）官方 Basalt（RTX 50 系）/ Basalt-Ada（RTX 40 系）/ Basalt-Ampere（RTX 30 系）分支，拉取其 GitHub Release 的 Windows x64 包 → 流式下载 → 解压 → 自动用 junction 挂载现有 `models/`、`.venv`，复制 `basalt_config.json`，补齐旧底座 `bin` 中的 cuBLAS 13 运行时 DLL → 切换引擎目录并停止旧服务。
- **自定义路径**：底座部署根目录、模型保存目录均可自定义（留空为默认）；配置自定义模型目录后，模型列表会合并显示底座 `models/` 与自定义目录中的模型。
- **底座扫描与卸载**：扫描已安装的底座（当前 / 旧版本），支持卸载（服务停止时当前底座也可卸载，卸载后自动切换到其它底座）。卸载不会跟随 junction 删除链接目标；底座中的真实 `models/` 目录会迁移保留为同级 `basalt-models` 并登记为自定义模型目录。
- **底座版本选择**：部署时可「获取版本列表」，从所选分支的 Release 中手动挑选底座版本（默认最新版），也可随时在已安装底座列表中「切换」到任意旧版本。
- **原地更新底座**：设置页「原地更新底座到最新版」在当前底座目录直接替换引擎文件（保留配置 / 模型 / `.venv`，目录不变）；更新前自动停止服务，更新后自动重启服务。模型下载页的「安装所选版本（新目录）」则用于多版本共存的新装。
- **系统托盘**：点最小化按钮或关闭按钮的最小化选项会收进系统托盘；左键点击托盘图标恢复窗口，右键菜单可「显示主窗口 / 退出并停止服务」。
- **版本更新与镜像优选**：启动器可从 GitHub 检测 DM-Basalt-Launcher 最新 Release 并一键更新（自动下载、替换、重启）；支持启动时自动检查与自动弹出更新窗口。下载加速节点支持智能测速优选 / GH-Proxy / GHFast / GHProxy / GitHub 官方直连，可「立即测速优选」并用于底座包与启动器更新下载。
- **模型下载**：Hugging Face 原生 `hf_xet` 分块并发下载（需安装 `uv`）；可配置下载镜像源（官方 huggingface.co / hf-mirror.com / 自定义）；可打开模型仓库页与底座发布页；页面会显示已安装模型及模型位置。
- **模型独立卸载**：模型列表每行可单独卸载（二次确认），服务运行中不可卸载。
- **智能硬件预设 & 自定义预设**：根据显存与内存推荐启动参数（默认 128K 上下文）；支持保存自定义预设与配置 JSON 导入 / 导出。
- **接入 Agent**：一键复制 Base URL / API Key / 各客户端配置模板，支持 OpenAI 兼容、OpenAI Responses、Anthropic 兼容协议，内置协议检测与模型测速。
- **监控与日志**：nvidia-smi 显存 / 负载 / 温度、内存与磁盘监控、实时终端日志、清空 KV 缓存、回收内存。

## 使用方法

1. 下载 Release 的 `DM-Basalt-Launcher.exe`（或 zip 解压）即可——**单文件即可运行**，无需额外的 `WebView2Loader.dll`。
2. 双击运行 `DM-Basalt-Launcher.exe`。
3. 首次启动会自动探测 Basalt 引擎目录，也可在「引擎与设置」中手动浏览选择，或在「模型下载」页点击「一键部署底座」自动安装。
4. 模型下载需安装 [uv](https://docs.astral.sh/uv/)；需要代理时可在设置中选择系统代理 / 自定义代理。

> 说明：程序使用 GNU/gnullvm 工具链构建，`webview2-com-sys` 已 vendor 到 `src-tauri/vendor/`，WebView2Loader.dll 内嵌在 exe 中、首次运行时释放到 `%TEMP%\DM-Basalt-Launcher\` 动态加载，因此发布物是真正的单文件 exe。系统仍需安装 Microsoft Edge WebView2 Runtime（Win11 自带）。

## 从源码构建

```powershell
cd src-tauri
cargo build --release
cd ..
.\build_release.ps1   # 生成 dist/DM-Basalt-Launcher-v2.1.3-win-x64.zip
```

## 系统要求

- Windows 10 1903+ / Windows 11 x64
- Microsoft Edge WebView2 Runtime（Win11 默认自带）
- NVIDIA 显卡与对应驱动
