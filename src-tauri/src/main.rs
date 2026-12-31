#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod agent_probe;
mod client_sync;
mod config;
mod deployer;
mod downloader;
mod engine;
mod lan_firewall;
mod monitor;
mod selfupdate;
mod updater;

use agent_probe::{probe_protocols, test_model_chat, ModelTestResult, ProtocolProbeResult};
use config::{
    check_basalt_environment, detect_lan_ipv4, detect_windows_proxy, effective_models_dir,
    hf_endpoint, scan_basalt_models, BasaltServeConfig, CustomPreset, EnvHealth,
    LauncherSettings, ModelEntryInfo,
};
use deployer::{
    deploy_base as run_deploy_base, update_base_in_place as run_update_base_in_place, DeployReport,
};
use downloader::{fetch_hf_repo_files, start_xet_download, DownloadManager, RemoteBasaltFile};
use engine::{EngineManager, EngineStatusPayload};
use monitor::collect_snapshot;
use serde::Serialize;
use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tauri::{AppHandle, Emitter, Manager, PhysicalPosition, State, WindowEvent};
use tauri::menu::{Menu, MenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tokio::sync::Mutex;
use updater::{
    check_branch_update, list_branches, list_branch_releases, mirror_nodes, test_mirrors,
    BranchMeta, MirrorNode, MirrorTestResult, ReleaseInfo, ReleaseVersionInfo,
};

/// Set while the launcher is exiting for a self-update: keep the model service running.
static UPDATING: AtomicBool = AtomicBool::new(false);

/// Tray click debouncing: distinguishes single click (floating window) from double click (main window).
static TRAY_CLICK_SEQ: AtomicU32 = AtomicU32::new(0);
static TRAY_CLICK_COUNT: AtomicU32 = AtomicU32::new(0);

/// Win32 layered-alpha helpers for fading the tray popup as a whole window.
/// WebView2 keeps producing offscreen frames while the window is hidden, so
/// CSS animations finish before the window is ever presented; an OS-level
/// alpha ramp is the only timing we can fully trust.
#[cfg(windows)]
mod win_fade {
    #[link(name = "user32")]
    extern "system" {
        fn GetWindowLongPtrW(hwnd: isize, index: i32) -> isize;
        fn SetWindowLongPtrW(hwnd: isize, index: i32, new_long: isize) -> isize;
        fn GetLayeredWindowAttributes(
            hwnd: isize,
            cr_key: *mut u32,
            alpha: *mut u8,
            flags: *mut u32,
        ) -> i32;
        fn SetLayeredWindowAttributes(hwnd: isize, cr_key: u32, alpha: u8, dw_flags: u32) -> i32;
    }
    const GWL_EXSTYLE: i32 = -20;
    const WS_EX_LAYERED: isize = 0x0008_0000;
    const LWA_ALPHA: u32 = 0x2;

    /// Mark the window layered; initialize alpha only when the bit is newly added,
    /// so repeated calls never clobber the current fade state.
    pub fn ensure_layered(hwnd: isize) {
        unsafe {
            let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
            if ex & WS_EX_LAYERED == 0 {
                SetWindowLongPtrW(hwnd, GWL_EXSTYLE, ex | WS_EX_LAYERED);
                SetLayeredWindowAttributes(hwnd, 0, 255, LWA_ALPHA);
            }
        }
    }

    pub fn get_alpha(hwnd: isize) -> u8 {
        let mut alpha = 255u8;
        unsafe {
            if GetLayeredWindowAttributes(hwnd, std::ptr::null_mut(), &mut alpha, std::ptr::null_mut()) == 0 {
                return 255;
            }
        }
        alpha
    }

    pub fn set_alpha(hwnd: isize, alpha: u8) {
        unsafe {
            SetLayeredWindowAttributes(hwnd, 0, alpha, LWA_ALPHA);
        }
    }
}

/// Bumped on every popup fade so a stale ramp stops mid-flight (rapid toggling).
static POPUP_FADE_GEN: AtomicU32 = AtomicU32::new(0);

fn show_main_window(app: &AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.unminimize();
        let _ = w.show();
        let _ = w.set_focus();
    }
}

/// Popup slide distance (px) used by the open/close flyout animation.
const POPUP_SLIDE_OFFSET: i32 = 32;

