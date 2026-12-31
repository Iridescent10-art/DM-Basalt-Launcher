use serde::Serialize;
use std::fs;
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::Stdio;
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter};
use tokio::io::AsyncWriteExt;

use crate::updater::{
    apply_mirror, gh_client, mirror_label, mirror_nodes, resolve_download_mirror,
};

const LAUNCHER_REPO: &str = "Iridescent10-art/DM-Basalt-Launcher";
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Debug, Clone, Serialize)]
pub struct LauncherUpdateInfo {
    pub current: String,
    pub latest: String,
    pub tag: String,
    pub has_update: bool,
    pub published_at: String,
    pub html_url: String,
    pub notes: String,
    pub exe_name: String,
    pub exe_url: String,
    pub exe_size: u64,
}

fn parse_version(s: &str) -> Vec<u64> {
    s.trim()
        .trim_start_matches('v')
        .split('.')
        .map(|p| {
            let digits: String = p.chars().take_while(|c| c.is_ascii_digit()).collect();
            digits.parse::<u64>().unwrap_or(0)
        })
        .collect()
}

pub fn is_newer(latest: &str, current: &str) -> bool {
    let a = parse_version(latest);
    let b = parse_version(current);
    for i in 0..a.len().max(b.len()) {
        let x = *a.get(i).unwrap_or(&0);
        let y = *b.get(i).unwrap_or(&0);
        if x != y {
            return x > y;
        }
    }
    false
}

async fn fetch_latest_release(proxy: &str) -> Result<serde_json::Value, String> {
    let client = gh_client(proxy, Duration::from_secs(15))?;
    let url = format!(
        "https://api.github.com/repos/{}/releases/latest",
        LAUNCHER_REPO
    );
    let resp = client
        .get(&url)
        .send()
        .await
        .map_err(|e| format!("检查启动器更新失败: {}", e))?;
    if resp.status().is_success() {
        return resp.json().await.map_err(|e| e.to_string());
    }
    // Fallback: first published release (covers repos that only have pre-releases)
    let list = format!(
        "https://api.github.com/repos/{}/releases?per_page=1",
        LAUNCHER_REPO
    );
    let r2 = client
        .get(&list)
        .send()
        .await
        .map_err(|e| format!("检查启动器更新失败: {}", e))?;
    if !r2.status().is_success() {
        return Err(format!("GitHub API 返回状态: {}", r2.status()));
    }
    let arr: Vec<serde_json::Value> = r2.json().await.map_err(|e| e.to_string())?;
    arr.into_iter()
        .next()
        .ok_or_else(|| "启动器仓库暂无已发布 Release".to_string())
}

fn parse_update(current: &str, data: &serde_json::Value) -> LauncherUpdateInfo {
    let tag = data
        .get("tag_name")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let latest = tag.trim_start_matches('v').to_string();
    let mut exe_name = String::new();
    let mut exe_url = String::new();
    let mut exe_size = 0u64;
    if let Some(assets) = data.get("assets").and_then(|v| v.as_array()) {
        for a in assets {
            let n = a.get("name").and_then(|v| v.as_str()).unwrap_or("");
            if n.to_lowercase().ends_with(".exe") {
                exe_name = n.to_string();
                exe_url = a
                    .get("browser_download_url")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                exe_size = a.get("size").and_then(|v| v.as_u64()).unwrap_or(0);
                break;
            }
        }
    }
    LauncherUpdateInfo {
        current: current.to_string(),
        has_update: is_newer(&latest, current),
        latest,
        tag,
        published_at: data
            .get("published_at")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .chars()
            .take(10)
            .collect(),
        html_url: data
            .get("html_url")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string(),
        notes: data
            .get("body")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string(),
        exe_name,
        exe_url,
        exe_size,
    }
}

pub async fn check_launcher_update(
    proxy: &str,
    current: &str,
) -> Result<LauncherUpdateInfo, String> {
    let data = fetch_latest_release(proxy).await?;
    Ok(parse_update(current, &data))
}

fn ps_quote(s: &str) -> String {
    s.replace('\'', "''")
}

