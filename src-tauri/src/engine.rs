use serde::Serialize;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter};
use tokio::process::Command as TokioCommand;
use tokio::sync::Mutex;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Find the PID listening on a local TCP port (Windows `netstat -ano`).
fn pid_listening_on(port: u16) -> Option<u32> {
    let out = std::process::Command::new("netstat")
        .args(["-ano"])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    for line in text.lines() {
        let c: Vec<&str> = line.split_whitespace().collect();
        if c.len() >= 5
            && c[0].eq_ignore_ascii_case("TCP")
            && c[3].eq_ignore_ascii_case("LISTENING")
        {
            if c[1].rsplit_once(':').and_then(|(_, p)| p.parse::<u16>().ok()) == Some(port) {
                if let Ok(pid) = c[4].parse::<u32>() {
                    return Some(pid);
                }
            }
        }
    }
    None
}

/// Walk up the parent chain and return the topmost process that belongs to the
/// Basalt service (basalt.exe wrapper or python -m serve.server). Returns None
/// if the chain is NOT a Basalt service, so unrelated programs on the port are
/// never killed.
fn service_root_pid(pid: u32) -> Option<u32> {
    let script = r#"
$ErrorActionPreference='SilentlyContinue'
$p = Get-CimInstance Win32_Process -Filter 'ProcessId=__PID__'
if(-not $p){ Write-Output 'NONE'; exit 0 }
$b = ($p.Name -eq 'basalt.exe') -or ($p.Name -eq 'python.exe' -and $p.CommandLine -match 'serve\.server|basalt')
if(-not $b){ Write-Output 'NONE'; exit 0 }
$root = $p
while($true){
  $ppid = $root.ParentProcessId
  if(-not $ppid){ break }
  $par = Get-CimInstance Win32_Process -Filter ('ProcessId=' + $ppid)
  if(-not $par){ break }
  $ok = ($par.Name -eq 'basalt.exe') -or ($par.Name -eq 'python.exe' -and $par.CommandLine -match 'serve\.server|basalt')
  if($ok){ $root = $par } else { break }
}
Write-Output $root.ProcessId
"#
    .replace("__PID__", &pid.to_string());
    let out = std::process::Command::new("powershell")
        .args(["-NoProfile", "-NonInteractive", "-Command", &script])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .ok()?;
    let s = String::from_utf8_lossy(&out.stdout);
    let first = s.lines().next()?.trim();
    first.parse::<u32>().ok()
}

/// First line of the engine API key sidecar (None when no key is set).
fn sidecar_api_key(basalt_dir: &str) -> Option<String> {
    std::fs::read_to_string(Path::new(basalt_dir).join("engine_api_key.txt"))
        .ok()
        .and_then(|t| t.lines().next().map(|l| l.trim().to_string()))
        .filter(|k| !k.is_empty())
}

fn kill_tree(pid: u32) {
    let _ = std::process::Command::new("taskkill")
        .args(["/F", "/T", "/PID", &pid.to_string()])
        .creation_flags(CREATE_NO_WINDOW)
        .output();
}

/// Kill any Basalt service still listening on `port`, even if the launcher
/// lost track of its PID (e.g. the previous launcher was force-killed).
fn cleanup_port_service(port: u16) -> Option<u32> {
    let mut killed = None;
    for _ in 0..3 {
        let pid = match pid_listening_on(port) {
            Some(p) => p,
            None => break,
        };
        let root = match service_root_pid(pid) {
            Some(r) => r,
            None => break,
        };
        kill_tree(root);
        killed = Some(root);
        std::thread::sleep(Duration::from_millis(350));
    }
    killed
}

#[derive(Debug, Clone, Serialize)]
pub struct EngineStatusPayload {
    pub state: String, // stopped | starting | running | stopping
    pub pid: Option<u32>,
    pub url: String,
    pub uptime_secs: u64,
}