/// Animate the popup between flyout states: window position (offset from the
/// bottom-right target, ease-out) plus layered alpha, over `total_ms`.
/// Position moves are applied by DWM reliably even for WebView2 windows,
/// whose content ignores the parent's LWA_ALPHA. A newer fade (gen mismatch)
/// aborts an in-flight one so rapid toggling never fights.
#[cfg(windows)]
fn animate_popup(
    app: &AppHandle,
    from_off: i32,
    to_off: i32,
    from_alpha: u8,
    to_alpha: u8,
    total_ms: u64,
    gen: u32,
) {
    let app2 = app.clone();
    tauri::async_runtime::spawn(async move {
        let Some(w) = app2.get_webview_window("popup") else {
            return;
        };
        let Ok(hwnd) = w.hwnd() else {
            return;
        };
        let hwnd = hwnd.0 as isize;
        let Some((tx, ty)) = popup_target_pos(&app2) else {
            return;
        };
        let steps: i32 = 10;
        for i in 1..=steps {
            if POPUP_FADE_GEN.load(Ordering::Relaxed) != gen {
                return;
            }
            let f = i as f32 / steps as f32;
            let eased = 1.0 - (1.0 - f) * (1.0 - f);
            let off = from_off as f32 + (to_off - from_off) as f32 * eased;
            let alpha =
                (from_alpha as f32 + (to_alpha as f32 - from_alpha as f32) * eased).clamp(0.0, 255.0) as u8;
            let _ = w.set_position(PhysicalPosition::new(tx, ty + off.round() as i32));
            win_fade::set_alpha(hwnd, alpha);
            tokio::time::sleep(Duration::from_millis(total_ms / steps as u64)).await;
        }
        if POPUP_FADE_GEN.load(Ordering::Relaxed) == gen {
            let _ = w.set_position(PhysicalPosition::new(tx, ty + to_off));
            win_fade::set_alpha(hwnd, to_alpha);
        }
    });
}

fn hide_popup(app: &AppHandle) {
    // OS-level slide-down + fade-out, then hide the window.
    let gen = POPUP_FADE_GEN.fetch_add(1, Ordering::Relaxed) + 1;
    if let Some(w) = app.get_webview_window("popup") {
        let _ = w.emit("popup-hide-start", ());
    }
    #[cfg(windows)]
    {
        // Read the current alpha while the window is still visible.
        let from = app
            .get_webview_window("popup")
            .and_then(|w| w.hwnd().ok())
            .map(|h| win_fade::get_alpha(h.0 as isize))
            .unwrap_or(255);
        animate_popup(app, 0, POPUP_SLIDE_OFFSET, from, 0, 120, gen);
    }
    let app2 = app.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(Duration::from_millis(145)).await;
        if POPUP_FADE_GEN.load(Ordering::Relaxed) != gen {
            return;
        }
        if let Some(w) = app2.get_webview_window("popup") {
            // Keep alpha at 0 while hidden: the next open ramps up from 0
            // explicitly; a stale 255 would make the first presented frame pop in.
            let _ = w.hide();
        }
    });
}

/// Bottom-right target position for the popup (just above the taskbar).
fn popup_target_pos(app: &AppHandle) -> Option<(i32, i32)> {
    let w = app.get_webview_window("popup")?;
    let mon = w.primary_monitor().ok()??;
    let win = w.outer_size().ok()?;
    if win.width == 0 || win.height == 0 {
        return None;
    }
    let pos = *mon.position();
    let size = *mon.size();
    let x = pos.x + size.width as i32 - win.width as i32 - 16;
    let y = pos.y + size.height as i32 - win.height as i32 - 60;
    Some((x, y))
}

fn toggle_popup(app: &AppHandle) {
    let Some(w) = app.get_webview_window("popup") else {
        return;
    };
    if w.is_visible().unwrap_or(false) {
        hide_popup(app);
    } else {
        let Some((tx, ty)) = popup_target_pos(app) else {
            return;
        };
        let gen = POPUP_FADE_GEN.fetch_add(1, Ordering::Relaxed) + 1;
        // Start below the target so the slide-up is visible from frame one.
        let _ = w.set_position(PhysicalPosition::new(tx, ty + POPUP_SLIDE_OFFSET));
        #[cfg(windows)]
        if let Ok(hwnd) = w.hwnd() {
            // Config windows are created asynchronously: the HWND may not exist
            // during setup, so ensure the window is layered right before showing.
            win_fade::ensure_layered(hwnd.0 as isize);
            win_fade::set_alpha(hwnd.0 as isize, 0);
        }
        let _ = w.show();
        let _ = w.set_focus();
        #[cfg(windows)]
        animate_popup(app, POPUP_SLIDE_OFFSET, 0, 0, 255, 170, gen);
        let _ = w.emit("popup-shown", ());
    }
}

struct AppState {
    settings: Arc<Mutex<LauncherSettings>>,
    engine: EngineManager,
    downloader: DownloadManager,
}

#[derive(Serialize)]
struct InitBundle {
    settings: LauncherSettings,
    serve_cfg: BasaltServeConfig,
    models: Vec<ModelEntryInfo>,
    health: EnvHealth,
    system_proxy: String,
    lan_ip: String,
    branches: Vec<BranchMeta>,
    engine_status: EngineStatusPayload,
}

#[tauri::command]
async fn get_init_bundle(state: State<'_, AppState>) -> Result<InitBundle, String> {
    let settings = state.settings.lock().await.clone();
    let serve_cfg = BasaltServeConfig::load_from_dir(&settings.basalt_dir, &settings.models_dir);
    let models = scan_basalt_models(&settings.basalt_dir, &settings.models_dir);
    let health = check_basalt_environment(&settings.basalt_dir);
    state.engine.adopt_existing(serve_cfg.port).await;
    let engine_status = state.engine.status().await;
    Ok(InitBundle {
        settings,
        serve_cfg,
        models,
        health,
        system_proxy: detect_windows_proxy(),
        lan_ip: detect_lan_ipv4(),
        branches: list_branches(),
        engine_status,
    })
}