/// PowerShell script: wait for the old launcher process to exit, swap in the new exe, start it again.
/// Written to a .ps1 file and launched with -File (more robust than an inline -Command), with
/// step logging to update.log so a failed swap can be diagnosed.
fn build_update_script(pid: u32, src: &Path, dst: &Path, log: &Path) -> String {
    let dst_dir = ps_quote(
        &dst
            .parent()
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_default(),
    );
    let src = ps_quote(&src.to_string_lossy());
    let dst = ps_quote(&dst.to_string_lossy());
    let log = ps_quote(&log.to_string_lossy());
    format!(
        "$ErrorActionPreference='SilentlyContinue';\n\
$deadline=(Get-Date).AddSeconds(60);\n\
while ((Get-Process -Id {pid} -ErrorAction SilentlyContinue) -and ((Get-Date) -lt $deadline)) {{ Start-Sleep -Milliseconds 250 }}\n\
\"[wait] done $(Get-Date)\" | Out-File -FilePath '{log}' -Append -Encoding utf8;\n\
Start-Sleep -Milliseconds 500;\n\
$ok=$false;\n\
for ($i=0; $i -lt 120; $i++) {{ try {{ Copy-Item -LiteralPath '{src}' -Destination '{dst}' -Force -ErrorAction Stop; $ok=$true; break }} catch {{ Start-Sleep -Milliseconds 400 }} }};\n\
\"[copy] ok=$ok $(Get-Date)\" | Out-File -FilePath '{log}' -Append -Encoding utf8;\n\
try {{ Start-Process -FilePath '{dst}' -WorkingDirectory '{dst_dir}' -ErrorAction Stop }} catch {{ Start-Process -FilePath '{dst}' }};\n\
\"[start] $(Get-Date)\" | Out-File -FilePath '{log}' -Append -Encoding utf8;\n\
Start-Sleep -Milliseconds 400;\n\
Remove-Item -LiteralPath '{src}' -ErrorAction SilentlyContinue"
    )
}

/// Outcome of a self-update install attempt.
#[derive(Debug, Clone, Serialize)]
pub struct UpdateInstallOutcome {
    /// Human-readable message shown to the user.
    pub message: String,
    /// True when a new exe was downloaded and a restart was scheduled; the caller
    /// should exit the app so the helper script can swap the exe and relaunch it.
    pub restart_scheduled: bool,
}

/// Progress payload emitted while downloading the new launcher exe.
#[derive(Debug, Clone, Serialize)]
pub struct LauncherUpdateProgress {
    pub active: bool,
    pub node: String,
    pub downloaded: u64,
    pub total: u64,
    pub percent: f64,
    pub speed_mbs: f64,
}

fn emit_update_progress(app: &AppHandle, node: &str, total: u64, expected: u64, start: Instant) {
    let secs = start.elapsed().as_secs_f64().max(0.001);
    let _ = app.emit(
        "launcher-update-progress",
        LauncherUpdateProgress {
            active: true,
            node: node.to_string(),
            downloaded: total,
            total: expected,
            percent: if expected > 0 {
                (total as f64 / expected as f64 * 100.0).min(100.0)
            } else {
                0.0
            },
            speed_mbs: (total as f64 / secs) / (1024.0 * 1024.0),
        },
    );
}

/// Download `url` into `dest`, validating against the expected asset size
/// (0 = skip validation). Returns the number of bytes written. A mismatched or
/// empty download is treated as a failure so the caller can fall back to another node.
async fn download_update_exe(
    proxy: &str,
    bypass: bool,
    url: &str,
    dest: &Path,
    expected_size: u64,
    app: &AppHandle,
    node_label: &str,
) -> Result<u64, String> {
    let client = if bypass {
        reqwest::Client::builder()
            .user_agent("Basalt-Launcher/2.0")
            .timeout(Duration::from_secs(600))
            .build()
            .map_err(|e| e.to_string())?
    } else {
        gh_client(proxy, Duration::from_secs(600))?
    };
    let mut resp = client
        .get(url)
        .send()
        .await
        .map_err(|e| format!("下载请求失败: {}", e))?;
    if !resp.status().is_success() {
        return Err(format!("下载返回状态: {}", resp.status()));
    }
    let total_expected = if expected_size > 0 {
        expected_size
    } else {
        resp.content_length().unwrap_or(0)
    };
    let _ = fs::remove_file(dest);
    let mut file = tokio::fs::File::create(dest)
        .await
        .map_err(|e| format!("创建更新文件失败: {}", e))?;
    let mut total = 0u64;
    let start = Instant::now();
    let mut last_emit = Instant::now();
    while let Some(chunk) = resp.chunk().await.map_err(|e| format!("下载更新中断: {}", e))? {
        file.write_all(&chunk)
            .await
            .map_err(|e| format!("写入更新文件失败: {}", e))?;
        total += chunk.len() as u64;
        if last_emit.elapsed().as_millis() >= 150 {
            last_emit = Instant::now();
            emit_update_progress(app, node_label, total, total_expected, start);
        }
    }
    drop(file);
    emit_update_progress(app, node_label, total, total_expected, start);
    if total == 0 {
        let _ = fs::remove_file(dest);
        return Err("未收到任何数据".to_string());
    }
    if expected_size > 0 && total != expected_size {
        let _ = fs::remove_file(dest);
        return Err(format!(
            "下载文件大小不符（期望 {} 字节，实际 {} 字节）",
            expected_size, total
        ));
    }
    Ok(total)
}

