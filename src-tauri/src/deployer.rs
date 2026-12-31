use serde::Serialize;
use std::fs;
use std::os::windows::fs::MetadataExt;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter};
use tokio::io::AsyncWriteExt;

use crate::downloader::DownloadManager;
use crate::engine::EngineManager;
use crate::updater::{
    apply_mirror, check_branch_update, fetch_branch_release, mirror_label, resolve_download_mirror,
};
use crate::config::effective_models_dir;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
pub const CANCELLED: &str = "__DEPLOY_CANCELLED__";

/// 同一时间只允许一个底座原地更新任务，避免并发覆盖与临时目录冲突。
static UPDATE_BUSY: AtomicBool = AtomicBool::new(false);

struct UpdateBusyGuard;

impl UpdateBusyGuard {
    fn acquire() -> Result<Self, String> {
        if UPDATE_BUSY
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return Err("已有底座更新任务正在进行中，请稍候".to_string());
        }
        Ok(Self)
    }
}

impl Drop for UpdateBusyGuard {
    fn drop(&mut self) {
        UPDATE_BUSY.store(false, Ordering::SeqCst);
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct DeployReport {
    pub basalt_dir: String,
    pub branch: String,
    pub label: String,
    pub tag: String,
    pub zip_mib: f64,
    pub models_linked: bool,
    pub venv_linked: bool,
    pub config_copied: bool,
    pub engine_stopped: bool,
    pub message: String,
}

/// 新底座统一放在「当前底座目录的上一级 / basalt-engines」下；异常时回退到桌面。
/// 若指定了自定义部署根目录（非空），则直接使用该目录。
pub fn engine_root_for(current_basalt_dir: &str, custom_root: &str) -> PathBuf {
    let c = custom_root.trim();
    if !c.is_empty() {
        return PathBuf::from(c);
    }
    let cur = Path::new(current_basalt_dir);
    if let Some(parent) = cur.parent() {
        if !parent.as_os_str().is_empty() && parent.is_dir() {
            // 当前底座已经在 basalt-engines/ 里时，直接复用该目录，不再嵌套一层
            let is_engines_dir = parent
                .file_name()
                .and_then(|n| n.to_str())
                .map(|n| n.eq_ignore_ascii_case("basalt-engines"))
                .unwrap_or(false);
            if is_engines_dir {
                return parent.to_path_buf();
            }
            return parent.join("basalt-engines");
        }
    }
    let home = std::env::var("USERPROFILE").unwrap_or_else(|_| ".".to_string());
    Path::new(&home).join("Desktop").join("basalt-engines")
}

fn emit_log(app: &AppHandle, line: impl Into<String>) {
    let _ = app.emit("base-log", line.into());
}

fn emit_progress(app: &AppHandle, text: String) {
    let _ = app.emit("base-progress", serde_json::json!({ "text": text }));
}

fn dir_is_empty(p: &Path) -> bool {
    match fs::read_dir(p) {
        Ok(mut d) => d.next().is_none(),
        Err(_) => true,
    }
}

/// 在底座根目录写入版本标记文件 .basalt_version，用于后续部署 / 更新时判断版本。
fn write_version_marker(base: &Path, tag: &str) {
    let _ = fs::write(base.join(".basalt_version"), tag.as_bytes());
}

fn mklink_junction(link: &Path, target: &Path) -> bool {
    let out = std::process::Command::new("cmd")
        .args([
            "/C",
            "mklink",
            "/J",
            &link.to_string_lossy(),
            &target.to_string_lossy(),
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .output();
    matches!(out, Ok(o) if o.status.success())
}

async fn download_zip(
    url: &str,
    dest: &Path,
    proxy: &str,
    token: &AtomicBool,
    app: &AppHandle,
) -> Result<u64, String> {
    let mut builder = reqwest::Client::builder()
        .user_agent("Basalt-Launcher/2.0")
        .connect_timeout(Duration::from_secs(20));
    if !proxy.trim().is_empty() {
        let p = reqwest::Proxy::all(proxy.trim()).map_err(|e| format!("代理地址无效: {}", e))?;
        builder = builder.proxy(p);
    }
    let client = builder.build().map_err(|e| format!("初始化下载客户端失败: {}", e))?;
    let mut resp = client
        .get(url)
        .send()
        .await
        .map_err(|e| format!("下载请求失败: {}", e))?;
    if !resp.status().is_success() {
        return Err(format!("下载返回状态: {}", resp.status()));
    }
    let total = resp.content_length().unwrap_or(0);
    let mut file = tokio::fs::File::create(dest)
        .await
        .map_err(|e| format!("创建下载文件失败: {}", e))?;
    let mut written: u64 = 0;
    let mut last_report = Instant::now();
    let mut last_bytes: u64 = 0;
    loop {
        let chunk = match resp.chunk().await {
            Ok(Some(c)) => c,
            Ok(None) => break,
            Err(e) => {
                drop(file);
                let _ = fs::remove_file(dest);
                return Err(format!("下载中断: {}", e));
            }
        };
        if token.load(Ordering::Relaxed) {
            drop(file);
            let _ = fs::remove_file(dest);
            return Err(CANCELLED.to_string());
        }
        if let Err(e) = file.write_all(&chunk).await {
            drop(file);
            let _ = fs::remove_file(dest);
            return Err(format!("写入失败: {}", e));
        }
        written += chunk.len() as u64;
        if last_report.elapsed() >= Duration::from_millis(800) {
            let dt = last_report.elapsed().as_secs_f64().max(0.001);
            let speed = (written - last_bytes) as f64 / dt / (1024.0 * 1024.0);
            last_report = Instant::now();
            last_bytes = written;
            let text = if total > 0 {
                format!(
                    "已下载 {:.1} / {:.1} MiB · {:.1} MiB/s",
                    written as f64 / 1048576.0,
                    total as f64 / 1048576.0,
                    speed
                )
            } else {
                format!(
                    "已下载 {:.1} MiB · {:.1} MiB/s",
                    written as f64 / 1048576.0,
                    speed
                )
            };
            emit_progress(app, text);
        }
    }
    file.flush().await.map_err(|e| format!("写入失败: {}", e))?;
    drop(file);
    if written == 0 {
        return Err("下载内容为空".to_string());
    }
    Ok(written)
}

fn extract_zip(zip: &Path, target: &Path) -> Result<(), String> {
    let z = zip.to_string_lossy().to_string();
    let t = target.to_string_lossy().to_string();
    // 注意：Windows PowerShell 5.1 必须先 Add-Type 加载 ZipFile 所在程序集，否则报"找不到类型"。
    let script = r#"try { [Console]::OutputEncoding=[System.Text.Encoding]::UTF8 } catch {};
Add-Type -AssemblyName System.IO.Compression.FileSystem;
$ok = $false;
try { [System.IO.Compression.ZipFile]::ExtractToDirectory('__ZIP__', '__TARGET__'); $ok = $true } catch {};
if (-not $ok) {
  if (Test-Path '__TARGET__') { Remove-Item '__TARGET__' -Recurse -Force -ErrorAction SilentlyContinue };
  try { [System.IO.Compression.ZipFile]::ExtractToDirectory('__ZIP__', '__TARGET__') } catch { Write-Output ('EXTRACT_ERR: ' + $_.Exception.Message); exit 1 }
}"#
    .replace("__ZIP__", &z)
    .replace("__TARGET__", &t);
    let out = std::process::Command::new("powershell")
        .args(["-NoProfile", "-NonInteractive", "-Command", &script])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|e| format!("启动解压进程失败: {}", e))?;
    if !out.status.success() {
        let so = String::from_utf8_lossy(&out.stdout).trim().to_string();
        let se = String::from_utf8_lossy(&out.stderr).trim().to_string();
        let detail = if let Some(rest) = so.strip_prefix("EXTRACT_ERR:") {
            rest.trim().to_string()
        } else if !se.is_empty() {
            se
        } else {
            so
        };
        return Err(format!("解压失败: {}", detail));
    }
    Ok(())
}

/// 解压包里若嵌套了一层目录（zip 根目录下再套一个文件夹），找到真正含 bin/basalt.exe 的那层。
fn locate_engine_root(target: &Path) -> Option<PathBuf> {
    if target.join("bin").join("basalt.exe").is_file() {
        return Some(target.to_path_buf());
    }
    let entries = fs::read_dir(target).ok()?;
    for e in entries.flatten() {
        let p = e.path();
        if p.is_dir() && p.join("bin").join("basalt.exe").is_file() {
            return Some(p);
        }
    }
    None
}

/// 把嵌套层的内容上移一级，保证 target 根下直接就是 bin/ 等。
fn flatten_into(root: &Path, target: &Path) -> Result<(), String> {
    if root == target {
        return Ok(());
    }
    let entries = fs::read_dir(root).map_err(|e| format!("读取解压目录失败: {}", e))?;
    for e in entries.flatten() {
        let to = target.join(e.file_name());
        if to.exists() {
            let _ = fs::remove_dir_all(&to);
        }
        fs::rename(e.path(), &to).map_err(|e| format!("整理目录失败: {}", e))?;
    }
    let _ = fs::remove_dir(root);
    Ok(())
}

pub async fn deploy_base(
    app: AppHandle,
    mgr: DownloadManager,
    engine: EngineManager,
    current_dir: String,
    branch: String,
    proxy: String,
    custom_root: String,
    tag: String,
    mirror_node: String,
) -> Result<DeployReport, String> {
    mgr.deploy_token.store(false, Ordering::Relaxed);
    let tag = tag.trim().to_string();
    let info = if tag.is_empty() {
        check_branch_update(branch, proxy.clone()).await?
    } else {
        fetch_branch_release(&branch, &tag, &proxy).await?
    };
    if info.win_asset_url.is_empty() {
        return Err(format!(
            "{} 的 Release {} 没有 Windows x64 zip 包",
            info.label, info.tag
        ));
    }
    let (node_id, prefix) = resolve_download_mirror(&proxy, &mirror_node).await;
    let dl_url = apply_mirror(&prefix, &info.win_asset_url);
    emit_log(
        &app,
        format!(
            "[GitHub] {} Release: {} ({})",
            info.label, info.tag, info.repo
        ),
    );
    emit_log(
        &app,
        format!(
            "[镜像] 下载节点: {} · {}",
            mirror_label(&node_id),
            if prefix.is_empty() {
                "GitHub 官方直连".to_string()
            } else {
                dl_url.clone()
            }
        ),
    );
    emit_progress(&app, "正在解析下载链接...".to_string());

    let root = engine_root_for(&current_dir, &custom_root);
    fs::create_dir_all(&root).map_err(|e| format!("创建部署根目录失败: {}", e))?;
    let stem = Path::new(&info.win_asset_name)
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "basalt-windows-x64".to_string());
    let target = root.join(&stem);
    let zip_path = root.join(format!("{}.zip", stem));

    let mut zip_mib = 0.0f64;
    let already = target.join("bin").join("basalt.exe").is_file();
    if already {
        emit_log(
            &app,
            format!(
                "[部署] 目标目录已是完整底座，跳过下载与解压: {}",
                target.display()
            ),
        );
    } else {
        if target.exists() {
            if !dir_is_empty(&target) {
                return Err(format!(
                    "目标目录已存在且不是完整底座，请先手动清理: {}",
                    target.display()
                ));
            }
            let _ = fs::remove_dir(&target);
        }
        emit_progress(&app, "正在请求下载...".to_string());
        let written =
            download_zip(&dl_url, &zip_path, &proxy, &mgr.deploy_token, &app).await?;
        zip_mib = written as f64 / 1048576.0;
        emit_log(
            &app,
            format!("[下载] 完成 {:.1} MiB -> {}", zip_mib, zip_path.display()),
        );
        emit_progress(&app, "下载完成，正在解压...".to_string());
        extract_zip(&zip_path, &target)?;
        emit_log(&app, "[解压] 完成，正在整理目录结构...");
        match locate_engine_root(&target) {
            Some(engine_root) => flatten_into(&engine_root, &target)?,
            None => {
                let listing = fs::read_dir(&target)
                    .map(|d| {
                        d.flatten()
                            .map(|e| e.file_name().to_string_lossy().to_string())
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default();
                let _ = fs::remove_file(&zip_path);
                return Err(format!(
                    "解压包中未找到 bin/basalt.exe（顶层内容: {}）",
                    listing.join(", ")
                ));
            }
        }
        let _ = fs::remove_file(&zip_path);
        emit_log(&app, "[清理] 已删除临时 zip 包");
        write_version_marker(&target, &info.tag);
    }
    // 已存在完整底座时也补写版本标记，供后续原地更新判断
    write_version_marker(&target, &info.tag);

    let cur = Path::new(current_dir.trim());
    let same_dir = cur == target.as_path();

    // .venv：新底座没带虚拟环境时，用 junction 挂旧底座的，避免重装 Python 依赖
    let mut venv_ok = target.join(".venv").join("Scripts").join("python.exe").is_file();
    let mut venv_linked = false;
    if !venv_ok && !same_dir {
        let old_venv = cur.join(".venv");
        let new_venv = target.join(".venv");
        if old_venv.is_dir() && !new_venv.exists() && mklink_junction(&new_venv, &old_venv) {
            venv_linked = true;
            venv_ok = true;
            emit_log(&app, "[迁移] 已通过 junction 挂载旧底座的 .venv");
        }
    }

    // models：junction 挂载旧模型目录，模型不用重新下载；配置 json 顺手复制一份
    let mut models_linked = false;
    let mut config_copied = false;
    if !same_dir && cur.is_dir() {
        let old_models = cur.join("models");
        let new_models = target.join("models");
        if old_models.is_dir() {
            if new_models.exists() && !dir_is_empty(&new_models) {
                // 发布包自带 models 内容，保持不动
            } else {
                if new_models.exists() {
                    let _ = fs::remove_dir(&new_models);
                }
                if mklink_junction(&new_models, &old_models) {
                    models_linked = true;
                    emit_log(
                        &app,
                        format!(
                            "[迁移] 已挂载模型目录 (junction): {} -> {}",
                            new_models.display(),
                            old_models.display()
                        ),
                    );
                }
            }
        }
        let old_cfg = cur.join("basalt_config.json");
        let new_cfg = target.join("basalt_config.json");
        if old_cfg.is_file() && !new_cfg.exists() && fs::copy(&old_cfg, &new_cfg).is_ok() {
            config_copied = true;
            emit_log(&app, "[迁移] 已复制 basalt_config.json 到新底座");
        }
    }

    // 旧底座 bin 里的运行时 DLL（例如 cuBLAS 13 的 cublas64_13.dll / cublasLt64_13.dll）在 Release zip 里不带，
    // 缺了引擎起不来；把这些旧底座独有、新底座缺失的 DLL 按需补齐。
    let mut dll_sources: Vec<PathBuf> = Vec::new();
    if !same_dir {
        dll_sources.push(cur.to_path_buf());
    }
    // 原地更新 / 已切换时，从当前底座 junction 指向的旧底座里找来源
    for n in ["models", ".venv"] {
        let link = cur.join(n);
        if let Ok(md) = fs::symlink_metadata(&link) {
            if is_reparse_point(&md) {
                if let Ok(t) = fs::canonicalize(&link) {
                    if let Some(p) = t.parent() {
                        dll_sources.push(p.to_path_buf());
                    }
                }
            }
        }
    }
    let mut copied_dlls: Vec<String> = Vec::new();
    if target.join("bin").is_dir() {
        for src in &dll_sources {
            let src_bin = src.join("bin");
            if !src_bin.is_dir() || src_bin == target.join("bin") {
                continue;
            }
            let Ok(entries) = fs::read_dir(&src_bin) else {
                continue;
            };
            for e in entries.flatten() {
                let p = e.path();
                if !p.is_file() {
                    continue;
                }
                let is_dll = p
                    .extension()
                    .and_then(|x| x.to_str())
                    .map(|x| x.eq_ignore_ascii_case("dll"))
                    .unwrap_or(false);
                if !is_dll {
                    continue;
                }
                let dest = target.join("bin").join(e.file_name());
                if !dest.exists() && fs::copy(&p, &dest).is_ok() {
                    copied_dlls.push(e.file_name().to_string_lossy().to_string());
                }
            }
        }
        copied_dlls.sort();
        copied_dlls.dedup();
    }
    if !copied_dlls.is_empty() {
        emit_log(
            &app,
            format!(
                "[迁移] 已补齐旧底座 bin 中的运行时 DLL: {}",
                copied_dlls.join(", ")
            ),
        );
    } else if !target.join("bin").join("cublasLt64_13.dll").exists() {
        emit_log(
            &app,
            "[提示] 新底座 bin 缺少 cublasLt64_13.dll（cuBLAS 13），启动前需从旧底座复制或安装 CUDA 13",
        );
    }

    // 切换目录前停掉运行中的服务，避免文件占用与显存残留
    let mut engine_stopped = false;
    if engine.status().await.state == "running" {
        emit_log(&app, "[服务] 停止运行中的底座服务，准备切换...");
        engine.stop(&app).await;
        engine_stopped = true;
    }

    let dir_str = target.to_string_lossy().to_string();
    let mut notes: Vec<String> = Vec::new();
    notes.push(if models_linked {
        "models 已挂载".to_string()
    } else if same_dir {
        "原地更新".to_string()
    } else {
        "models 未挂载".to_string()
    });
    if venv_ok {
        notes.push(if venv_linked {
            "venv 已挂载".to_string()
        } else {
            "venv 就绪".to_string()
        });
    } else {
        notes.push("新底座缺少 .venv，启动前需确认 Python 环境".to_string());
    }
    if engine_stopped {
        notes.push("旧服务已停止".to_string());
    }
    let message = format!(
        "底座部署完成: {} {} → {}（{}）",
        info.label,
        info.tag,
        dir_str,
        notes.join(" · ")
    );
    emit_progress(&app, message.clone());
    emit_log(&app, format!("[完成] {}", message));

    Ok(DeployReport {
        basalt_dir: dir_str,
        branch: info.branch,
        label: info.label,
        tag: info.tag,
        zip_mib,
        models_linked,
        venv_linked,
        config_copied,
        engine_stopped,
        message,
    })
}

/// 独立卸载一个已安装的模型文件（.basalt）。与底座卸载互不影响：
/// 只允许删除底座 models/ 或自定义模型目录内的 .basalt；服务运行中禁止卸载。
pub fn uninstall_model(
    basalt_dir: &str,
    custom_models_dir: &str,
    target: &str,
    engine_running: bool,
) -> Result<String, String> {
    if engine_running {
        return Err("服务正在运行，请先在启动台停止服务后再卸载模型".to_string());
    }
    let tgt = Path::new(target.trim());
    if !tgt.is_file() {
        return Err("模型文件不存在".to_string());
    }
    let is_basalt = tgt
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.eq_ignore_ascii_case("basalt"))
        .unwrap_or(false);
    if !is_basalt {
        return Err("只允许卸载 .basalt 模型文件".to_string());
    }
    let tgt_canon = fs::canonicalize(tgt).map_err(|e| format!("无法解析模型路径: {}", e))?;
    let allowed = [
        effective_models_dir(basalt_dir, custom_models_dir),
        Path::new(basalt_dir).join("models"),
    ];
    let mut inside = false;
    for d in &allowed {
        if let Ok(dc) = fs::canonicalize(d) {
            if tgt_canon.starts_with(&dc) {
                inside = true;
                break;
            }
        }
    }
    if !inside {
        return Err("模型不在底座 models/ 或自定义模型目录内，拒绝删除".to_string());
    }
    let size = fs::metadata(tgt).map(|m| m.len()).unwrap_or(0);
    fs::remove_file(tgt).map_err(|e| format!("删除失败 {}: {}", tgt.display(), e))?;
    let name = tgt.file_name().and_then(|n| n.to_str()).unwrap_or("模型");
    Ok(format!(
        "已卸载模型 {}，释放 {:.2} GiB",
        name,
        size as f64 / (1024.0 * 1024.0 * 1024.0)
    ))
}

// ===== 已安装底座扫描 / 卸载 =====

#[derive(Debug, Clone, Serialize)]
pub struct EngineBaseInfo {
    pub path: String,
    pub name: String,
    pub version: String,
    pub branch: String,
    pub size_mib: f64,
    pub is_current: bool,
    pub has_venv: bool,
    pub has_models: bool,
    pub models_linked: bool,
    /// 当前底座的 models/.venv junction 指向此目录：卸载时保留这些数据目录
    pub shared_data: bool,
}

fn is_reparse_point(md: &fs::Metadata) -> bool {
    md.file_attributes() & 0x400 != 0
}

/// 递归统计目录大小（不进入 junction / 符号链接，避免重复计算与误伤）
fn dir_size_bytes(dir: &Path) -> u64 {
    let mut total = 0u64;
    let Ok(entries) = fs::read_dir(dir) else {
        return 0;
    };
    for e in entries.flatten() {
        let p = e.path();
        let Ok(md) = fs::symlink_metadata(&p) else {
            continue;
        };
        if md.is_dir() {
            if !is_reparse_point(&md) {
                total += dir_size_bytes(&p);
            }
        } else if !is_reparse_point(&md) {
            total += md.len();
        }
    }
    total
}

fn path_size_no_follow(p: &Path) -> u64 {
    let Ok(md) = fs::symlink_metadata(p) else {
        return 0;
    };
    if md.is_dir() {
        if is_reparse_point(&md) {
            0
        } else {
            dir_size_bytes(p)
        }
    } else if is_reparse_point(&md) {
        0
    } else {
        md.len()
    }
}

/// 递归删除目录，但不跟随 junction / 符号链接（只删链接本身，不删链接目标里的内容）
fn remove_tree_no_follow(p: &Path) -> std::io::Result<()> {
    let md = fs::symlink_metadata(p)?;
    let attrs = md.file_attributes();
    let reparse = attrs & 0x400 != 0;
    let dir_attr = attrs & 0x10 != 0;
    if reparse {
        // junction / 目录符号链接：symlink_metadata 下 is_dir() 为 false，必须用 remove_dir 删链接本身；
        // 文件符号链接则用 remove_file。绝不递归进链接目标。
        return if dir_attr || md.is_dir() {
            fs::remove_dir(p)
        } else {
            fs::remove_file(p)
        };
    }
    if md.is_dir() {
        for e in fs::read_dir(p)? {
            remove_tree_no_follow(&e?.path())?;
        }
        fs::remove_dir(p)
    } else {
        fs::remove_file(p)
    }
}

fn parse_engine_version(name: &str) -> String {
    let mut s = name;
    if let Some(rest) = s.strip_prefix("basalt-") {
        s = rest;
    }
    if let Some(rest) = s.strip_suffix("-windows-x64") {
        s = rest;
    }
    if s.is_empty() {
        name.to_string()
    } else {
        s.to_string()
    }
}

fn branch_from_name(name: &str) -> String {
    let low = name.to_lowercase();
    if low.contains("-ada") {
        "Basalt-Ada".to_string()
    } else if low.contains("-ampere") {
        "Basalt-Ampere".to_string()
    } else {
        "官方 Basalt".to_string()
    }
}

/// 从底座目录名推断 updater 使用的分支 id（official / ada / ampere）。
pub fn branch_id_from_name(name: &str) -> String {
    let low = name.to_lowercase();
    if low.contains("-ada") {
        "ada".to_string()
    } else if low.contains("-ampere") {
        "ampere".to_string()
    } else {
        "official".to_string()
    }
}

/// 扫描本机已安装的底座：当前底座本身、其同级目录、basalt-engines/ 与自定义部署根目录。
pub fn scan_engine_bases(current_basalt_dir: &str, custom_root: &str) -> Vec<EngineBaseInfo> {
    let cur = Path::new(current_basalt_dir.trim());
    let cur_canon = fs::canonicalize(cur).unwrap_or_else(|_| cur.to_path_buf());
    let is_engine_dir = |p: &Path| p.join("bin").join("basalt.exe").is_file();

    // 当前底座通过 junction 引用的数据目录（models/.venv 的最终指向）
    let mut shared_targets: Vec<PathBuf> = Vec::new();
    for n in ["models", ".venv"] {
        let link = cur.join(n);
        if let Ok(md) = fs::symlink_metadata(&link) {
            if is_reparse_point(&md) {
                if let Ok(t) = fs::canonicalize(&link) {
                    shared_targets.push(t);
                }
            }
        }
    }

    let mut roots: Vec<PathBuf> = Vec::new();
    let default_root = engine_root_for(current_basalt_dir, "");
    roots.push(default_root.clone());
    roots.push(engine_root_for(current_basalt_dir, custom_root));
    // 默认部署根目录的上一级（通常是桌面，旧底座可能就装在这里）
    if let Some(grand) = default_root.parent() {
        if grand.is_dir() {
            roots.push(grand.to_path_buf());
        }
    }
    if let Some(parent) = cur.parent() {
        if parent.is_dir() {
            roots.push(parent.to_path_buf());
        }
    }
    if cur.is_dir() {
        roots.push(cur.to_path_buf());
    }
    // junction 目标的所在目录（例如旧底座的 models/ 被挂载时，旧底座目录本身）
    for t in &shared_targets {
        if let Some(p) = t.parent() {
            if p.is_dir() {
                roots.push(p.to_path_buf());
            }
        }
    }

    let mut seen: Vec<String> = Vec::new();
    let mut found: Vec<PathBuf> = Vec::new();
    let push_found = |p: &Path, seen: &mut Vec<String>, found: &mut Vec<PathBuf>| {
        let key = match fs::canonicalize(p) {
            Ok(c) => c.to_string_lossy().to_lowercase(),
            Err(_) => p.to_string_lossy().to_lowercase(),
        };
        if !seen.contains(&key) {
            seen.push(key);
            found.push(p.to_path_buf());
        }
    };
    for root in &roots {
        if is_engine_dir(root) {
            push_found(root, &mut seen, &mut found);
        }
        let Ok(entries) = fs::read_dir(root) else {
            continue;
        };
        for e in entries.flatten() {
            let p = e.path();
            if p.is_dir() && is_engine_dir(&p) {
                push_found(&p, &mut seen, &mut found);
            }
        }
    }

    let mut list: Vec<EngineBaseInfo> = found
        .into_iter()
        .map(|p| {
            let name = p
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("")
                .to_string();
            let canon = fs::canonicalize(&p).unwrap_or_else(|_| p.clone());
            let is_current = canon == cur_canon;
            let shared_data = !is_current
                && shared_targets.iter().any(|t| t.starts_with(&canon));
            let models_linked = fs::symlink_metadata(p.join("models"))
                .map(|m| is_reparse_point(&m))
                .unwrap_or(false);
            // 原地更新后目录名可能仍是旧版本号；优先显示 .basalt_version 标记
            let version = fs::read_to_string(p.join(".basalt_version"))
                .map(|s| s.trim().to_string())
                .ok()
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| parse_engine_version(&name));
            EngineBaseInfo {
                version,
                branch: branch_from_name(&name),
                name,
                path: p.to_string_lossy().to_string(),
                size_mib: dir_size_bytes(&p) as f64 / 1048576.0,
                is_current,
                has_venv: p.join(".venv").is_dir(),
                has_models: p.join("models").is_dir(),
                models_linked,
                shared_data,
            }
        })
        .collect();
    list.sort_by(|a, b| {
        b.is_current
            .cmp(&a.is_current)
            .then(a.version.cmp(&b.version))
    });
    list
}

#[derive(Debug, Clone, Serialize)]
pub struct UninstallReport {
    pub message: String,
    /// 若底座内含真实 models 目录，被迁移保留到的新位置（调用方写入 settings.models_dir）
    pub moved_models_to: Option<String>,
    /// 因被其它底座 junction 引用而原位保留的目录名
    pub kept_paths: Vec<String>,
}

/// 卸载一个底座目录（当前底座在服务未运行 engine_running == false 时也允许，调用方随后切换 basalt_dir）。
///
/// 底座与模型独立：
/// - 底座内的 `models` 若是真实目录（模型数据），卸载前先迁到同级 `basalt-models` 保留，
///   新位置通过 UninstallReport.moved_models_to 返回（调用方写入 settings.models_dir）；
/// - 其它底座通过 junction 引用的目录（models/.venv）一律原位保留；
/// - junction / 符号链接只删链接本身，不进入目标。
pub fn uninstall_engine_base(
    current_basalt_dir: &str,
    custom_root: &str,
    target: &str,
    engine_running: bool,
) -> Result<UninstallReport, String> {
    let cur = Path::new(current_basalt_dir.trim());
    let tgt = Path::new(target.trim());
    if !tgt.is_dir() || !tgt.join("bin").join("basalt.exe").is_file() {
        return Err("不是有效的底座目录（缺少 bin/basalt.exe）".to_string());
    }
    let cur_canon = fs::canonicalize(cur).unwrap_or_else(|_| cur.to_path_buf());
    let tgt_canon = fs::canonicalize(tgt).unwrap_or_else(|_| tgt.to_path_buf());
    if cur_canon == tgt_canon && engine_running {
        return Err("该底座的服务正在运行，请先在启动台停止服务再卸载".to_string());
    }
    if cur_canon != tgt_canon && cur_canon.starts_with(&tgt_canon) {
        return Err("不能卸载包含当前底座的上级目录".to_string());
    }

    // 其它已安装底座通过 junction 引用的路径：原位保留，避免破坏它们
    let mut keep: Vec<PathBuf> = Vec::new();
    for b in scan_engine_bases(current_basalt_dir, custom_root) {
        let bp = fs::canonicalize(&b.path).unwrap_or_else(|_| PathBuf::from(&b.path));
        if bp == tgt_canon {
            continue;
        }
        for n in ["models", ".venv"] {
            let link = Path::new(&b.path).join(n);
            if let Ok(md) = fs::symlink_metadata(&link) {
                if is_reparse_point(&md) {
                    if let Ok(t) = fs::canonicalize(&link) {
                        if let Ok(rel) = t.strip_prefix(&tgt_canon) {
                            if !rel.as_os_str().is_empty() {
                                let kp = tgt.join(rel);
                                if !keep.iter().any(|k| k == &kp) {
                                    keep.push(kp);
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    // 真实 models 目录（非 junction）是模型数据：卸载底座前先迁出到同级目录保留
    let mut moved_models_to: Option<PathBuf> = None;
    let models_dir = tgt.join("models");
    if let Ok(md) = fs::symlink_metadata(&models_dir) {
        if md.is_dir() && !is_reparse_point(&md) {
            let models_canon = fs::canonicalize(&models_dir).ok();
            let referenced = models_canon.is_some()
                && keep.iter().any(|k| {
                    fs::canonicalize(k)
                        .ok()
                        .map(|kc| match &models_canon {
                            Some(mc) => kc.starts_with(mc) || mc.starts_with(&kc),
                            None => false,
                        })
                        .unwrap_or(false)
                });
            if !referenced {
                if let Some(dest) = sibling_unique_dir(tgt, "basalt-models") {
                    fs::rename(&models_dir, &dest).map_err(|e| {
                        format!(
                            "保留模型数据失败（迁移 {} -> {}）: {}",
                            models_dir.display(),
                            dest.display(),
                            e
                        )
                    })?;
                    moved_models_to = Some(dest);
                }
            }
        }
    }

    let mut freed: u64 = 0;
    let mut kept_names: Vec<String> = Vec::new();
    let entries = fs::read_dir(tgt).map_err(|e| format!("读取目录失败: {}", e))?;
    for e in entries.flatten() {
        let p = e.path();
        let p_canon = fs::canonicalize(&p).unwrap_or_else(|_| p.clone());
        let is_kept = keep.iter().any(|k| {
            let k_canon = fs::canonicalize(k).unwrap_or_else(|_| k.clone());
            p_canon == k_canon
        });
        if is_kept {
            kept_names.push(e.file_name().to_string_lossy().to_string());
            continue;
        }
        let sz = path_size_no_follow(&p);
        remove_tree_no_follow(&p).map_err(|err| format!("删除失败 {}: {}", p.display(), err))?;
        freed += sz;
    }
    // 目录已空则删除目录本身；仍有被引用保留项则保留目录
    let empty = fs::read_dir(tgt)
        .map(|mut d| d.next().is_none())
        .unwrap_or(false);
    if empty {
        let _ = fs::remove_dir(tgt);
    }
    // 同名临时 zip（下载残留）
    if let (Some(parent), Some(name)) = (tgt.parent(), tgt.file_name()) {
        let zip = parent.join(format!("{}.zip", name.to_string_lossy()));
        if zip.is_file() {
            let _ = fs::remove_file(&zip);
        }
    }

    let freed_mib = freed as f64 / 1048576.0;
    let name = tgt.file_name().and_then(|n| n.to_str()).unwrap_or("底座");
    let mut message = if kept_names.is_empty() {
        format!("已卸载 {}，释放 {:.1} MiB", name, freed_mib)
    } else {
        format!(
            "已卸载 {} 的引擎文件，释放 {:.1} MiB；保留了被其它底座引用的 {}",
            name,
            freed_mib,
            kept_names.join("、")
        )
    };
    if let Some(dest) = &moved_models_to {
        message.push_str(&format!("；模型目录已保留并迁移到 {}", dest.display()));
    }
    Ok(UninstallReport {
        message,
        moved_models_to: moved_models_to.map(|p| p.to_string_lossy().to_string()),
        kept_paths: kept_names,
    })
}

/// 在 base 的同级目录里找一个不存在的目录名（如 <parent>/basalt-models、basalt-models-2 ...）
fn sibling_unique_dir(base: &Path, prefix: &str) -> Option<PathBuf> {
    let parent = base.parent()?;
    let mut n = 1u32;
    loop {
        let name = if n == 1 {
            prefix.to_string()
        } else {
            format!("{}-{}", prefix, n)
        };
        let cand = parent.join(&name);
        if !cand.exists() {
            return Some(cand);
        }
        n += 1;
        if n > 999 {
            return None;
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct UpdateBaseReport {
    pub basalt_dir: String,
    pub branch: String,
    pub label: String,
    pub tag: String,
    pub old_version: String,
    pub new_version: String,
    pub restarted: bool,
    pub message: String,
}

fn exe_version(exe: &Path) -> String {
    std::process::Command::new(exe)
        .arg("--version")
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default()
}

/// 把新版本目录覆盖复制到目标目录。`skip_top` 只匹配 `src` 顶层条目（models/、.venv/、
/// 配置文件等），不能递归匹配子目录名，否则会误跳过 `serve/models`、`docs/models` 这类同名子包。
fn copy_tree_over(src: &Path, dst: &Path, skip_top: &[&str]) -> Result<(), String> {
    fs::create_dir_all(dst).map_err(|e| format!("创建目录 {} 失败: {}", dst.display(), e))?;
    let entries = fs::read_dir(src).map_err(|e| format!("读取目录 {} 失败: {}", src.display(), e))?;
    for entry in entries {
        let entry = entry.map_err(|e| e.to_string())?;
        let name = entry.file_name().to_string_lossy().to_string();
        if skip_top.iter().any(|s| s.eq_ignore_ascii_case(&name)) {
            continue;
        }
        let sp = entry.path();
        let dp = dst.join(&name);
        if sp.is_dir() {
            copy_tree_over(&sp, &dp, &[])?;
        } else {
            if let Some(parent) = dp.parent() {
                let _ = fs::create_dir_all(parent);
            }
            fs::copy(&sp, &dp).map_err(|e| format!("复制 {} 失败: {}", sp.display(), e))?;
        }
    }
    Ok(())
}

/// 原地更新时替换引擎文件：保留 models/.venv/配置；bin 目录保留旧 DLL（如 cuBLAS 13），
/// 其余发布包目录整体替换（先删旧再拷贝），避免旧版本残留文件。
fn replace_engine_tree(root: &Path, base: &Path, preserve: &[&str]) -> Result<(), String> {
    let entries = fs::read_dir(root)
        .map_err(|e| format!("读取新版本目录 {} 失败: {}", root.display(), e))?;
    for entry in entries {
        let entry = entry.map_err(|e| e.to_string())?;
        let name = entry.file_name().to_string_lossy().to_string();
        if preserve.iter().any(|s| s.eq_ignore_ascii_case(&name)) {
            continue;
        }
        let sp = entry.path();
        if !sp.is_dir() {
            // 顶层文件由 copy_tree_over 直接覆盖
            continue;
        }
        let dst = base.join(&name);
        if name.eq_ignore_ascii_case("bin") {
            // 只清理旧 bin 中“新版本没有且不是 DLL”的文件/目录，保留 cuBLAS 等运行时 DLL
            let new_names: Vec<String> = fs::read_dir(&sp)
                .map(|d| {
                    d.flatten()
                        .map(|e| e.file_name().to_string_lossy().to_string())
                        .collect()
                })
                .unwrap_or_default();
            if dst.is_dir() {
                let old_entries =
                    fs::read_dir(&dst).map_err(|e| format!("读取旧 bin 失败: {}", e))?;
                for oe in old_entries {
                    let oe = oe.map_err(|e| e.to_string())?;
                    let oname = oe.file_name().to_string_lossy().to_string();
                    let is_dll = oname.to_lowercase().ends_with(".dll");
                    if is_dll || new_names.iter().any(|n| n.eq_ignore_ascii_case(&oname)) {
                        continue;
                    }
                    let p = oe.path();
                    let md = fs::symlink_metadata(&p)
                        .map_err(|e| format!("读取 {} 失败: {}", p.display(), e))?;
                    if md.is_dir() || md.file_attributes() & 0x10 != 0 {
                        remove_tree_no_follow(&p)
                            .map_err(|e| format!("清理旧文件失败 {}: {}", p.display(), e))?;
                    } else {
                        fs::remove_file(&p)
                            .map_err(|e| format!("清理旧文件失败 {}: {}", p.display(), e))?;
                    }
                }
            }
            continue;
        }
        if let Ok(md) = fs::symlink_metadata(&dst) {
            if md.is_dir() || md.file_attributes() & 0x10 != 0 {
                remove_tree_no_follow(&dst)
                    .map_err(|e| format!("清理旧目录失败 {}: {}", dst.display(), e))?;
            } else {
                fs::remove_file(&dst)
                    .map_err(|e| format!("清理旧文件失败 {}: {}", dst.display(), e))?;
            }
        }
    }
    copy_tree_over(root, base, preserve)
}

/// Update an installed base in place: download the latest (or `tag`) release of `branch` and
/// replace its engine files in `base_dir`, keeping models/, .venv, config and runtime DLLs.
/// Stops a running model service before replacing files and restarts it afterwards only when
/// `restart_service` is true (i.e. the updated base is the current base).
pub async fn update_base_in_place(
    app: AppHandle,
    mgr: DownloadManager,
    engine: EngineManager,
    base_dir: String,
    branch: String,
    proxy: String,
    mirror_node: String,
    host: String,
    port: u16,
    open_webui: bool,
    tag: String,
    restart_service: bool,
) -> Result<UpdateBaseReport, String> {
    let _guard = UpdateBusyGuard::acquire()?;
    let base = PathBuf::from(&base_dir);
    let exe = base.join("bin").join("basalt.exe");
    if !exe.is_file() {
        return Err(format!(
            "目标目录不是有效的底座（缺少 {}）",
            exe.display()
        ));
    }
    let branch = if branch.trim().is_empty() {
        branch_id_from_name(base.file_name().and_then(|n| n.to_str()).unwrap_or(""))
    } else {
        branch.trim().to_string()
    };
    mgr.deploy_token.store(false, Ordering::Relaxed);
    let old_version = exe_version(&exe);
    emit_log(
        &app,
        format!("[原地更新] 目标底座: {}（{}）", base_dir, old_version),
    );
    let info = fetch_branch_release(&branch, tag.trim(), &proxy).await?;
    if info.win_asset_url.is_empty() {
        return Err(format!(
            "{} 的 Release {} 没有 Windows x64 zip 包",
            info.label, info.tag
        ));
    }
    // 已是目标版本则直接跳过下载（目录名版本或上次写入的标记均可判断）
    let marker = fs::read_to_string(base.join(".basalt_version"))
        .map(|s| s.trim().to_string())
        .unwrap_or_default();
    let name_version = parse_engine_version(
        base.file_name().and_then(|n| n.to_str()).unwrap_or(""),
    );
    if marker == info.tag || (marker.is_empty() && name_version == info.tag) {
        write_version_marker(&base, &info.tag);
        let message = format!(
            "{} 已是最新版本 {}，无需更新（{}）",
            info.label, info.tag, base_dir
        );
        emit_log(&app, format!("[检查] {}", message));
        return Ok(UpdateBaseReport {
            basalt_dir: base_dir,
            branch: info.branch,
            label: info.label,
            tag: info.tag,
            old_version: old_version.clone(),
            new_version: old_version,
            restarted: false,
            message,
        });
    }
    emit_log(
        &app,
        format!(
            "[原地更新] {} Release: {}（{}）",
            info.label, info.tag, info.repo
        ),
    );
    let (node_id, prefix) = resolve_download_mirror(&proxy, &mirror_node).await;
    let dl_url = apply_mirror(&prefix, &info.win_asset_url);
    emit_log(
        &app,
        format!(
            "[镜像] 下载节点: {} · {}",
            mirror_label(&node_id),
            if prefix.is_empty() {
                "GitHub 官方直连".to_string()
            } else {
                dl_url.clone()
            }
        ),
    );
    emit_progress(&app, format!("正在下载 {} ...", info.tag));

    let tmp = std::env::temp_dir().join(format!("basalt-base-update-{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(&tmp).map_err(|e| format!("创建临时目录失败: {}", e))?;
    let zip_path = tmp.join("release.zip");
    let written = download_zip(&dl_url, &zip_path, &proxy, &mgr.deploy_token, &app).await?;
    emit_log(
        &app,
        format!("[下载] 完成 {:.1} MiB", written as f64 / 1048576.0),
    );
    emit_progress(&app, "正在解压...".to_string());
    let stage = tmp.join("stage");
    extract_zip(&zip_path, &stage)?;
    let root =
        locate_engine_root(&stage).ok_or_else(|| "压缩包中未找到 bin/basalt.exe".to_string())?;

    let was_running = restart_service && engine.status().await.state != "stopped";
    if was_running {
        emit_progress(&app, "正在停止模型服务...".to_string());
        engine.stop(&app).await;
    }
    emit_progress(
        &app,
        "正在原地替换底座文件（保留配置 / 模型 / 虚拟环境）...".to_string(),
    );
    let preserve = &[
        "models",
        ".venv",
        "basalt_config.json",
        "launcher_settings.json",
        ".basalt_version",
    ];
    replace_engine_tree(&root, &base, preserve)?;
    let _ = fs::remove_dir_all(&tmp);
    write_version_marker(&base, &info.tag);
    let new_version = exe_version(&exe);

    let mut restarted = false;
    if was_running {
        emit_progress(&app, "正在重新启动模型服务...".to_string());
        match engine
            .start(app.clone(), base_dir.clone(), host, port, open_webui)
            .await
        {
            Ok(_) => restarted = true,
            Err(e) => emit_log(&app, format!("[警告] 自动重启服务失败: {}", e)),
        }
    }
    let message = format!(
        "{} 底座已原地更新：{} → {}（目录不变，配置/模型保留）{}",
        info.label,
        if old_version.is_empty() { "?" } else { old_version.as_str() },
        info.tag,
        if restarted { "，服务已重启" } else { "" }
    );
    emit_log(&app, format!("[完成] {}", message));
    Ok(UpdateBaseReport {
        basalt_dir: base_dir,
        branch: info.branch,
        label: info.label,
        tag: info.tag,
        old_version,
        new_version,
        restarted,
        message,
    })
}