#[tauri::command]
async fn save_launcher_settings(
    app: AppHandle,
    state: State<'_, AppState>,
    new_settings: LauncherSettings,
) -> Result<EnvHealth, String> {
    new_settings.save()?;
    let mica = new_settings.mica_enabled;
    let theme = new_settings.theme_mode.clone();
    let health = check_basalt_environment(&new_settings.basalt_dir);
    let sync_basalt_dir = new_settings.basalt_dir.clone();
    let sync_models_dir = new_settings.models_dir.clone();
    let sync_provider_id = new_settings.provider_id.clone();
    let sync_codex_effort = new_settings.codex_reasoning_effort.clone();
    {
        let mut g = state.settings.lock().await;
        *g = new_settings;
    }
    if let Some(win) = app.get_webview_window("main") {
        let dark_opt = match theme.as_str() {
            "dark" => Some(true),
            "light" => Some(false),
            _ => None,
        };
        if mica {
            let _ = window_vibrancy::apply_mica(&win, dark_opt);
        } else {
            let _ = window_vibrancy::clear_mica(&win);
        }
    }
    {
        let serve = BasaltServeConfig::load_from_dir(&sync_basalt_dir, &sync_models_dir);
        let caps = client_sync::ClientCapabilities {
            vision_enabled: serve.vision_enabled(),
            reasoning_levels: client_sync::model_reasoning_levels(),
            default_effort: client_sync::resolve_default_effort(
                &sync_codex_effort,
                &serve.reasoning_effort,
            ),
            model_alias: serve.alias.clone(),
            provider_id: sync_provider_id,
        };
        let _ = client_sync::sync_all(&caps);
    }
    Ok(health)
}

#[tauri::command]
async fn save_custom_preset(
    state: State<'_, AppState>,
    preset: CustomPreset,
) -> Result<Vec<CustomPreset>, String> {
    let mut g = state.settings.lock().await;
    if let Some(existing) = g.custom_presets.iter_mut().find(|p| p.id == preset.id) {
        *existing = preset;
    } else {
        g.custom_presets.push(preset);
    }
    g.save()?;
    Ok(g.custom_presets.clone())
}

#[tauri::command]
async fn delete_custom_preset(
    state: State<'_, AppState>,
    id: String,
) -> Result<Vec<CustomPreset>, String> {
    let mut g = state.settings.lock().await;
    g.custom_presets.retain(|p| p.id != id);
    g.save()?;
    Ok(g.custom_presets.clone())
}

#[tauri::command]
async fn refresh_models(state: State<'_, AppState>) -> Result<Vec<ModelEntryInfo>, String> {
    let (dir, mdir) = {
        let g = state.settings.lock().await;
        (g.basalt_dir.clone(), g.models_dir.clone())
    };
    Ok(scan_basalt_models(&dir, &mdir))
}

#[tauri::command]
async fn load_serve_config(state: State<'_, AppState>) -> Result<BasaltServeConfig, String> {
    let (dir, mdir) = {
        let g = state.settings.lock().await;
        (g.basalt_dir.clone(), g.models_dir.clone())
    };
    Ok(BasaltServeConfig::load_from_dir(&dir, &mdir))
}

#[tauri::command]
async fn save_serve_config(
    state: State<'_, AppState>,
    cfg: BasaltServeConfig,
) -> Result<String, String> {
    let (dir, provider_id, codex_effort) = {
        let g = state.settings.lock().await;
        (
            g.basalt_dir.clone(),
            g.provider_id.clone(),
            g.codex_reasoning_effort.clone(),
        )
    };
    let mut msg = cfg.save_to_dir(&dir)?;
    let home = std::env::var("USERPROFILE").unwrap_or_default();
    if let Some(m) = client_sync::sync_magpie_provider_key(&home, cfg.port, &cfg.api_key) {
        msg.push('\n');
        msg.push_str(&m);
    }
    let caps = client_sync::ClientCapabilities {
        vision_enabled: cfg.vision_enabled(),
        reasoning_levels: client_sync::model_reasoning_levels(),
        default_effort: client_sync::resolve_default_effort(
            &codex_effort,
            &cfg.reasoning_effort,
        ),
        model_alias: cfg.alias.clone(),
        provider_id,
    };
    let log = client_sync::sync_all(&caps);
    if !log.is_empty() {
        msg.push('\n');
        msg.push_str(&log.join("\n"));
    }
    if lan_firewall::is_lan_host(&cfg.host) && lan_firewall::ensure_lan_firewall(cfg.port) {
        msg.push('\n');
        msg.push_str("已修复局域网防火墙（放行服务端口的入站）");
    }
    Ok(msg)
}