/// Download the latest launcher exe and schedule the self-replace + restart.
/// The caller should exit the app afterwards so the script can overwrite the exe.
pub async fn install_launcher_update(
    proxy: &str,
    mirror_node: &str,
    current: &str,
    app: &AppHandle,
) -> Result<UpdateInstallOutcome, String> {
    let data = fetch_latest_release(proxy).await?;
    let info = parse_update(current, &data);
    if !info.has_update {
        return Ok(UpdateInstallOutcome {
            message: format!("当前已是最新版本 v{}", info.current),
            restart_scheduled: false,
        });
    }
    if info.exe_url.is_empty() {
        return Err("最新 Release 未提供 exe 资产，请到发布页手动下载".to_string());
    }
    let dir = std::env::temp_dir().join("DM-Basalt-Launcher-update");
    fs::create_dir_all(&dir).map_err(|e| format!("创建更新目录失败: {}", e))?;
    let dest = dir.join(&info.exe_name);
    let _ = fs::remove_file(&dest);

    // Build an ordered list of candidate sources: the selected mirror first, then
    // GitHub direct (true no-proxy bypass), then every other mirror node.
    // Deduplicated by prefix so a failing / mis-serving node never blocks the update.
    let (sel_node, sel_prefix) = resolve_download_mirror(proxy, mirror_node).await;
    let mut candidates: Vec<(String, String, bool)> = Vec::new();
    let mut seen_prefixes: Vec<String> = Vec::new();
    let mut add_candidate = |label: String, prefix: String, bypass: bool| {
        if !bypass && seen_prefixes.iter().any(|p| p == &prefix) {
            return;
        }
        if !bypass {
            seen_prefixes.push(prefix.clone());
        }
        candidates.push((label, apply_mirror(&prefix, &info.exe_url), bypass));
    };
    add_candidate(mirror_label(&sel_node), sel_prefix.clone(), false);
    add_candidate("GitHub 官方直连".to_string(), String::new(), true);
    for m in mirror_nodes() {
        if m.id == "auto" {
            continue;
        }
        add_candidate(mirror_label(&m.id), m.prefix.clone(), false);
    }

    let mut last_err = String::new();
    let mut used_label = String::new();
    let candidate_count = candidates.len();
    for (label, url, bypass) in candidates {
        emit_update_progress(app, &label, 0, info.exe_size, Instant::now());
        match download_update_exe(proxy, bypass, &url, &dest, info.exe_size, app, &label).await {
            Ok(_) => {
                used_label = label;
                break;
            }
            Err(e) => last_err = e,
        }
    }
    if used_label.is_empty() {
        return Err(format!(
            "下载更新失败（已尝试 {} 个下载节点）：{}",
            candidate_count, last_err
        ));
    }

    let current_exe = std::env::current_exe().map_err(|e| format!("获取当前程序路径失败: {}", e))?;
    let pid = std::process::id();
    let log_path = dir.join("update.log");
    let script = build_update_script(pid, &dest, &current_exe, &log_path);
    let ps1_path = dir.join("update.ps1");
    let _ = fs::write(&ps1_path, &script);
    let mut cmd = std::process::Command::new("powershell");
    cmd.args([
        "-NoProfile",
        "-ExecutionPolicy",
        "Bypass",
        "-WindowStyle",
        "Hidden",
        "-File",
        &ps1_path.to_string_lossy(),
    ])
    .stdin(Stdio::null())
    .stdout(Stdio::null())
    .stderr(Stdio::null())
    // 注意：不能加 DETACHED_PROCESS——无 stdio 的 detached 进程会让 powershell
    // 直接退出而不执行 -File 脚本（实机复现）；CREATE_NO_WINDOW 已足够避免闪黑窗。
    .creation_flags(CREATE_NO_WINDOW);
    cmd.spawn().map_err(|e| format!("启动更新脚本失败: {}", e))?;
    Ok(UpdateInstallOutcome {
        message: format!(
            "已下载 v{}（节点 {}），正在重启以完成更新...",
            info.latest, used_label
        ),
        restart_scheduled: true,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn semver_compare() {
        assert!(is_newer("2.1.0", "2.0.0"));
        assert!(is_newer("v2.0.1", "2.0.0"));
        assert!(is_newer("2.10.0", "2.9.9"));
        assert!(!is_newer("2.0.0", "2.0.0"));
        assert!(!is_newer("1.9.9", "2.0.0"));
    }

    #[tokio::test]
    async fn launcher_update_probe() {
        let proxy = "http://127.0.0.1:7897";
        let info = check_launcher_update(proxy, "2.0.0").await.unwrap();
        eprintln!("update: {}", serde_json::to_string(&info).unwrap());
        assert_eq!(info.latest, "2.0.0");
        assert!(!info.has_update);
        assert!(!info.exe_url.is_empty());
        let older = check_launcher_update(proxy, "1.0.0").await.unwrap();
        assert!(older.has_update);
    }
}