pub struct EngineInner {
    pub state: String,
    pub pid: Option<u32>,
    pub port: u16,
    pub url: String,
    pub started_at: Option<Instant>,
}

#[derive(Clone)]
pub struct EngineManager {
    pub inner: Arc<Mutex<EngineInner>>,
}

impl EngineManager {
    pub fn new() -> Self {
        Self {
            inner: Arc::new(Mutex::new(EngineInner {
                state: "stopped".to_string(),
                pid: None,
                port: 8081,
                url: "http://127.0.0.1:8081".to_string(),
                started_at: None,
            })),
        }
    }

    pub async fn status(&self) -> EngineStatusPayload {
        let g = self.inner.lock().await;
        let uptime = g.started_at.map(|t| t.elapsed().as_secs()).unwrap_or(0);
        EngineStatusPayload {
            state: g.state.clone(),
            pid: g.pid,
            url: g.url.clone(),
            uptime_secs: uptime,
        }
    }

    async fn emit_status(&self, app: &AppHandle) {
        let st = self.status().await;
        let _ = app.emit("engine-status", st);
    }

    fn create_log_file(path: &Path) -> Result<std::fs::File, String> {
        let _ = std::fs::remove_file(path);
        std::fs::File::create(path).map_err(|e| format!("创建引擎日志文件失败: {}", e))
    }

    /// 尾随日志文件并转发 engine-log 事件。
    /// 引擎输出重定向到文件而非管道：启动器重启/被强杀不会弄断管道，
    /// basalt 不会因写日志失败而 panic 退出；引擎存活时重启启动器可自动接管日志。
    fn spawn_log_tail(path: PathBuf, app: AppHandle, mgr: EngineManager, port_str: String) {
        tokio::spawn(async move {
            let mut offset: u64 = 0;
            loop {
                tokio::time::sleep(Duration::from_millis(250)).await;
                let file = match std::fs::File::open(&path) {
                    Ok(f) => f,
                    Err(_) => continue,
                };
                use std::io::{BufRead, Seek, SeekFrom};
                let mut file = file;
                if file.seek(SeekFrom::Start(offset)).is_err() {
                    offset = 0;
                    if file.seek(SeekFrom::Start(0)).is_err() {
                        continue;
                    }
                }
                let mut reader = std::io::BufReader::new(file);
                loop {
                    let mut line = String::new();
                    match reader.read_line(&mut line) {
                        Ok(0) => break,
                        Ok(n) => {
                            offset += n as u64;
                            let trimmed = line.trim_end_matches(['\r', '\n']);
                            if trimmed.is_empty() {
                                continue;
                            }
                            let _ = app.emit("engine-log", trimmed);
                            let low = trimmed.to_lowercase();
                            if low.contains("listening on")
                                || low.contains("uvicorn running on")
                                || low.contains("serving on")
                                || low.contains(&port_str)
                            {
                                let mut changed = false;
                                {
                                    let mut g = mgr.inner.lock().await;
                                    if g.state == "starting" {
                                        g.state = "running".to_string();
                                        changed = true;
                                    }
                                }
                                if changed {
                                    mgr.emit_status(&app).await;
                                }
                            }
                        }
                        Err(_) => break,
                    }
                }
            }
        });
    }

