use serde::Serialize;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Serialize)]
pub struct BranchMeta {
    pub id: String,
    pub label: String,
    pub repo: String,
    pub arch_hint: String,
}

pub fn branch_repo(branch: &str) -> BranchMeta {
    match branch {
        "official" => BranchMeta {
            id: "official".to_string(),
            label: "官方 Basalt".to_string(),
            repo: "jesdga95/basalt".to_string(),
            arch_hint: "RTX 50 系 (Blackwell)".to_string(),
        },
        "ampere" => BranchMeta {
            id: "ampere".to_string(),
            label: "Basalt-Ampere".to_string(),
            repo: "dunkman/Basalt-Ampere".to_string(),
            arch_hint: "RTX 30 系 (Ampere)".to_string(),
        },
        _ => BranchMeta {
            id: "ada".to_string(),
            label: "Basalt-Ada".to_string(),
            repo: "KurrynDev13/Basalt-Ada".to_string(),
            arch_hint: "RTX 40 系 (Ada Lovelace)".to_string(),
        },
    }
}

pub fn list_branches() -> Vec<BranchMeta> {
    vec![
        branch_repo("official"),
        branch_repo("ada"),
        branch_repo("ampere"),
    ]
}

#[derive(Debug, Clone, Serialize)]
pub struct ReleaseInfo {
    pub branch: String,
    pub label: String,
    pub repo: String,
    pub tag: String,
    pub published_at: String,
    pub html_url: String,
    pub win_asset_name: String,
    pub win_asset_url: String,
}

/// One selectable release of an engine branch (for the version dropdown).
#[derive(Debug, Clone, Serialize)]
pub struct ReleaseVersionInfo {
    pub tag: String,
    pub name: String,
    pub published_at: String,
    pub prerelease: bool,
    pub html_url: String,
    pub win_asset_name: String,
    pub win_asset_url: String,
}

/// GitHub download acceleration node.
#[derive(Debug, Clone, Serialize)]
pub struct MirrorNode {
    pub id: String,
    pub label: String,
    pub desc: String,
    pub prefix: String,
}

pub fn mirror_nodes() -> Vec<MirrorNode> {
    vec![
        MirrorNode {
            id: "auto".to_string(),
            label: "智能测速优选 (推荐 · 自动检测并选用最快节点)".to_string(),
            desc: "部署底座 / 下载更新时并发测速并选用最快节点".to_string(),
            prefix: String::new(),
        },
        MirrorNode {
            id: "ghproxy".to_string(),
            label: "GH-Proxy 节点 (国内高速 CDN 加速)".to_string(),
            desc: "gh-proxy.com".to_string(),
            prefix: "https://gh-proxy.com/".to_string(),
        },
        MirrorNode {
            id: "ghfast".to_string(),
            label: "GHFast 节点 (国内高速镜像备用)".to_string(),
            desc: "ghfast.top".to_string(),
            prefix: "https://ghfast.top/".to_string(),
        },
        MirrorNode {
            id: "ghproxy_pub".to_string(),
            label: "GHProxy 节点 (公共镜像源)".to_string(),
            desc: "ghproxy.net".to_string(),
            prefix: "https://ghproxy.net/".to_string(),
        },
        MirrorNode {
            id: "direct".to_string(),
            label: "GitHub 官方直连 (适合已开启科学上网 / 全局代理)".to_string(),
            desc: "github.com".to_string(),
            prefix: String::new(),
        },
    ]
}

pub fn mirror_label(id: &str) -> String {
    match id {
        "ghproxy" => "GH-Proxy".to_string(),
        "ghfast" => "GHFast".to_string(),
        "ghproxy_pub" => "GHProxy".to_string(),
        "direct" | "" => "GitHub 官方直连".to_string(),
        other => other.to_string(),
    }
}

pub fn mirror_prefix(id: &str) -> String {
    match id {
        "ghproxy" => "https://gh-proxy.com/".to_string(),
        "ghfast" => "https://ghfast.top/".to_string(),
        "ghproxy_pub" => "https://ghproxy.net/".to_string(),
        _ => String::new(),
    }
}