#[tauri::command]
async fn export_serve_config(path: String, cfg: BasaltServeConfig) -> Result<(), String> {
    let text = serde_json::to_string_pretty(&cfg.to_basalt_json()).map_err(|e| e.to_string())?;
    fs::write(&path, format!("{}\n", text)).map_err(|e| format!("导出配置失败: {}", e))
}

#[tauri::command]
async fn import_serve_config(
    state: State<'_, AppState>,
    path: String,
) -> Result<BasaltServeConfig, String> {
    let text = fs::read_to_string(&path).map_err(|e| format!("读取配置失败: {}", e))?;
    let mut val: serde_json::Value =
        serde_json::from_str(&text).map_err(|e| format!("JSON 格式无效: {}", e))?;
    if !val.get("models").map(|v| v.is_array()).unwrap_or(false) {
        return Err("不是有效的 basalt_config.json（缺少 models 数组）".to_string());
    }
    let (dir, mdir) = {
        let g = state.settings.lock().await;
        (g.basalt_dir.clone(), g.models_dir.clone())
    };
    let mut imported_key = String::new();
    if let Some(srv) = val.get_mut("server").and_then(|v| v.as_object_mut()) {
        if let Some(k) = srv.remove("api-key") {
            if let Some(s) = k.as_str() {
                imported_key = s.trim().to_string();
            }
        }
    }
    let dest = Path::new(&dir).join("basalt_config.json");
    let out = serde_json::to_string_pretty(&val).map_err(|e| e.to_string())?;
    fs::write(&dest, format!("{}\n", out)).map_err(|e| format!("写入配置失败: {}", e))?;
    if !imported_key.is_empty() {
        let _ = fs::write(
            Path::new(&dir).join("engine_api_key.txt"),
            format!("{}\n", imported_key),
        );
    }
    Ok(BasaltServeConfig::load_from_dir(&dir, &mdir))
}

#[tauri::command]
async fn start_engine(
    app: AppHandle,
    state: State<'_, AppState>,
    cfg: BasaltServeConfig,
) -> Result<String, String> {
    let settings = state.settings.lock().await.clone();
    cfg.save_to_dir(&settings.basalt_dir)?;
    let home = std::env::var("USERPROFILE").unwrap_or_default();
    let _ = client_sync::sync_magpie_provider_key(&home, cfg.port, &cfg.api_key);
    let model_path = Path::new(&settings.basalt_dir).join(&cfg.model);
    if !model_path.is_file() {
        return Err(format!("模型文件不存在: {}", model_path.display()));
    }
    state
        .engine
        .start(
            app,
            settings.basalt_dir,
            cfg.host,
            cfg.port,
            settings.auto_open_webui,
        )
        .await
}

#[tauri::command]
async fn stop_engine(app: AppHandle, state: State<'_, AppState>) -> Result<(), String> {
    state.engine.stop(&app).await;
    Ok(())
}

#[tauri::command]
async fn trim_engine_memory(state: State<'_, AppState>) -> Result<String, String> {
    let dir = { state.settings.lock().await.basalt_dir.clone() };
    state.engine.trim_memory(&dir).await
}

#[tauri::command]
async fn clear_engine_cache(state: State<'_, AppState>) -> Result<String, String> {
    let dir = { state.settings.lock().await.basalt_dir.clone() };
    state.engine.clear_kv_cache(&dir).await
}

#[tauri::command]
async fn probe_agent_protocols(
    base_url: String,
    api_key: String,
    preferred_model: String,
) -> Result<ProtocolProbeResult, String> {
    probe_protocols(base_url, api_key, preferred_model).await
}

#[tauri::command]
async fn test_agent_model(
    base_url: String,
    api_key: String,
    model_id: String,
    prompt: String,
) -> Result<ModelTestResult, String> {
    Ok(test_model_chat(base_url, api_key, model_id, prompt).await)
}

#[tauri::command]
async fn open_external(target: String) -> Result<(), String> {
    open::that(&target).map_err(|e| format!("无法打开 {}: {}", target, e))
}

#[tauri::command]
async fn open_models_folder(state: State<'_, AppState>) -> Result<(), String> {
    let (dir, mdir) = {
        let g = state.settings.lock().await;
        (g.basalt_dir.clone(), g.models_dir.clone())
    };
    let p = effective_models_dir(&dir, &mdir);
    if !p.is_dir() {
        return Err(format!("目录不存在: {}", p.display()));
    }
    open::that(&p).map_err(|e| format!("打开目录失败: {}", e))
}

#[tauri::command]
async fn list_hf_files(
    state: State<'_, AppState>,
    repo_id: String,
) -> Result<Vec<RemoteBasaltFile>, String> {
    let settings = state.settings.lock().await.clone();
    let proxy = settings.effective_proxy();
    let mdir = effective_models_dir(&settings.basalt_dir, &settings.models_dir);
    fetch_hf_repo_files(
        repo_id,
        mdir.to_string_lossy().to_string(),
        proxy,
        hf_endpoint(&settings.hf_mirror),
    )
    .await
}