    pub async fn start(
        &self,
        app: AppHandle,
        basalt_dir: String,
        host: String,
        port: u16,
        open_webui: bool,
    ) -> Result<String, String> {
        {
            let g = self.inner.lock().await;
            if g.state == "running" || g.state == "starting" {
                return Err("引擎已经在运行中".to_string());
            }
        }

        let root = Path::new(&basalt_dir);
        let exe = root.join("bin").join("basalt.exe");
        let cfg_file = root.join("basalt_config.json");
        if !exe.is_file() {
            return Err(format!("未找到引擎可执行文件: {}", exe.display()));
        }
        if !cfg_file.is_file() {
            return Err(format!("未找到配置文件: {}", cfg_file.display()));
        }

        let display_host = if host.trim().is_empty() || host.trim() == "0.0.0.0" {
            "127.0.0.1".to_string()
        } else {
            host.trim().to_string()
        };
        let url = format!("http://{}:{}", display_host, port);

        let mut args: Vec<String> = vec![
            "serve".to_string(),
            "--config".to_string(),
            "basalt_config.json".to_string(),
        ];
        let key_file = root.join("engine_api_key.txt");
        if key_file.is_file() {
            args.push("--api-key-file".to_string());
            args.push(key_file.to_string_lossy().to_string());
        }
        if open_webui {
            args.push("--open".to_string());
        }

        let mut cmd = TokioCommand::new(&exe);
        cmd.args(&args)
            .current_dir(root)
            .stdout(Stdio::from(Self::create_log_file(&root.join("engine.log"))?))
            .stderr(Stdio::from(Self::create_log_file(&root.join("engine.err.log"))?))
            .stdin(Stdio::null())
            .env("PYTHONUTF8", "1")
            .env("PYTHONIOENCODING", "utf-8")
            .creation_flags(CREATE_NO_WINDOW);

        let old_path = std::env::var("PATH").unwrap_or_default();
        let new_path = format!("{};{}", root.join("bin").display(), old_path);
        cmd.env("PATH", new_path);

        let mut child = cmd.spawn().map_err(|e| format!("启动进程失败: {}", e))?;
        let pid = child.id();

        {
            let mut g = self.inner.lock().await;
            g.state = "starting".to_string();
            g.pid = pid;
            g.port = port;
            g.url = url.clone();
            g.started_at = Some(Instant::now());
        }
        self.emit_status(&app).await;
        let _ = app.emit(
            "engine-log",
            format!("[Launcher] 启动命令: {} {}", exe.display(), args.join(" ")),
        );
        let _ = app.emit("engine-log", format!("[Launcher] 工作目录: {}", root.display()));

        Self::spawn_log_tail(root.join("engine.log"), app.clone(), self.clone(), format!(":{}", port));
        Self::spawn_log_tail(
            root.join("engine.err.log"),
            app.clone(),
            self.clone(),
            format!(":{}", port),
        );

        // Health probe + uptime ticker
        let mgr_tick = self.clone();
        let app_tick = app.clone();
        let health_url = format!("{}/health", url);
        tokio::spawn(async move {
            let client = reqwest::Client::builder()
                .timeout(Duration::from_millis(500))
                .no_proxy()
                .build()
                .ok();
            loop {
                tokio::time::sleep(Duration::from_secs(1)).await;
                let (st, cur_pid) = {
                    let g = mgr_tick.inner.lock().await;
                    (g.state.clone(), g.pid)
                };
                if st == "stopped" || cur_pid != pid {
                    break;
                }
                if st == "starting" {
                    if let Some(c) = &client {
                        if let Ok(resp) = c.get(&health_url).send().await {
                            if resp.status().is_success() {
                                let mut g = mgr_tick.inner.lock().await;
                                if g.pid == pid && g.state == "starting" {
                                    g.state = "running".to_string();
                                }
                            }
                        }
                    }
                }
                mgr_tick.emit_status(&app_tick).await;
            }
        });

        // Wait for process exit
        let mgr_wait = self.clone();
        let app_wait = app.clone();
        tokio::spawn(async move {
            let code = child
                .wait()
                .await
                .ok()
                .and_then(|s| s.code())
                .unwrap_or(-1);
            {
                let mut g = mgr_wait.inner.lock().await;
                if g.pid == pid {
                    g.state = "stopped".to_string();
                    g.pid = None;
                    g.started_at = None;
                }
            }
            let _ = app_wait.emit(
                "engine-log",
                format!("[Launcher] Basalt-Ada 进程已退出 (code={})", code),
            );
            mgr_wait.emit_status(&app_wait).await;
        });

        Ok(url)
    }

