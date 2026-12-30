use serde::{Deserialize, Serialize};
use std::fs;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command as TokioCommand;
use tokio::sync::Mutex;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RemoteBasaltFile {
    pub filename: String,
    pub size_bytes: u64,
    pub size_gib: f64,
    pub exists_local: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct DownloadProgressPayload {
    pub active: bool,
    pub text: String,
    pub written_gib: f64,
    pub speed_mbs: f64,
}

#[derive(Clone)]
pub struct DownloadManager {
    pub active_pid: Arc<Mutex<Option<u32>>>,
    pub deploy_token: Arc<AtomicBool>,
}

impl DownloadManager {
    pub fn new() -> Self {
        Self {
            active_pid: Arc::new(Mutex::new(None)),
            deploy_token: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn set_deploy_cancel(&self, v: bool) {
        self.deploy_token.store(v, Ordering::Relaxed);
    }

    pub async fn cancel(&self) {
        let pid_opt = { self.active_pid.lock().await.take() };
        if let Some(pid) = pid_opt {
            let _ = std::process::Command::new("taskkill")
                .args(["/F", "/T", "/PID", &pid.to_string()])
                .creation_flags(CREATE_NO_WINDOW)
                .output();
        }
    }

    pub fn cancel_blocking(&self) {
        if let Ok(mut g) = self.active_pid.try_lock() {
            if let Some(pid) = g.take() {
                let _ = std::process::Command::new("taskkill")
                    .args(["/F", "/T", "/PID", &pid.to_string()])
                    .creation_flags(CREATE_NO_WINDOW)
                    .output();
            }
        }
    }
}

pub async fn fetch_hf_repo_files(
    repo_id: String,
    models_dir: String,
    proxy: String,
    endpoint: String,
) -> Result<Vec<RemoteBasaltFile>, String> {
    let repo = repo_id.trim();
    if repo.is_empty() || !repo.contains('/') {
        return Err("请输入合法的 Hugging Face 仓库 ID，例如 user/repo".to_string());
    }
    let mut builder = reqwest::Client::builder()
        .user_agent("Basalt-Ada-Launcher/1.0")
        .timeout(Duration::from_secs(20));
    if !proxy.trim().is_empty() {
        let p = reqwest::Proxy::all(proxy.trim()).map_err(|e| format!("代理格式错误: {}", e))?;
        builder = builder.proxy(p);
    }
    let client = builder.build().map_err(|e| e.to_string())?;
    let url = format!(
        "{}/api/models/{}/tree/main",
        endpoint.trim().trim_end_matches('/'),
        repo
    );
    let resp = client
        .get(&url)
        .send()
        .await
        .map_err(|e| format!("请求 Hugging Face 失败: {}", e))?;
    if !resp.status().is_success() {
        return Err(format!("Hugging Face 返回错误状态: {}", resp.status()));
    }
    let items: Vec<serde_json::Value> = resp
        .json()
        .await
        .map_err(|e| format!("解析文件列表失败: {}", e))?;

    let models_dir = Path::new(&models_dir);
    let mut out = Vec::new();
    for item in items {
        let path = item.get("path").and_then(|v| v.as_str()).unwrap_or("");
        if path.to_lowercase().ends_with(".basalt") {
            let size_bytes = item.get("size").and_then(|v| v.as_u64()).unwrap_or(0);
            let fname = Path::new(path)
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or(path);
            let exists_local = models_dir.join(fname).is_file();
            out.push(RemoteBasaltFile {
                filename: path.to_string(),
                size_bytes,
                size_gib: size_bytes as f64 / (1024.0 * 1024.0 * 1024.0),
                exists_local,
            });
        }
    }
    out.sort_by(|a, b| b.size_bytes.cmp(&a.size_bytes));
    Ok(out)
}

fn dir_written_bytes(models_dir: &Path, filenames: &[String]) -> u64 {
    let mut total = 0u64;
    let cache_dir = models_dir.join(".cache");
    if cache_dir.is_dir() {
        fn walk(p: &Path, acc: &mut u64) {
            if let Ok(entries) = fs::read_dir(p) {
                for e in entries.flatten() {
                    let ep = e.path();
                    if ep.is_dir() {
                        walk(&ep, acc);
                    } else if ep
                        .file_name()
                        .and_then(|n| n.to_str())
                        .map(|s| s.ends_with(".incomplete"))
                        .unwrap_or(false)
                    {
                        if let Ok(m) = fs::metadata(&ep) {
                            *acc += m.len();
                        }
                    }
                }
            }
        }
        walk(&cache_dir, &mut total);
    }
    for name in filenames {
        let fname = Path::new(name)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(name);
        if let Ok(m) = fs::metadata(models_dir.join(fname)) {
            total += m.len();
        }
    }
    total
}

pub async fn start_xet_download(
    app: AppHandle,
    mgr: DownloadManager,
    repo_id: String,
    filenames: Vec<String>,
    models_dir: String,
    proxy: String,
    concurrency: u32,
    cache_gb: u32,
    endpoint: String,
) -> Result<(), String> {
    if filenames.is_empty() {
        return Err("请至少勾选一个 .basalt 文件".to_string());
    }
    {
        let g = mgr.active_pid.lock().await;
        if g.is_some() {
            return Err("已有下载任务正在运行".to_string());
        }
    }

    let models_dir = PathBuf::from(&models_dir);
    let _ = fs::create_dir_all(&models_dir);

    let mut args = vec![
        "--from".to_string(),
        "huggingface_hub[hf_xet]".to_string(),
        "hf".to_string(),
        "download".to_string(),
        repo_id.trim().to_string(),
    ];
    for f in &filenames {
        args.push(f.clone());
    }
    args.push("--local-dir".to_string());
    args.push(models_dir.to_string_lossy().to_string());
    args.push("--max-workers".to_string());
    args.push("2".to_string());

    let conc = concurrency.clamp(4, 32);
    let cache_bytes = (cache_gb.clamp(4, 40) as u64) * 1_000_000_000;

    let mut cmd = TokioCommand::new("uvx");
    cmd.args(&args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .stdin(Stdio::null())
        .env("HF_XET_NUM_CONCURRENT_RANGE_GETS", conc.to_string())
        .env("HF_XET_CHUNK_CACHE_SIZE_BYTES", cache_bytes.to_string())
        .env("HF_HUB_DISABLE_PROGRESS_BARS", "0")
        .env("PYTHONUTF8", "1")
        .creation_flags(CREATE_NO_WINDOW);

    if !proxy.trim().is_empty() {
        cmd.env("HTTP_PROXY", proxy.trim());
        cmd.env("HTTPS_PROXY", proxy.trim());
    }
    if !endpoint.trim().is_empty() {
        cmd.env("HF_ENDPOINT", endpoint.trim());
    }

    let mut child = cmd
        .spawn()
        .map_err(|e| format!("无法启动 uvx / hf_xet 下载进程（请确认已安装 uv）: {}", e))?;
    let pid = child.id();
    {
        let mut g = mgr.active_pid.lock().await;
        *g = pid;
    }

    let _ = app.emit(
        "dl-log",
        format!(
            "[Xet] 开始并发下载 {} 个文件 -> {} (代理: {}, 并发分块: {})",
            filenames.len(),
            models_dir.display(),
            if proxy.trim().is_empty() {
                "直连"
            } else {
                proxy.trim()
            },
            conc
        ),
    );
    let _ = app.emit(
        "dl-progress",
        DownloadProgressPayload {
            active: true,
            text: "正在初始化 Xet 并发下载...".to_string(),
            written_gib: 0.0,
            speed_mbs: 0.0,
        },
    );

    if let Some(out) = child.stdout.take() {
        let a = app.clone();
        tokio::spawn(async move {
            let mut r = BufReader::new(out).lines();
            while let Ok(Some(line)) = r.next_line().await {
                let s = line.trim();
                if !s.is_empty() {
                    let _ = a.emit("dl-log", s);
                }
            }
        });
    }
    if let Some(err) = child.stderr.take() {
        let a = app.clone();
        tokio::spawn(async move {
            let mut r = BufReader::new(err).lines();
            while let Ok(Some(line)) = r.next_line().await {
                let s = line.trim();
                if !s.is_empty() {
                    let _ = a.emit("dl-log", s);
                }
            }
        });
    }

    // Progress monitor task
    let mgr_mon = mgr.clone();
    let app_mon = app.clone();
    let mdir_mon = models_dir.clone();
    let files_mon = filenames.clone();
    tokio::spawn(async move {
        let mut last_b = dir_written_bytes(&mdir_mon, &files_mon);
        let mut last_t = Instant::now();
        loop {
            tokio::time::sleep(Duration::from_secs(2)).await;
            let cur_pid = { *mgr_mon.active_pid.lock().await };
            if cur_pid != pid || cur_pid.is_none() {
                break;
            }
            let cur_b = dir_written_bytes(&mdir_mon, &files_mon);
            let dt = last_t.elapsed().as_secs_f64().max(0.1);
            let speed = cur_b.saturating_sub(last_b) as f64 / (1024.0 * 1024.0) / dt;
            let gib = cur_b as f64 / (1024.0 * 1024.0 * 1024.0);
            let _ = app_mon.emit(
                "dl-progress",
                DownloadProgressPayload {
                    active: true,
                    text: format!("已落盘 {:.2} GiB  ·  当前落盘速率 {:.1} MB/s", gib, speed),
                    written_gib: gib,
                    speed_mbs: speed,
                },
            );
            last_b = cur_b;
            last_t = Instant::now();
        }
    });

    // Wait exit task
    let mgr_wait = mgr.clone();
    let app_wait = app.clone();
    tokio::spawn(async move {
        let status = child.wait().await;
        let was_cancelled = {
            let mut g = mgr_wait.active_pid.lock().await;
            let c = g.is_none();
            *g = None;
            c
        };
        let (ok, msg) = match status {
            Ok(s) if s.success() => (true, "所选模型已全部下载并校验完成".to_string()),
            _ if was_cancelled => (false, "下载已手动取消（支持随时断点续传）".to_string()),
            Ok(s) => (
                false,
                format!("下载进程异常退出 (code={})", s.code().unwrap_or(-1)),
            ),
            Err(e) => (false, format!("等待下载进程失败: {}", e)),
        };
        let _ = app_wait.emit("dl-log", format!("[结果] {}", msg));
        let _ = app_wait.emit(
            "dl-finished",
            serde_json::json!({ "ok": ok, "message": msg }),
        );
    });

    Ok(())
}