#[tauri::command]
async fn start_model_download(
    app: AppHandle,
    state: State<'_, AppState>,
    repo_id: String,
    filenames: Vec<String>,
    sizes: Vec<u64>,
) -> Result<(), String> {
    let settings = state.settings.lock().await.clone();
    let mdir = effective_models_dir(&settings.basalt_dir, &settings.models_dir);
    start_xet_download(
        app,
        state.downloader.clone(),
        repo_id,
        filenames,
        sizes,
        mdir.to_string_lossy().to_string(),
        settings.effective_proxy(),
        settings.hf_xet_concurrency,
        settings.hf_xet_cache_gb,
        hf_endpoint(&settings.hf_mirror),
    )
    .await
}

#[tauri::command]
async fn cancel_model_download(state: State<'_, AppState>) -> Result<(), String> {
    state.downloader.cancel().await;
    Ok(())
}

/// 删除某个 .basalt 的残留断点数据；先停掉可能占用句柄的下载进程
/// （当前任务 pid + 启动时落盘的 pid，覆盖跨重启的孤儿进程），删除失败会报错而非静默。
#[tauri::command]
async fn delete_partial_download(
    state: State<'_, AppState>,
    filename: String,
) -> Result<u64, String> {
    let settings = state.settings.lock().await.clone();
    let mdir = effective_models_dir(&settings.basalt_dir, &settings.models_dir);
    let mut pids: Vec<u32> = Vec::new();
    if let Some(p) = { *state.downloader.active_pid.lock().await } {
        pids.push(p);
    }
    if let Some(p) = downloader::read_dl_pid(&mdir) {
        if !pids.contains(&p) {
            pids.push(p);
        }
    }
    for p in &pids {
        downloader::taskkill_download_proc(*p);
    }
    if !pids.is_empty() {
        tokio::time::sleep(Duration::from_millis(800)).await;
    }
    let mdir2 = mdir.clone();
    let fname = filename.clone();
    let (mut freed, mut failed) = tokio::task::spawn_blocking(move || {
        downloader::delete_partial_file(&mdir2, &fname)
    })
    .await
    .map_err(|e| format!("删除断点任务失败: {}", e))??;
    if failed.iter().any(|n| n.ends_with(".incomplete")) {
        tokio::time::sleep(Duration::from_millis(600)).await;
        let mdir3 = mdir;
        let fname2 = filename;
        let (f2, failed2) = tokio::task::spawn_blocking(move || {
            downloader::delete_partial_file(&mdir3, &fname2)
        })
        .await
        .map_err(|e| format!("删除断点任务失败: {}", e))??;
        freed += f2;
        failed = failed2;
    }
    let blocked = failed
        .iter()
        .filter(|n| n.ends_with(".incomplete"))
        .count();
    if blocked > 0 {
        return Err(format!(
            "断点文件仍被下载进程占用，删除失败（{} 个 incomplete）",
            blocked
        ));
    }
    Ok(freed)
}

#[tauri::command]
async fn check_update(
    state: State<'_, AppState>,
    branch: String,
) -> Result<ReleaseInfo, String> {
    let proxy = state.settings.lock().await.effective_proxy();
    check_branch_update(branch, proxy).await
}

#[tauri::command]
fn list_gh_mirrors() -> Vec<MirrorNode> {
    mirror_nodes()
}

#[tauri::command]
async fn test_gh_mirrors(state: State<'_, AppState>) -> Result<Vec<MirrorTestResult>, String> {
    let proxy = state.settings.lock().await.effective_proxy();
    Ok(test_mirrors(&proxy).await)
}

#[tauri::command]
fn get_app_version(app: AppHandle) -> String {
    app.package_info().version.to_string()
}

