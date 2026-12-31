use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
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
    /// 磁盘上残留的断点（incomplete）字节数，0 表示无断点
    pub partial_bytes: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct DownloadProgressPayload {
    pub active: bool,
    pub text: String,
    pub written_gib: f64,
    pub speed_mbs: f64,
    pub net_speed_mbs: f64,
    pub total_gib: f64,
    pub percent: f64,
    pub files: Vec<FileProgress>,
}

#[derive(Debug, Clone, Serialize)]
pub struct FileProgress {
    pub filename: String,
    pub total_bytes: u64,
    pub done_bytes: u64,
    pub percent: f64,
    /// 同前缀全部 incomplete 的字节总和（删除断点按钮用）
    pub partial_bytes: u64,
    /// "exists" | "downloading" | "pending"
    pub state: String,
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
                partial_bytes: 0,
            });
        }
    }
    out.sort_by(|a, b| b.size_bytes.cmp(&a.size_bytes));
    // 附带断点占用，供前端显示「删除断点」按钮
    let picks: Vec<(String, u64)> = out
        .iter()
        .map(|r| (r.filename.clone(), r.size_bytes))
        .collect();
    let (_written, prog) = selected_progress(models_dir, &picks);
    for (r, p) in out.iter_mut().zip(prog.iter()) {
        r.partial_bytes = p.partial_bytes;
    }
    Ok(out)
}

/// ===== 复刻 huggingface_hub 的断点文件命名规则 =====
/// local_dir 模式下 incomplete 文件名为：
///   "<base64url(sha1("<文件名>.metadata"))>.<etag>.incomplete"
/// 见 huggingface_hub/_local_folder.py 的 _short_hash 与 incomplete_path。
const B64URL: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

fn base64url_padded(bytes: &[u8]) -> String {
    let mut out = String::with_capacity((bytes.len() + 2) / 3 * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = *chunk.get(1).unwrap_or(&0) as u32;
        let b2 = *chunk.get(2).unwrap_or(&0) as u32;
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(B64URL[(n >> 18) as usize & 63] as char);
        out.push(B64URL[(n >> 12) as usize & 63] as char);
        if chunk.len() > 1 {
            out.push(B64URL[(n >> 6) as usize & 63] as char);
        }
        if chunk.len() > 2 {
            out.push(B64URL[n as usize & 63] as char);
        }
    }
    for _ in 0..(3 - bytes.len() % 3) % 3 {
        out.push('=');
    }
    out
}

fn sha1_digest(data: &[u8]) -> [u8; 20] {
    let mut h = [0x67452301u32, 0xEFCDAB89, 0x98BADCFE, 0x10325476, 0xC3D2E1F0];
    let mut msg = data.to_vec();
    let bit_len = (data.len() as u64).wrapping_mul(8);
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());
    for chunk in msg.chunks(64) {
        let mut w = [0u32; 80];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                chunk[i * 4],
                chunk[i * 4 + 1],
                chunk[i * 4 + 2],
                chunk[i * 4 + 3],
            ]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let (mut a, mut b, mut c, mut d, mut e) = (h[0], h[1], h[2], h[3], h[4]);
        for i in 0..80 {
            let (f, k): (u32, u32) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5A827999),
                20..=39 => (b ^ c ^ d, 0x6ED9EBA1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1BBCDC),
                _ => (b ^ c ^ d, 0xCA62C1D6),
            };
            let tmp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(w[i]);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = tmp;
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
    }
    let mut out = [0u8; 20];
    for (i, v) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&v.to_be_bytes());
    }
    out
}

fn incomplete_prefix(basename: &str) -> String {
    base64url_padded(&sha1_digest(format!("{}.metadata", basename).as_bytes()))
}

fn gib(bytes: u64) -> f64 {
    bytes as f64 / (1024.0 * 1024.0 * 1024.0)
}

fn fmt_eta(secs: f64) -> String {
    let s = secs.round() as i64;
    let h = s / 3600;
    let m = (s % 3600) / 60;
    let ss = s % 60;
    if h > 0 {
        format!("{}h{:02}m", h, m)
    } else if m > 0 {
        format!("{}m{:02}s", m, ss)
    } else {
        format!("{}s", ss)
    }
}

