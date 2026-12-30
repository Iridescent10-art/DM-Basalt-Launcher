use serde::Serialize;
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command as TokioCommand;
use tokio::sync::Mutex;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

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

        let mut args = vec!["serve", "--config", "basalt_config.json"];
        if open_webui {
            args.push("--open");
        }

        let mut cmd = TokioCommand::new(&exe);
        cmd.args(&args)
            .current_dir(root)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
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
            g.url = url.clone();
            g.started_at = Some(Instant::now());
        }
        self.emit_status(&app).await;
        let _ = app.emit(
            "engine-log",
            format!("[Launcher] 启动命令: {} {}", exe.display(), args.join(" ")),
        );
        let _ = app.emit("engine-log", format!("[Launcher] 工作目录: {}", root.display()));

        let stdout = child.stdout.take();
        let stderr = child.stderr.take();

        let mgr_out = self.clone();
        let app_out = app.clone();
        let port_str = format!(":{}", port);
        if let Some(out) = stdout {
            tokio::spawn(async move {
                let mut reader = BufReader::new(out).lines();
                while let Ok(Some(line)) = reader.next_line().await {
                    let low = line.to_lowercase();
                    let _ = app_out.emit("engine-log", &line);
                    if low.contains("listening on")
                        || low.contains("uvicorn running on")
                        || low.contains("serving on")
                        || low.contains(&port_str)
                    {
                        let mut changed = false;
                        {
                            let mut g = mgr_out.inner.lock().await;
                            if g.state == "starting" {
                                g.state = "running".to_string();
                                changed = true;
                            }
                        }
                        if changed {
                            mgr_out.emit_status(&app_out).await;
                        }
                    }
                }
            });
        }

        let mgr_err = self.clone();
        let app_err = app.clone();
        let port_str2 = format!(":{}", port);
        if let Some(err) = stderr {
            tokio::spawn(async move {
                let mut reader = BufReader::new(err).lines();
                while let Ok(Some(line)) = reader.next_line().await {
                    let low = line.to_lowercase();
                    let _ = app_err.emit("engine-log", &line);
                    if low.contains("listening on")
                        || low.contains("uvicorn running on")
                        || low.contains("serving on")
                        || low.contains(&port_str2)
                    {
                        let mut changed = false;
                        {
                            let mut g = mgr_err.inner.lock().await;
                            if g.state == "starting" {
                                g.state = "running".to_string();
                                changed = true;
                            }
                        }
                        if changed {
                            mgr_err.emit_status(&app_err).await;
                        }
                    }
                }
            });
        }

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
        let pid_opt = {
            let mut g = self.inner.lock().await;
            if g.pid.is_none() {
                g.state = "stopped".to_string();
                return;
            }
            g.state = "stopping".to_string();
            g.pid
        };
        self.emit_status(app).await;
        if let Some(pid) = pid_opt {
            let _ = app.emit(
                "engine-log",
                format!("[Launcher] 正在停止进程树 (PID={})...", pid),
            );
            let _ = std::process::Command::new("taskkill")
                .args(["/F", "/T", "/PID", &pid.to_string()])
                .creation_flags(CREATE_NO_WINDOW)
                .output();
        }
    }

    pub fn stop_blocking(&self) {
        if let Ok(g) = self.inner.try_lock() {
            if let Some(pid) = g.pid {
                let _ = std::process::Command::new("taskkill")
                    .args(["/F", "/T", "/PID", &pid.to_string()])
                    .creation_flags(CREATE_NO_WINDOW)
                    .output();
            }
        }
    }

    pub async fn trim_memory(&self) -> Result<String, String> {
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
        let resp = client
            .post(format!("{}/v1/trim", url))
            .header("Content-Type", "application/json")
            .body("{}")
            .send()
            .await
            .map_err(|e| format!("调用 /v1/trim 失败: {}", e))?;
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        Ok(format!("内存回收已触发 ({}) {}", status.as_u16(), body.trim()))
    }

    pub async fn clear_kv_cache(&self) -> Result<String, String> {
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
        let resp = client
            .post(format!("{}/v1/cache/clear", url))
            .header("Content-Type", "application/json")
            .body("{}")
            .send()
            .await
            .map_err(|e| format!("调用 /v1/cache/clear 失败: {}", e))?;
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        Ok(format!("对话缓存已清空 ({}) {}", status.as_u16(), body.trim()))
    }
}