#[tauri::command]
async fn check_launcher_update(
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<selfupdate::LauncherUpdateInfo, String> {
    let proxy = state.settings.lock().await.effective_proxy();
    let current = app.package_info().version.to_string();
    selfupdate::check_launcher_update(&proxy, &current).await
}

#[tauri::command]
async fn install_launcher_update(
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<String, String> {
    let (proxy, node) = {
        let g = state.settings.lock().await;
        (g.effective_proxy(), g.gh_mirror_node.clone())
    };
    let current = app.package_info().version.to_string();
    let outcome = selfupdate::install_launcher_update(&proxy, &node, &current, &app).await?;
    // Only exit (so the helper script can swap the exe) when a restart was really scheduled;
    // a "no update available" result must keep the app running.
    if outcome.restart_scheduled {
        UPDATING.store(true, Ordering::Relaxed);
        // Let the command response reach the UI, then exit so the helper script can replace the exe.
        let app2 = app.clone();
        tauri::async_runtime::spawn(async move {
            tokio::time::sleep(Duration::from_millis(900)).await;
            app2.exit(0);
        });
    }
    Ok(outcome.message)
}

#[tauri::command]
async fn list_base_releases(
    state: State<'_, AppState>,
    branch: String,
) -> Result<Vec<ReleaseVersionInfo>, String> {
    let proxy = state.settings.lock().await.effective_proxy();
    list_branch_releases(&branch, &proxy).await
}

#[tauri::command]
async fn deploy_base(
    app: AppHandle,
    state: State<'_, AppState>,
    branch: String,
    custom_root: String,
    tag: String,
) -> Result<DeployReport, String> {
    let root_arg = custom_root.trim().to_string();
    let (proxy, current, mirror_node) = {
        let mut g = state.settings.lock().await;
        let proxy = g.effective_proxy();
        let current = g.basalt_dir.clone();
        let mirror_node = g.gh_mirror_node.clone();
        g.deploy_root = root_arg.clone();
        let _ = g.save();
        (proxy, current, mirror_node)
    };
    let report = run_deploy_base(
        app.clone(),
        state.downloader.clone(),
        state.engine.clone(),
        current,
        branch,
        proxy,
        root_arg,
        tag,
        mirror_node,
    )
    .await
    .map_err(|e| {
        if e == deployer::CANCELLED {
            "部署已取消（已清理未完成的下载）".to_string()
        } else {
            e
        }
    })?;
    {
        let mut g = state.settings.lock().await;
        g.basalt_dir = report.basalt_dir.clone();
        g.save()?;
    }
    Ok(report)
}

#[tauri::command]
async fn update_base_in_place(
    app: AppHandle,
    state: State<'_, AppState>,
    branch: String,
) -> Result<deployer::UpdateBaseReport, String> {
    let (proxy, current, mirror_node, host, port, auto_open) = {
        let g = state.settings.lock().await;
        let cfg = BasaltServeConfig::load_from_dir(&g.basalt_dir, &g.models_dir);
        (
            g.effective_proxy(),
            g.basalt_dir.clone(),
            g.gh_mirror_node.clone(),
            cfg.host,
            cfg.port,
            g.auto_open_webui,
        )
    };
    run_update_base_in_place(
        app,
        state.downloader.clone(),
        state.engine.clone(),
        current,
        branch,
        proxy,
        mirror_node,
        host,
        port,
        auto_open,
        String::new(),
        true,
    )
    .await
}

#[tauri::command]
async fn update_engine_base(
    app: AppHandle,
    state: State<'_, AppState>,
    path: String,
    branch: String,
    tag: Option<String>,
) -> Result<deployer::UpdateBaseReport, String> {
    let target = path.trim().to_string();
    if target.is_empty() {
        return Err("未指定要更新的底座目录".to_string());
    }
    let (proxy, current, mirror_node, host, port, auto_open) = {
        let g = state.settings.lock().await;
        let cfg = BasaltServeConfig::load_from_dir(&g.basalt_dir, &g.models_dir);
        (
            g.effective_proxy(),
            g.basalt_dir.clone(),
            g.gh_mirror_node.clone(),
            cfg.host,
            cfg.port,
            g.auto_open_webui,
        )
    };
    let is_current = match (fs::canonicalize(&current), fs::canonicalize(&target)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    };
    let branch_id = if branch.trim().is_empty() {
        let name = Path::new(&target)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("");
        deployer::branch_id_from_name(name)
    } else {
        branch
    };
    run_update_base_in_place(
        app,
        state.downloader.clone(),
        state.engine.clone(),
        target,
        branch_id,
        proxy,
        mirror_node,
        host,
        port,
        auto_open,
        tag.unwrap_or_default(),
        is_current,
    )
    .await
}

#[tauri::command]
fn cancel_base_deploy(state: State<'_, AppState>) -> Result<(), String> {
    state.downloader.set_deploy_cancel(true);
    Ok(())
}

#[tauri::command]
async fn scan_engine_bases(
    state: State<'_, AppState>,
) -> Result<Vec<deployer::EngineBaseInfo>, String> {
    let (current, root) = {
        let g = state.settings.lock().await;
        (g.basalt_dir.clone(), g.deploy_root.clone())
    };
    tauri::async_runtime::spawn_blocking(move || deployer::scan_engine_bases(&current, &root))
        .await
        .map_err(|e| format!("扫描底座失败: {}", e))
}

#[tauri::command]
async fn uninstall_engine_base(state: State<'_, AppState>, path: String) -> Result<String, String> {
    let (current, root) = {
        let g = state.settings.lock().await;
        (g.basalt_dir.clone(), g.deploy_root.clone())
    };
    let est = state.engine.status().await.state;
    let busy = est != "stopped";
    let is_current = match (fs::canonicalize(&current), fs::canonicalize(&path)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    };
    let cur_for_uninstall = current.clone();
    let root_for_uninstall = root.clone();
    let target = path.clone();
    let report = tauri::async_runtime::spawn_blocking(move || {
        deployer::uninstall_engine_base(&cur_for_uninstall, &root_for_uninstall, &target, busy)
    })
    .await
    .map_err(|e| format!("卸载底座失败: {}", e))??;
    let mut msg = report.message.clone();
    // 底座里的真实 models 目录已迁出保留：若用户没设置自定义模型目录，就把它登记为模型目录
    if let Some(moved) = &report.moved_models_to {
        let mut g = state.settings.lock().await;
        if g.models_dir.trim().is_empty() {
            g.models_dir = moved.clone();
            let _ = g.save();
            msg.push_str("；已设为自定义模型目录");
        } else {
            msg.push_str("（已设自定义模型目录，未更改设置）");
        }
    }
    if is_current {
        let remaining = deployer::scan_engine_bases(&current, &root);
        let next = remaining.into_iter().next().map(|b| b.path);
        let mut g = state.settings.lock().await;
        match next {
            Some(p) => {
                g.basalt_dir = p.clone();
                let _ = g.save();
                msg.push_str(&format!("；已切换到底座: {}", p));
            }
            None => {
                g.basalt_dir = String::new();
                let _ = g.save();
                msg.push_str("；没有其他已安装底座，请重新部署");
            }
        }
    }
    Ok(msg)
}

#[tauri::command]
async fn uninstall_model(state: State<'_, AppState>, path: String) -> Result<String, String> {
    let (basalt_dir, models_dir) = {
        let g = state.settings.lock().await;
        (g.basalt_dir.clone(), g.models_dir.clone())
    };
    let busy = state.engine.status().await.state != "stopped";
    tauri::async_runtime::spawn_blocking(move || {
        deployer::uninstall_model(&basalt_dir, &models_dir, &path, busy)
    })
    .await
    .map_err(|e| format!("卸载模型失败: {}", e))?
}

#[tauri::command]
async fn exit_app(app: AppHandle, state: State<'_, AppState>) -> Result<(), String> {
    state.engine.stop(&app).await;
    state.downloader.cancel().await;
    app.exit(0);
    Ok(())
}

#[tauri::command]
fn set_close_action(state: State<'_, AppState>, action: String) -> Result<(), String> {
    let mut g = state.settings.blocking_lock();
    g.close_action = match action.as_str() {
        "minimize" | "exit" => action,
        _ => "ask".to_string(),
    };
    g.save()
}

#[tauri::command]
async fn engine_status(state: State<'_, AppState>) -> Result<EngineStatusPayload, String> {
    Ok(state.engine.status().await)
}

#[tauri::command]
async fn engine_metrics(
    state: State<'_, AppState>,
    url: String,
) -> Result<serde_json::Value, String> {
    let dir = { state.settings.lock().await.basalt_dir.clone() };
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(3))
        .build()
        .map_err(|e| e.to_string())?;
    let mut req = client
        .get(format!("{}/metrics", url.trim_end_matches('/')))
        .header(
            "Authorization",
            format!(
                "Bearer {}",
                std::fs::read_to_string(Path::new(&dir).join("engine_api_key.txt"))
                    .ok()
                    .and_then(|t| t.lines().next().map(|l| l.trim().to_string()))
                    .unwrap_or_default()
            ),
        );
    let v: serde_json::Value = req
        .send()
        .await
        .map_err(|e| format!("Failed to read engine /metrics: {}", e))?
        .json()
        .await
        .map_err(|e| format!("Failed to parse /metrics JSON: {}", e))?;
    Ok(v)
}

#[tauri::command]
fn show_main(app: AppHandle) {
    show_main_window(&app);
}

#[tauri::command]
async fn hw_snapshot(state: State<'_, AppState>) -> Result<serde_json::Value, String> {
    let dir = state.settings.lock().await.basalt_dir.clone();
    let snap = tokio::task::spawn_blocking(move || collect_snapshot(&dir)).await.ok();
    Ok(serde_json::to_value(snap).unwrap_or(serde_json::Value::Null))
}

fn main() {
    let settings = Arc::new(Mutex::new(LauncherSettings::load()));
    let engine = EngineManager::new();
    let downloader = DownloadManager::new();

    let state = AppState {
        settings: settings.clone(),
        engine: engine.clone(),
        downloader: downloader.clone(),
    };

    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_single_instance::init(|app, _argv, _cwd| {
            if let Some(win) = app.get_webview_window("main") {
                let _ = win.unminimize();
                let _ = win.show();
                let _ = win.set_focus();
            }
        }))
        .manage(state)
        .setup(move |app| {
            if let Some(win) = app.get_webview_window("main") {
                let s = settings.blocking_lock().clone();
                if s.mica_enabled {
                    let dark_opt = match s.theme_mode.as_str() {
                        "dark" => Some(true),
                        "light" => Some(false),
                        _ => None,
                    };
                    let _ = window_vibrancy::apply_mica(&win, dark_opt);
                }

                let eng_close = engine.clone();
                let dl_close = downloader.clone();
                let settings_evt = settings.clone();
                let app_evt = app.handle().clone();
                win.on_window_event(move |event| {
                    match event {
                        WindowEvent::CloseRequested { api, .. } => {
                            let action = settings_evt.blocking_lock().close_action.clone();
                            match action.as_str() {
                                "minimize" => {
                                    api.prevent_close();
                                    if let Some(w) = app_evt.get_webview_window("main") {
                                        let _ = w.hide();
                                    }
                                }
                                "exit" => {
                                    // allow close; Destroyed stops engine
                                }
                                _ => {
                                    api.prevent_close();
                                    let _ = app_evt.emit("close-requested", ());
                                }
                            }
                        }
                        WindowEvent::Destroyed => {
                            if !UPDATING.load(Ordering::Relaxed) {
                                eng_close.stop_blocking();
                            }
                            dl_close.cancel_blocking();
                        }
                        _ => {}
                    }
                });
            }

            // System tray: minimize hides to tray; click the icon to restore.
            let show_item = MenuItem::with_id(app, "tray_show", "显示主窗口", true, None::<&str>)?;
            let quit_item = MenuItem::with_id(app, "tray_quit", "退出并停止服务", true, None::<&str>)?;
            let tray_menu = Menu::with_items(app, &[&show_item, &quit_item])?;
            let eng_tray = engine.clone();
            let tray_icon = match app.default_window_icon() {
                Some(icon) => icon.clone(),
                None => tauri::image::Image::from_bytes(include_bytes!("../icons/icon.png"))
                    .expect("tray fallback icon")
                    .to_owned(),
            };
            let tray_builder = TrayIconBuilder::with_id("main-tray")
                .icon(tray_icon)
                .tooltip("DM-Basalt-Launcher")
                .menu(&tray_menu)
                .show_menu_on_left_click(false)
                .on_menu_event(move |app, event| match event.id().as_ref() {
                    "tray_show" => {
                        show_main_window(app);
                    }
                    "tray_quit" => {
                        eng_tray.stop_blocking();
                        app.exit(0);
                    }
                    _ => {}
                })
                .on_tray_icon_event(|tray, event| {
                    // Single click: toggle the floating popup window; double click (300ms debounce): open the main window.
                    if let TrayIconEvent::Click {
                        button: MouseButton::Left,
                        button_state: MouseButtonState::Up,
                        ..
                    } = event
                    {
                        let app = tray.app_handle();
                        let seq = TRAY_CLICK_SEQ.fetch_add(1, Ordering::Relaxed) + 1;
                        let n = TRAY_CLICK_COUNT.fetch_add(1, Ordering::Relaxed) + 1;
                        if n >= 2 {
                            // Second click within the debounce window: treat as double-click.
                            TRAY_CLICK_COUNT.store(0, Ordering::Relaxed);
                            hide_popup(&app);
                            show_main_window(&app);
                        } else {
                            // First click acts immediately (no lag); a delayed reset
                            // keeps the next single click from being seen as a double.
                            toggle_popup(&app);
                            tauri::async_runtime::spawn(async move {
                                tokio::time::sleep(Duration::from_millis(300)).await;
                                if TRAY_CLICK_SEQ.load(Ordering::Relaxed) == seq
                                    && TRAY_CLICK_COUNT.load(Ordering::Relaxed) == 1
                                {
                                    TRAY_CLICK_COUNT.store(0, Ordering::Relaxed);
                                }
                            });
                        }
                    }
                });
            let _tray = tray_builder.build(app);

            // The popup window intercepts the close request: only hide, do not destroy.
            if let Some(pw) = app.get_webview_window("popup") {
                #[cfg(windows)]
                if let Ok(hwnd) = pw.hwnd() {
                    win_fade::ensure_layered(hwnd.0 as isize);
                }
                let pw_app = app.handle().clone();
                pw.on_window_event(move |event| {
                    if let WindowEvent::CloseRequested { api, .. } = event {
                        api.prevent_close();
                        hide_popup(&pw_app);
                    }
                });
            }

            // Background hardware monitor loop
            let app_handle = app.handle().clone();
            let settings_mon = settings.clone();
            tauri::async_runtime::spawn(async move {
                loop {
                    let watch_dir = settings_mon.lock().await.basalt_dir.clone();
                    let snap = tokio::task::spawn_blocking(move || collect_snapshot(&watch_dir))
                        .await
                        .ok();
                    if let Some(s) = snap {
                        let _ = app_handle.emit("hw-snapshot", s);
                    }
                    tokio::time::sleep(Duration::from_millis(1800)).await;
                }
            });

            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            get_init_bundle,
            save_launcher_settings,
            save_custom_preset,
            delete_custom_preset,
            refresh_models,
            load_serve_config,
            save_serve_config,
            export_serve_config,
            import_serve_config,
            start_engine,
            stop_engine,
            trim_engine_memory,
            clear_engine_cache,
            probe_agent_protocols,
            test_agent_model,
            open_external,
            open_models_folder,
            list_hf_files,
            start_model_download,
            cancel_model_download,
            delete_partial_download,
            check_update,
            list_gh_mirrors,
            test_gh_mirrors,
            get_app_version,
            check_launcher_update,
            install_launcher_update,
            list_base_releases,
            deploy_base,
            update_base_in_place,
            update_engine_base,
            cancel_base_deploy,
            scan_engine_bases,
            uninstall_engine_base,
            uninstall_model,
            exit_app,
            set_close_action,
            engine_status,
            engine_metrics,
            show_main,
            hw_snapshot,
        ])
        .run(tauri::generate_context!())
        .expect("error while running Basalt Launcher");
}