/// Prefix a GitHub URL with the selected mirror. Non-GitHub URLs are left untouched.
pub fn apply_mirror(prefix: &str, url: &str) -> String {
    if prefix.is_empty() {
        return url.to_string();
    }
    if url.starts_with("https://github.com/") || url.starts_with("http://github.com/") {
        format!("{}{}", prefix, url)
    } else {
        url.to_string()
    }
}

pub fn gh_client(proxy: &str, timeout: Duration) -> Result<reqwest::Client, String> {
    let mut builder = reqwest::Client::builder()
        .user_agent("Basalt-Launcher/2.0")
        .timeout(timeout);
    if !proxy.trim().is_empty() {
        let p = reqwest::Proxy::all(proxy.trim()).map_err(|e| format!("代理格式错误: {}", e))?;
        builder = builder.proxy(p);
    }
    builder.build().map_err(|e| e.to_string())
}

fn release_win_asset(data: &serde_json::Value) -> (String, String) {
    let mut name = String::new();
    let mut url = String::new();
    if let Some(assets) = data.get("assets").and_then(|v| v.as_array()) {
        for a in assets {
            let n = a.get("name").and_then(|v| v.as_str()).unwrap_or("");
            let nl = n.to_lowercase();
            if nl.contains("windows") && nl.contains("x64") && nl.ends_with(".zip") {
                name = n.to_string();
                url = a
                    .get("browser_download_url")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                break;
            }
        }
    }
    (name, url)
}

fn release_info_from_json(meta: &BranchMeta, data: &serde_json::Value) -> ReleaseInfo {
    let tag = data
        .get("tag_name")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let published_at = data
        .get("published_at")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .chars()
        .take(10)
        .collect::<String>();
    let html_url = data
        .get("html_url")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
        .unwrap_or_else(|| format!("https://github.com/{}/releases", meta.repo));
    let (win_asset_name, win_asset_url) = release_win_asset(data);
    ReleaseInfo {
        branch: meta.id.clone(),
        label: meta.label.clone(),
        repo: meta.repo.clone(),
        tag,
        published_at,
        html_url,
        win_asset_name,
        win_asset_url,
    }
}

pub async fn check_branch_update(branch: String, proxy: String) -> Result<ReleaseInfo, String> {
    let meta = branch_repo(&branch);
    let client = gh_client(&proxy, Duration::from_secs(15))?;

    let latest_url = format!("https://api.github.com/repos/{}/releases/latest", meta.repo);
    let resp = client
        .get(&latest_url)
        .send()
        .await
        .map_err(|e| format!("检查更新请求失败: {}", e))?;

    let data: serde_json::Value = if resp.status().is_success() {
        resp.json().await.map_err(|e| e.to_string())?
    } else {
        // Fallback to first release (covers forks that only publish pre-releases)
        let list_url = format!(
            "https://api.github.com/repos/{}/releases?per_page=1",
            meta.repo
        );
        let r2 = client
            .get(&list_url)
            .send()
            .await
            .map_err(|e| format!("检查更新失败: {}", e))?;
        if !r2.status().is_success() {
            return Err(format!("GitHub API 返回状态: {}", r2.status()));
        }
        let arr: Vec<serde_json::Value> = r2.json().await.map_err(|e| e.to_string())?;
        arr.into_iter()
            .next()
            .ok_or_else(|| format!("{} 暂无已发布的 Release", meta.repo))?
    };

    Ok(release_info_from_json(&meta, &data))
}

