use serde::Serialize;
use std::fs;
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;
use tokio::io::AsyncWriteExt;

use crate::updater::{apply_mirror, gh_client, resolve_download_mirror};

const LAUNCHER_REPO: &str = "Iridescent10-art/DM-Basalt-Launcher";
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const DETACHED_PROCESS: u32 = 0x0000_0008;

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
fn build_update_script(pid: u32, src: &Path, dst: &Path) -> String {
    let src = ps_quote(&src.to_string_lossy());
    let dst = ps_quote(&dst.to_string_lossy());
    format!(
        "$ErrorActionPreference='SilentlyContinue'; $n=0; while (Get-Process -Id {pid} -ErrorAction SilentlyContinue) {{ Start-Sleep -Milliseconds 300; $n++; if ($n -gt 120) {{ break }} }}; Start-Sleep -Milliseconds 600; for ($i=0; $i -lt 60; $i++) {{ try {{ Copy-Item -LiteralPath '{src}' -Destination '{dst}' -Force -ErrorAction Stop; break }} catch {{ Start-Sleep -Milliseconds 500 }} }}; Start-Process -FilePath '{dst}'; Start-Sleep -Milliseconds 300; Remove-Item -LiteralPath '{src}' -ErrorAction SilentlyContinue"
    )
}

/// Download the latest launcher exe and schedule the self-replace + restart.
/// The caller should exit the app afterwards so the script can overwrite the exe.
pub async fn install_launcher_update(
    proxy: &str,
    mirror_node: &str,
    current: &str,
) -> Result<String, String> {
    let data = fetch_latest_release(proxy).await?;
    let info = parse_update(current, &data);
    if !info.has_update {
        return Ok(format!("当前已是最新版本 v{}", info.current));
    }
    if info.exe_url.is_empty() {
        return Err("最新 Release 未提供 exe 资产，请到发布页手动下载".to_string());
    }
    let (node, prefix) = resolve_download_mirror(proxy, mirror_node).await;
    let url = apply_mirror(&prefix, &info.exe_url);
    let dir = std::env::temp_dir().join("DM-Basalt-Launcher-update");
    fs::create_dir_all(&dir).map_err(|e| format!("创建更新目录失败: {}", e))?;
    let dest = dir.join(&info.exe_name);
    let _ = fs::remove_file(&dest);
    let client = gh_client(proxy, Duration::from_secs(600))?;
    let mut resp = client
        .get(&url)
        .send()
        .await
        .map_err(|e| format!("下载更新失败: {}", e))?;
    if !resp.status().is_success() {
        return Err(format!("下载更新返回状态: {}", resp.status()));
    }
    let mut file = tokio::fs::File::create(&dest)
        .await
        .map_err(|e| format!("创建更新文件失败: {}", e))?;
    let mut total = 0u64;
    while let Some(chunk) = resp.chunk().await.map_err(|e| format!("下载更新中断: {}", e))? {
        file.write_all(&chunk)
            .await
            .map_err(|e| format!("写入更新文件失败: {}", e))?;
        total += chunk.len() as u64;
    }
    drop(file);
    if info.exe_size > 0 && total != info.exe_size {
        return Err(format!(
            "下载文件大小不符（期望 {} 字节，实际 {} 字节）",
            info.exe_size, total
        ));
    }
    let current_exe = std::env::current_exe().map_err(|e| format!("获取当前程序路径失败: {}", e))?;
    let pid = std::process::id();
    let script = build_update_script(pid, &dest, &current_exe);
    let mut cmd = std::process::Command::new("powershell");
    cmd.args([
        "-NoProfile",
        "-ExecutionPolicy",
        "Bypass",
        "-WindowStyle",
        "Hidden",
        "-Command",
        &script,
    ])
    .stdin(Stdio::null())
    .stdout(Stdio::null())
    .stderr(Stdio::null())
    .creation_flags(CREATE_NO_WINDOW | DETACHED_PROCESS);
    cmd.spawn().map_err(|e| format!("启动更新脚本失败: {}", e))?;
    Ok(format!(
        "已下载 v{}（节点 {}），正在重启以完成更新...",
        info.latest,
        crate::updater::mirror_label(&node)
    ))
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