/// 按勾选文件逐个统计进度：本地已存在 → exists；命中 incomplete → downloading；否则 pending。
/// xet 全局缓存（logs 除外）字节数：chunk 下载活动最先体现在这里，
/// 速率采样并入它，避免「已在下载但速率长期 0」的观感。
fn xet_cache_bytes() -> u64 {
    let home = std::env::var("USERPROFILE")
        .or_else(|_| std::env::var("HOME"))
        .unwrap_or_default();
    if home.is_empty() {
        return 0;
    }
    let root = Path::new(&home)
        .join(".cache")
        .join("huggingface")
        .join("xet");
    fn walk(p: &Path, acc: &mut u64) {
        if let Ok(rd) = fs::read_dir(p) {
            for e in rd.flatten() {
                let ep = e.path();
                if ep.is_dir() {
                    walk(&ep, acc);
                } else if let Ok(m) = fs::metadata(&ep) {
                    *acc += m.len();
                }
            }
        }
    }
    let mut total = 0u64;
    if let Ok(rd) = fs::read_dir(&root) {
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            if name == "logs" {
                continue;
            }
            let ep = e.path();
            if ep.is_dir() {
                walk(&ep, &mut total);
            } else if let Ok(m) = fs::metadata(&ep) {
                total += m.len();
            }
        }
    }
    total
}

/// 删除某个文件残留的断点数据（全部同前缀 incomplete + metadata + lock）。
/// 返回 (释放字节数, 删除失败的文件名列表)，失败通常是进程仍占用句柄。
pub fn delete_partial_file(models_dir: &Path, filename: &str) -> Result<(u64, Vec<String>), String> {
    let base = Path::new(filename)
        .file_name()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "非法文件名".to_string())?;
    let dl_dir = models_dir.join(".cache").join("huggingface").join("download");
    let prefix = incomplete_prefix(base);
    let mut freed = 0u64;
    let mut failed = Vec::new();
    if let Ok(rd) = fs::read_dir(&dl_dir) {
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            let hit = (name.starts_with(&prefix) && name.ends_with(".incomplete"))
                || name == format!("{}.metadata", base)
                || name == format!("{}.lock", base);
            if hit {
                let p = e.path();
                let len = fs::metadata(&p).map(|m| m.len()).unwrap_or(0);
                match fs::remove_file(&p) {
                    Ok(_) => {
                        if name.ends_with(".incomplete") {
                            freed += len;
                        }
                    }
                    Err(_) => failed.push(name),
                }
            }
        }
    }
    Ok((freed, failed))
}

// ===== 下载进程 pid 落盘记录（跨重启清理孤儿进程用） =====
fn dl_pid_path(models_dir: &Path) -> PathBuf {
    models_dir.join(".hf-dl-active-pid")
}

pub fn write_dl_pid(models_dir: &Path, pid: u32) {
    let _ = fs::write(dl_pid_path(models_dir), pid.to_string());
}

pub fn read_dl_pid(models_dir: &Path) -> Option<u32> {
    fs::read_to_string(dl_pid_path(models_dir))
        .ok()?
        .trim()
        .parse()
        .ok()
}

pub fn clear_dl_pid(models_dir: &Path) {
    let _ = fs::remove_file(dl_pid_path(models_dir));
}

const DL_PROC_NAMES: [&str; 4] = ["uvx.exe", "uv.exe", "python.exe", "hf.exe"];

/// 校验 pid 确实是下载相关进程后再 taskkill 整棵进程树，避免误杀无关进程。
pub fn taskkill_download_proc(pid: u32) -> bool {
    let out = std::process::Command::new("tasklist")
        .args(["/FI", &format!("PID eq {}", pid), "/NH", "/FO", "CSV"])
        .creation_flags(CREATE_NO_WINDOW)
        .output();
    let text = match out {
        Ok(o) => String::from_utf8_lossy(&o.stdout).into_owned(),
        Err(_) => return false,
    };
    let name = text
        .lines()
        .next()
        .unwrap_or("")
        .split(',')
        .next()
        .unwrap_or("")
        .trim()
        .trim_matches('"');
    if !DL_PROC_NAMES.contains(&name) {
        return false;
    }
    let _ = std::process::Command::new("taskkill")
        .args(["/F", "/T", "/PID", &pid.to_string()])
        .creation_flags(CREATE_NO_WINDOW)
        .output();
    true
}