/// Fetch the release of a branch (empty tag = latest).
pub async fn fetch_branch_release(branch: &str, tag: &str, proxy: &str) -> Result<ReleaseInfo, String> {
    let tag = tag.trim();
    if tag.is_empty() {
        return check_branch_update(branch.to_string(), proxy.to_string()).await;
    }
    let meta = branch_repo(branch);
    let client = gh_client(proxy, Duration::from_secs(15))?;
    let url = format!(
        "https://api.github.com/repos/{}/releases/tags/{}",
        meta.repo, tag
    );
    let resp = client
        .get(&url)
        .send()
        .await
        .map_err(|e| format!("请求版本信息失败: {}", e))?;
    if !resp.status().is_success() {
        return Err(format!(
            "未找到版本 {}（GitHub API 状态 {}）",
            tag,
            resp.status()
        ));
    }
    let data: serde_json::Value = resp.json().await.map_err(|e| e.to_string())?;
    Ok(release_info_from_json(&meta, &data))
}

/// All installable releases of a branch (those that ship a Windows x64 zip), newest first.
pub async fn list_branch_releases(branch: &str, proxy: &str) -> Result<Vec<ReleaseVersionInfo>, String> {
    let meta = branch_repo(branch);
    let client = gh_client(proxy, Duration::from_secs(15))?;
    let url = format!(
        "https://api.github.com/repos/{}/releases?per_page=40",
        meta.repo
    );
    let resp = client
        .get(&url)
        .send()
        .await
        .map_err(|e| format!("获取版本列表失败: {}", e))?;
    if !resp.status().is_success() {
        return Err(format!("GitHub API 返回状态: {}", resp.status()));
    }
    let arr: Vec<serde_json::Value> = resp.json().await.map_err(|e| e.to_string())?;
    let mut out = Vec::new();
    for data in arr {
        let (win_asset_name, win_asset_url) = release_win_asset(&data);
        if win_asset_url.is_empty() {
            continue;
        }
        out.push(ReleaseVersionInfo {
            tag: data
                .get("tag_name")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
            name: data
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
            published_at: data
                .get("published_at")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .chars()
                .take(10)
                .collect(),
            prerelease: data
                .get("prerelease")
                .and_then(|v| v.as_bool())
                .unwrap_or(false),
            html_url: data
                .get("html_url")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
            win_asset_name,
            win_asset_url,
        });
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// GitHub download acceleration nodes (mirrors) + speed test
// ---------------------------------------------------------------------------

const MIRROR_TEST_URL: &str = "https://github.com/Iridescent10-art/DM-Basalt-Launcher/releases/download/v2.0.0/DM-Basalt-Launcher-v2.0-win-x64.zip";

#[derive(Debug, Clone, Serialize)]
pub struct MirrorTestResult {
    pub id: String,
    pub label: String,
    pub ok: bool,
    pub latency_ms: u64,
    pub speed_kbps: f64,
    pub error: String,
}

async fn test_one_mirror(
    proxy: String,
    id: &'static str,
    label: &'static str,
    prefix: &'static str,
) -> MirrorTestResult {
    let started = Instant::now();
    let result: Result<f64, String> = async {
        let client = gh_client(&proxy, Duration::from_secs(30))?;
        let url = apply_mirror(prefix, MIRROR_TEST_URL);
        let resp = client
            .get(&url)
            .send()
            .await
            .map_err(|e| e.to_string())?;
        if !resp.status().is_success() {
            return Err(format!("HTTP {}", resp.status()));
        }
        let mut resp = resp;
        let mut bytes = 0usize;
        let t0 = Instant::now();
        loop {
            if t0.elapsed() > Duration::from_secs(4) || bytes >= 512 * 1024 {
                break;
            }
            match tokio::time::timeout(Duration::from_secs(8), resp.chunk()).await {
                Ok(Ok(Some(c))) => bytes += c.len(),
                Ok(Ok(None)) => break,
                Ok(Err(e)) => return Err(e.to_string()),
                Err(_) => break,
            }
        }
        if bytes == 0 {
            return Err("未收到数据".to_string());
        }
        let secs = t0.elapsed().as_secs_f64().max(0.001);
        Ok(bytes as f64 / 1024.0 / secs)
    }
    .await;
    match result {
        Ok(speed) => MirrorTestResult {
            id: id.to_string(),
            label: label.to_string(),
            ok: true,
            latency_ms: started.elapsed().as_millis() as u64,
            speed_kbps: (speed * 10.0).round() / 10.0,
            error: String::new(),
        },
        Err(e) => MirrorTestResult {
            id: id.to_string(),
            label: label.to_string(),
            ok: false,
            latency_ms: started.elapsed().as_millis() as u64,
            speed_kbps: 0.0,
            error: e,
        },
    }
}

/// Concurrently probe all mirror nodes (and direct) and return them sorted fastest first.
pub async fn test_mirrors(proxy: &str) -> Vec<MirrorTestResult> {
    let nodes: [(&'static str, &'static str, &'static str); 4] = [
        ("ghproxy", "GH-Proxy", "https://gh-proxy.com/"),
        ("ghfast", "GHFast", "https://ghfast.top/"),
        ("ghproxy_pub", "GHProxy", "https://ghproxy.net/"),
        ("direct", "官方直连", ""),
    ];
    let mut handles = Vec::new();
    for (id, label, prefix) in nodes {
        let proxy = proxy.to_string();
        handles.push(tokio::spawn(async move {
            test_one_mirror(proxy, id, label, prefix).await
        }));
    }
    let mut out = Vec::new();
    for h in handles {
        if let Ok(r) = h.await {
            out.push(r);
        }
    }
    out.sort_by(|a, b| match (a.ok, b.ok) {
        (true, false) => std::cmp::Ordering::Less,
        (false, true) => std::cmp::Ordering::Greater,
        _ => b
            .speed_kbps
            .partial_cmp(&a.speed_kbps)
            .unwrap_or(std::cmp::Ordering::Equal),
    });
    out
}

/// Resolve the mirror to use for a download: explicit node id, or "auto" -> test all and pick fastest.
/// Returns (chosen node id, prefix).
pub async fn resolve_download_mirror(proxy: &str, node: &str) -> (String, String) {
    let n = node.trim();
    if n.is_empty() || n == "auto" {
        let res = test_mirrors(proxy).await;
        if let Some(best) = res.iter().find(|r| r.ok) {
            return (best.id.clone(), mirror_prefix(&best.id));
        }
        return ("direct".to_string(), String::new());
    }
    (n.to_string(), mirror_prefix(n))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mirror_prefix_and_apply() {
        assert_eq!(mirror_prefix("ghproxy"), "https://gh-proxy.com/");
        assert_eq!(mirror_prefix("ghfast"), "https://ghfast.top/");
        assert_eq!(mirror_prefix("ghproxy_pub"), "https://ghproxy.net/");
        assert_eq!(mirror_prefix("direct"), "");
        assert_eq!(
            apply_mirror("https://gh-proxy.com/", "https://github.com/a/b.zip"),
            "https://gh-proxy.com/https://github.com/a/b.zip"
        );
        assert_eq!(
            apply_mirror("", "https://github.com/a/b.zip"),
            "https://github.com/a/b.zip"
        );
        assert_eq!(apply_mirror("https://x/", "https://example.com/a"), "https://example.com/a");
    }

    // Network checks against GitHub and the mirror nodes (uses the local proxy).
    #[tokio::test]
    async fn network_probe_releases_and_mirrors() {
        let proxy = "http://127.0.0.1:7897";
        let res = test_mirrors(proxy).await;
        eprintln!("mirrors: {}", serde_json::to_string(&res).unwrap());
        assert_eq!(res.len(), 4);
        assert!(res.iter().any(|r| r.ok), "no mirror reachable");
        let list = list_branch_releases("ada", proxy).await.unwrap();
        eprintln!("ada releases: {} latest {}", list.len(), list.iter().map(|r| r.tag.clone()).collect::<Vec<_>>().join(","));
        assert!(!list.is_empty());
        let rel = fetch_branch_release("ada", &list[0].tag, proxy).await.unwrap();
        assert!(!rel.win_asset_url.is_empty());
        let (node, prefix) = resolve_download_mirror(proxy, "auto").await;
        eprintln!("auto mirror -> {} {}", node, prefix);
    }
}