    pub async fn stop(&self, app: &AppHandle) {
        let (pid_opt, port) = {
            let mut g = self.inner.lock().await;
            g.state = "stopping".to_string();
            (g.pid, g.port)
        };
        self.emit_status(app).await;
        if let Some(pid) = pid_opt {
            let _ = app.emit(
                "engine-log",
                format!("[Launcher] 正在停止进程树 (PID={})...", pid),
            );
            kill_tree(pid);
        }
        let orphan = tokio::task::spawn_blocking(move || cleanup_port_service(port))
            .await
            .ok()
            .flatten();
        if let Some(root) = orphan {
            let _ = app.emit(
                "engine-log",
                format!("[Launcher] 已清理端口 {} 上遗留的 Basalt 服务 (PID={})", port, root),
            );
        }
        {
            let mut g = self.inner.lock().await;
            g.state = "stopped".to_string();
            g.pid = None;
            g.started_at = None;
        }
        self.emit_status(app).await;
    }

    pub fn stop_blocking(&self) {
        let (pid_opt, port) = if let Ok(g) = self.inner.try_lock() {
            (g.pid, g.port)
        } else {
            return;
        };
        if let Some(pid) = pid_opt {
            kill_tree(pid);
        }
        cleanup_port_service(port);
    }

    /// On launcher startup, detect a Basalt service that is still running on
    /// the configured port (left over from a previous launcher session) and
    /// adopt it so the UI shows "running" and "exit" can stop it.
    pub async fn adopt_existing(&self, port: u16) {
        let (state, pid) = {
            let g = self.inner.lock().await;
            (g.state.clone(), g.pid)
        };
        if pid.is_some() || state != "stopped" {
            return;
        }
        let found = tokio::task::spawn_blocking(move || {
            let lpid = pid_listening_on(port)?;
            service_root_pid(lpid)
        })
        .await
        .ok()
        .flatten();
        if let Some(root) = found {
            let mut g = self.inner.lock().await;
            if g.pid.is_none() && g.state == "stopped" {
                g.state = "running".to_string();
                g.pid = Some(root);
                g.port = port;
                g.started_at = Some(Instant::now());
            }
        }
    }

    pub async fn trim_memory(&self, basalt_dir: &str) -> Result<String, String> {
        let (state, url) = {
            let g = self.inner.lock().await;
            (g.state.clone(), g.url.clone())
        };
        if state != "running" {
            return Err("服务未处于运行状态".to_string());
        }
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(4))
            .no_proxy()
            .build()
            .map_err(|e| e.to_string())?;
        let mut req = client
            .post(format!("{}/v1/trim", url))
            .header("Content-Type", "application/json");
        if let Some(k) = sidecar_api_key(basalt_dir) {
            req = req.header("Authorization", format!("Bearer {}", k));
        }
        let resp = req.body("{}").send()
            .await
            .map_err(|e| format!("调用 /v1/trim 失败: {}", e))?;
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        Ok(format!("内存回收已触发 ({}) {}", status.as_u16(), body.trim()))
    }

    pub async fn clear_kv_cache(&self, basalt_dir: &str) -> Result<String, String> {
        let (state, url) = {
            let g = self.inner.lock().await;
            (g.state.clone(), g.url.clone())
        };
        if state != "running" {
            return Err("服务未处于运行状态".to_string());
        }
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(4))
            .no_proxy()
            .build()
            .map_err(|e| e.to_string())?;
        let mut req = client
            .post(format!("{}/v1/cache/clear", url))
            .header("Content-Type", "application/json");
        if let Some(k) = sidecar_api_key(basalt_dir) {
            req = req.header("Authorization", format!("Bearer {}", k));
        }
        let resp = req.body("{}").send()
            .await
            .map_err(|e| format!("调用 /v1/cache/clear 失败: {}", e))?;
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        Ok(format!("对话缓存已清空 ({}) {}", status.as_u16(), body.trim()))
    }
}