fn selected_progress(models_dir: &Path, picks: &[(String, u64)]) -> (u64, Vec<FileProgress>) {
    let dl_dir = models_dir.join(".cache").join("huggingface").join("download");
    let mut incompletes: Vec<String> = Vec::new();
    if let Ok(rd) = fs::read_dir(&dl_dir) {
        for e in rd.flatten() {
            if let Some(n) = e.file_name().to_str() {
                if n.ends_with(".incomplete") {
                    incompletes.push(n.to_string());
                }
            }
        }
    }
    let mut written = 0u64;
    let mut files = Vec::with_capacity(picks.len());
    for (name, total) in picks {
        let base = Path::new(name)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or(name)
            .to_string();
        let local = models_dir.join(&base);
        let mut partial_sum_out = 0u64;
        let (done, state) = if local.is_file() {
            (
                fs::metadata(&local).map(|m| m.len()).unwrap_or(*total),
                "exists",
            )
        } else {
            // 同前缀可能有多个 incomplete（历史会话留下的孤儿文件 + 新会话刚建的空文件）：
            // 进度取体积最大的那个（真正持有数据的活跃/断点文件），
            // partial_bytes 取全部之和（删除按钮会清掉所有同前缀 incomplete）。
            let prefix = incomplete_prefix(&base);
            let mut done = 0u64;
            let mut any = false;
            for n in incompletes.iter().filter(|n| n.starts_with(&prefix)) {
                if let Ok(m) = fs::metadata(dl_dir.join(n)) {
                    any = true;
                    partial_sum_out += m.len();
                    if m.len() > done {
                        done = m.len();
                    }
                }
            }
            if any {
                (done, "downloading")
            } else {
                (0, "pending")
            }
        };
        written += done;
        let percent = if *total > 0 {
            (done as f64 / *total as f64 * 100.0).min(100.0)
        } else {
            0.0
        };
        files.push(FileProgress {
            filename: name.clone(),
            total_bytes: *total,
            done_bytes: done,
            percent,
            partial_bytes: if state == "exists" { 0 } else { partial_sum_out },
            state: state.to_string(),
        });
    }
    (written, files)
}

fn build_progress_payload(
    active: bool,
    written: u64,
    total: u64,
    speed_mbs: f64,
    net_speed_mbs: f64,
    files: Vec<FileProgress>,
) -> DownloadProgressPayload {
    let percent = if total > 0 {
        (written as f64 / total as f64 * 100.0).min(100.0)
    } else {
        0.0
    };
    let mut text = if active {
        format!(
            "已落盘 {:.2} / {:.2} GiB ({:.0}%)  ·  网络下载 {:.1} MB/s  ·  落盘 {:.1} MB/s",
            gib(written),
            gib(total),
            percent,
            net_speed_mbs,
            speed_mbs
        )
    } else {
        String::new()
    };
    if active && speed_mbs > 0.1 {
        let eta = total.saturating_sub(written) as f64 / (speed_mbs * 1024.0 * 1024.0);
        if eta.is_finite() && eta > 1.0 {
            text.push_str(&format!("  ·  预计剩余 {}", fmt_eta(eta)));
        }
    }
    DownloadProgressPayload {
        active,
        text,
        written_gib: gib(written),
        speed_mbs,
        net_speed_mbs,
        total_gib: gib(total),
        percent,
        files,
    }
}

