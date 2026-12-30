use serde::Serialize;
use std::time::Duration;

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

pub async fn check_branch_update(branch: String, proxy: String) -> Result<ReleaseInfo, String> {
    let meta = branch_repo(&branch);
    let mut builder = reqwest::Client::builder()
        .user_agent("Basalt-Launcher/2.0")
        .timeout(Duration::from_secs(15));
    if !proxy.trim().is_empty() {
        let p = reqwest::Proxy::all(proxy.trim()).map_err(|e| format!("代理格式错误: {}", e))?;
        builder = builder.proxy(p);
    }
    let client = builder.build().map_err(|e| e.to_string())?;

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

    let mut win_asset_name = String::new();
    let mut win_asset_url = String::new();
    if let Some(assets) = data.get("assets").and_then(|v| v.as_array()) {
        for a in assets {
            let name = a.get("name").and_then(|v| v.as_str()).unwrap_or("");
            let nl = name.to_lowercase();
            if nl.contains("windows") && nl.contains("x64") && nl.ends_with(".zip") {
                win_asset_name = name.to_string();
                win_asset_url = a
                    .get("browser_download_url")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                break;
            }
        }
    }

    Ok(ReleaseInfo {
        branch: meta.id,
        label: meta.label,
        repo: meta.repo,
        tag,
        published_at,
        html_url,
        win_asset_name,
        win_asset_url,
    })
}