pub async fn start_xet_download(
    app: AppHandle,
    mgr: DownloadManager,
    repo_id: String,
    filenames: Vec<String>,
    sizes: Vec<u64>,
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

    // 勾选文件 -> 远端体积，用于逐文件进度条
    let mut sizes = sizes;
    while sizes.len() < filenames.len() {
        sizes.push(0);
    }
    let picks: Vec<(String, u64)> = filenames
        .iter()
        .cloned()
        .zip(sizes.into_iter())
        .take(filenames.len())
        .collect();
    let total_bytes: u64 = picks.iter().map(|p| p.1).sum();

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
    if let Some(p) = pid {
        write_dl_pid(&models_dir, p);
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
        build_progress_payload(
            true,
            0,
            total_bytes,
            0.0,
            0.0,
            selected_progress(&models_dir, &picks).1,
        ),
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

    // Progress monitor task：每 2s 采样一次落盘字节，10s 滑动窗口算速率
    let mgr_mon = mgr.clone();
    let app_mon = app.clone();
    let mdir_mon = models_dir.clone();
    let picks_mon = picks.clone();
    tokio::spawn(async move {
        let mut window: VecDeque<(Instant, u64)> = VecDeque::new();
        // 网卡累计接收字节：网络下载速度即时可见，不依赖 xet 落盘节奏
        let mut nets = sysinfo::Networks::new_with_refreshed_list();
        let mut net_window: VecDeque<(Instant, u64)> = VecDeque::new();
        loop {
            tokio::time::sleep(Duration::from_secs(2)).await;
            let cur_pid = { *mgr_mon.active_pid.lock().await };
            if cur_pid != pid || cur_pid.is_none() {
                break;
            }
            let (written, files) = selected_progress(&mdir_mon, &picks_mon);
            let now = Instant::now();
            let activity = written + xet_cache_bytes();
            window.push_back((now, activity));
            while window
                .front()
                .map(|(t, _)| now.duration_since(*t).as_secs_f64() > 10.0)
                .unwrap_or(false)
            {
                window.pop_front();
            }
            let speed = if window.len() >= 2 {
                let (t0, b0) = *window.front().unwrap();
                let dt = now.duration_since(t0).as_secs_f64().max(0.1);
                activity.saturating_sub(b0) as f64 / (1024.0 * 1024.0) / dt
            } else {
                0.0
            };
            nets.refresh(false);
            // 注意：received() 是「距上次 refresh 的增量」而非累计值，
            // 滑动窗口差分必须用累计值 total_received()，否则速率互相抵消/稀释。
            let recv: u64 = nets.iter().map(|(_, d)| d.total_received()).sum();
            net_window.push_back((now, recv));
            while net_window
                .front()
                .map(|(t, _)| now.duration_since(*t).as_secs_f64() > 10.0)
                .unwrap_or(false)
            {
                net_window.pop_front();
            }
            let net_speed = if net_window.len() >= 2 {
                let (t0, b0) = *net_window.front().unwrap();
                let dt = now.duration_since(t0).as_secs_f64().max(0.1);
                recv.saturating_sub(b0) as f64 / (1024.0 * 1024.0) / dt
            } else {
                0.0
            };
            let _ = app_mon.emit(
                "dl-progress",
                build_progress_payload(true, written, total_bytes, speed, net_speed, files),
            );
        }
    });

    // Wait exit task
    let mgr_wait = mgr.clone();
    let app_wait = app.clone();
    let mdir_wait = models_dir.clone();
    tokio::spawn(async move {
        let status = child.wait().await;
        clear_dl_pid(&mdir_wait);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha1_known_vector() {
        let d = sha1_digest(b"abc");
        let hex: String = d.iter().map(|b| format!("{:02x}", b)).collect();
        assert_eq!(hex, "a9993e364706816aba3e25717850c26c9cd0d89d");
    }

    #[test]
    fn base64url_padded_known() {
        assert_eq!(base64url_padded(&[]), "");
        assert_eq!(base64url_padded(&[0, 0, 0]), "AAAA");
        assert_eq!(base64url_padded(&[0xFB, 0xFF]), "-_8=");
        assert_eq!(base64url_padded(&[0xAB]), "qw==");
    }

    /// 与实机 .cache/huggingface/download 下 incomplete 前缀比对（huggingface_hub 命名规则）
    #[test]
    fn hf_incomplete_prefix_matches_disk() {
        assert_eq!(
            incomplete_prefix("Qwen4-35B-A3B-Uncensored-STQ-3.000bpw-16GB.basalt"),
            "N6nvPbKmSVpHq6eeyhbgiNeoVq0="
        );
        assert_eq!(
            incomplete_prefix("Qwen4-35B-A3B-Uncensored-STQ-2.000bpw-6GB-8GB.basalt"),
            "pzG-KR-Id79C1NO-ZDCp7KD_gjI="
        );
    }
}
