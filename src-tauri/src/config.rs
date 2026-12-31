use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::fs;
use std::path::{Path, PathBuf};
use winreg::enums::HKEY_CURRENT_USER;
use winreg::RegKey;

pub fn settings_file_path() -> PathBuf {
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            if let Some(p2) = dir.parent().and_then(|p| p.parent()) {
                if p2.join("Cargo.toml").is_file() {
                    if let Some(proj) = p2.parent() {
                        return proj.join("launcher_settings.json");
                    }
                }
            }
            return dir.join("launcher_settings.json");
        }
    }
    PathBuf::from("launcher_settings.json")
}

// 设置不再以单独文件形式保存在 exe 旁，而是写入当前用户注册表（HKCU），
// 避免在软件目录下生成 launcher_settings.json。
const REG_KEY_PATH: &str = r"Software\DM-Basalt-Launcher";
const REG_VALUE_NAME: &str = "settings";

fn reg_set_settings(json: &str) -> Result<(), String> {
    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    let (key, _) = hkcu
        .create_subkey(REG_KEY_PATH)
        .map_err(|e| format!("创建注册表项失败: {}", e))?;
    key.set_value(REG_VALUE_NAME, &json)
        .map_err(|e| format!("保存设置失败: {}", e))
}

fn reg_get_settings() -> Option<String> {
    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    let key = hkcu.open_subkey(REG_KEY_PATH).ok()?;
    let v: String = key.get_value(REG_VALUE_NAME).ok()?;
    if v.trim().is_empty() {
        None
    } else {
        Some(v)
    }
}

pub fn detect_windows_proxy() -> String {
    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    if let Ok(key) = hkcu.open_subkey(r"Software\Microsoft\Windows\CurrentVersion\Internet Settings") {
        let enabled: u32 = key.get_value("ProxyEnable").unwrap_or(0);
        if enabled != 0 {
            if let Ok(server) = key.get_value::<String, _>("ProxyServer") {
                let s = server.trim();
                if !s.is_empty() {
                    if s.contains("://") {
                        return s.to_string();
                    }
                    return format!("http://{}", s);
                }
            }
        }
    }
    String::new()
}

pub fn auto_detect_basalt_dir() -> String {
    let mut search_roots: Vec<PathBuf> = Vec::new();

    // 1. Portable check: beside or inside current executable directory
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            if dir.join("bin").join("basalt.exe").is_file() {
                return dir.to_string_lossy().to_string();
            }
            search_roots.push(dir.to_path_buf());
            if let Some(parent) = dir.parent() {
                search_roots.push(parent.to_path_buf());
            }
        }
    }

    // 2. Common user & AI directories (zero hardcoded username)
    if let Ok(profile) = std::env::var("USERPROFILE") {
        let home = PathBuf::from(profile);
        search_roots.push(home.join("Desktop"));
        search_roots.push(home.join("Downloads"));
        search_roots.push(home);
    }
    for common in [r"C:\AI", r"D:\AI", r"E:\AI"] {
        search_roots.push(PathBuf::from(common));
    }

    let mut found: Vec<PathBuf> = Vec::new();
    for root in search_roots {
        if let Ok(entries) = fs::read_dir(&root) {
            for e in entries.flatten() {
                let p = e.path();
                if p.is_dir()
                    && p.file_name()
                        .and_then(|n| n.to_str())
                        .map(|s| s.to_lowercase().contains("basalt"))
                        .unwrap_or(false)
                    && p.join("bin").join("basalt.exe").is_file()
                {
                    found.push(p);
                }
            }
        }
    }
    found.sort();
    found.reverse();
    if let Some(first) = found.first() {
        return first.to_string_lossy().to_string();
    }
    String::new()
}

pub fn detect_lan_ipv4() -> String {
    // Prefer real private LAN IPv4 (192.168.x / 10.x / 172.16-31.x), skipping Clash TUN (198.18.x), loopback, link-local, CGNAT
    let creation_no_window = 0x0800_0000u32;
    use std::os::windows::process::CommandExt;
    if let Ok(out) = std::process::Command::new("powershell")
        .args([
            "-NoProfile",
            "-Command",
            "Get-NetIPAddress -AddressFamily IPv4 | Where-Object { $_.PrefixOrigin -ne 'WellKnown' } | Select-Object -ExpandProperty IPAddress",
        ])
        .creation_flags(creation_no_window)
        .output()
    {
        if out.status.success() {
            let text = String::from_utf8_lossy(&out.stdout);
            let mut tier1_192 = None;
            let mut tier2_10 = None;
            let mut tier3_172 = None;
            for line in text.lines() {
                let ip = line.trim();
                if ip.is_empty()
                    || ip.starts_with("127.")
                    || ip.starts_with("169.254.")
                    || ip.starts_with("198.18.")
                    || ip.starts_with("198.19.")
                {
                    continue;
                }
                if let Ok(addr) = ip.parse::<std::net::Ipv4Addr>() {
                    let o = addr.octets();
                    // Skip CGNAT / overlay VPNs (Tailscale/EasyTier 100.64.0.0/10)
                    if o[0] == 100 && (64..=127).contains(&o[1]) {
                        continue;
                    }
                    if o[0] == 192 && o[1] == 168 && tier1_192.is_none() {
                        tier1_192 = Some(ip.to_string());
                    } else if o[0] == 10 && tier2_10.is_none() {
                        tier2_10 = Some(ip.to_string());
                    } else if o[0] == 172 && (16..=31).contains(&o[1]) && tier3_172.is_none() {
                        tier3_172 = Some(ip.to_string());
                    }
                }
            }
            if let Some(ip) = tier1_192.or(tier2_10).or(tier3_172) {
                return ip;
            }
        }
    }
    if let Ok(sock) = std::net::UdpSocket::bind("0.0.0.0:0") {
        if sock.connect("8.8.8.8:80").is_ok() {
            if let Ok(addr) = sock.local_addr() {
                let ip = addr.ip();
                if ip.is_ipv4() && !ip.is_loopback() && !ip.to_string().starts_with("198.18.") {
                    return ip.to_string();
                }
            }
        }
    }
    "127.0.0.1".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct CustomPreset {
    pub id: String,
    pub title: String,
    pub desc: String,
    pub model: String,
    pub kv: String,
    pub kv_resident: String,
    pub max_context: u64,
    pub max_running: u32,
    pub ple_io: String,
    pub vision: String,
    pub drafter: String,
    pub reasoning_effort: String,
    pub vram_reserve_mib: u32,
    pub ram_reserve_mib: u32,
    pub checkpoint_pool_mib: u32,
}

impl Default for CustomPreset {
    fn default() -> Self {
        Self {
            id: String::new(),
            title: String::new(),
            desc: String::new(),
            model: String::new(),
            kv: "int8".to_string(),
            kv_resident: "0".to_string(),
            max_context: 131072,
            max_running: 1,
            ple_io: "direct".to_string(),
            vision: "dynamic".to_string(),
            drafter: String::new(),
            reasoning_effort: String::new(),
            vram_reserve_mib: 350,
            ram_reserve_mib: 2048,
            checkpoint_pool_mib: 256,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct LauncherSettings {
    pub basalt_dir: String,
    pub deploy_root: String,   // 自定义底座部署根目录（空 = 自动：当前底座同级 basalt-engines/）
    pub models_dir: String,    // 自定义模型目录（空 = 当前底座 models/）
    pub hf_mirror: String,     // Hugging Face 镜像端点（空 = 官方 https://huggingface.co）
    pub engine_branch: String, // auto | official | ada | ampere
    pub theme_mode: String,    // auto | light | dark
    pub accent_color: String,
    pub mica_enabled: bool,
    pub proxy_mode: String, // auto | custom | none
    pub custom_proxy: String,
    pub auto_open_webui: bool,
    pub hf_xet_concurrency: u32,
    pub hf_xet_cache_gb: u32,
    pub provider_id: String,
    pub provider_name: String,
    pub codex_reasoning_effort: String, // Codex 客户端默认思考强度（模型端档位：none/low/high/xhigh）
    pub custom_presets: Vec<CustomPreset>,
    pub close_action: String, // ask | minimize | exit
    pub gh_mirror_node: String, // auto | ghproxy | ghfast | ghproxy_pub | direct
    pub launcher_auto_check: bool,
    pub launcher_auto_popup: bool,
}

impl Default for LauncherSettings {
    fn default() -> Self {
        Self {
            basalt_dir: auto_detect_basalt_dir(),
            deploy_root: String::new(),
            models_dir: String::new(),
            hf_mirror: String::new(),
            engine_branch: "auto".to_string(),
            theme_mode: "dark".to_string(),
            accent_color: "#0078D4".to_string(),
            mica_enabled: true,
            proxy_mode: "auto".to_string(),
            custom_proxy: String::new(),
            auto_open_webui: true,
            hf_xet_concurrency: 16,
            hf_xet_cache_gb: 18,
            provider_id: "custom".to_string(),
            provider_name: String::new(),
            codex_reasoning_effort: "xhigh".to_string(),
            custom_presets: Vec::new(),
            close_action: "ask".to_string(),
            gh_mirror_node: "auto".to_string(),
            launcher_auto_check: true,
            launcher_auto_popup: false,
        }
    }
}

impl LauncherSettings {
    pub fn effective_proxy(&self) -> String {
        match self.proxy_mode.as_str() {
            "none" => String::new(),
            "custom" => self.custom_proxy.trim().to_string(),
            _ => detect_windows_proxy(),
        }
    }

    fn sanitize(&mut self) {
        if self.basalt_dir.trim().is_empty() || !Path::new(&self.basalt_dir).exists() {
            self.basalt_dir = auto_detect_basalt_dir();
        }
        if !["ask", "minimize", "exit"].contains(&self.close_action.as_str()) {
            self.close_action = "ask".to_string();
        }
    }

    pub fn load() -> Self {
        // 优先从注册表读取（设置不再以单独文件保存）
        if let Some(text) = reg_get_settings() {
            if let Ok(mut s) = serde_json::from_str::<LauncherSettings>(&text) {
                s.sanitize();
                return s;
            }
        }
        // 兼容旧版：读取 exe 旁的 launcher_settings.json，迁移到注册表后删除该文件
        let p = settings_file_path();
        if let Ok(text) = fs::read_to_string(&p) {
            if let Ok(mut s) = serde_json::from_str::<LauncherSettings>(&text) {
                s.sanitize();
                if let Ok(json) = serde_json::to_string_pretty(&s) {
                    let _ = reg_set_settings(&json);
                }
                let _ = fs::remove_file(&p);
                return s;
            }
        }
        let mut s = Self::default();
        s.sanitize();
        let _ = s.save();
        s
    }

    pub fn save(&self) -> Result<(), String> {
        let text = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        reg_set_settings(&text)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelEntryInfo {
    pub filename: String,
    pub rel_path: String,
    pub full_path: String,
    pub size_gib: f64,
    pub bpw_tag: String,
    pub has_profile: bool,
}

fn parse_bpw_tag(filename: &str) -> String {
    let lower = filename.to_lowercase();
    if let Some(idx) = lower.find("bpw") {
        let prefix = &lower[..idx];
        let num: String = prefix
            .chars()
            .rev()
            .take_while(|c| c.is_ascii_digit() || *c == '.')
            .collect::<String>()
            .chars()
            .rev()
            .collect();
        if let Ok(v) = num.parse::<f64>() {
            return format!("{:.2} bpw", v);
        }
    }
    "未知精度".to_string()
}

/// 实际使用的模型目录：自定义目录（非空）优先，否则为当前底座的 models/。
pub fn effective_models_dir(basalt_dir: &str, custom: &str) -> PathBuf {
    let c = custom.trim();
    if c.is_empty() {
        Path::new(basalt_dir).join("models")
    } else {
        PathBuf::from(c)
    }
}

/// Hugging Face 端点：空 = 官方；允许只填域名（自动补 https://）。
pub fn hf_endpoint(mirror: &str) -> String {
    let c = mirror.trim().trim_end_matches('/');
    if c.is_empty() {
        "https://huggingface.co".to_string()
    } else if c.starts_with("http://") || c.starts_with("https://") {
        c.to_string()
    } else {
        format!("https://{}", c)
    }
}

fn same_path(a: &Path, b: &Path) -> bool {
    match (fs::canonicalize(a), fs::canonicalize(b)) {
        (Ok(x), Ok(y)) => x == y,
        _ => a == b,
    }
}

fn scan_models_dir(models_dir: &Path, absolute_rel: bool) -> Vec<ModelEntryInfo> {
    let Ok(entries) = fs::read_dir(models_dir) else {
        return Vec::new();
    };

    let mut profiles: Vec<String> = Vec::new();
    let mut basalt_files: Vec<PathBuf> = Vec::new();

    for entry in entries.flatten() {
        let p = entry.path();
        if !p.is_file() {
            continue;
        }
        let ext = p
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_lowercase();
        if ext == "prof" {
            if let Some(stem) = p.file_stem().and_then(|s| s.to_str()) {
                profiles.push(stem.to_lowercase());
            }
        } else if ext == "basalt" {
            basalt_files.push(p);
        }
    }

    basalt_files.sort();
    basalt_files
        .into_iter()
        .map(|p| {
            let filename = p
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("")
                .to_string();
            let stem = p
                .file_stem()
                .and_then(|n| n.to_str())
                .unwrap_or("")
                .to_lowercase();
            let size_gib = fs::metadata(&p)
                .map(|m| m.len() as f64 / (1024.0 * 1024.0 * 1024.0))
                .unwrap_or(0.0);
            let has_profile = !profiles.is_empty()
                && profiles.iter().any(|pr| {
                    *pr == stem
                        || stem.contains(pr.as_str())
                        || pr
                            .split(['-', '_'])
                            .next()
                            .map(|tok| tok.len() >= 3 && stem.starts_with(tok))
                            .unwrap_or(false)
                });
            ModelEntryInfo {
                bpw_tag: parse_bpw_tag(&filename),
                rel_path: if absolute_rel {
                    p.to_string_lossy().to_string()
                } else {
                    format!("models/{}", filename)
                },
                full_path: p.to_string_lossy().to_string(),
                filename,
                size_gib,
                has_profile,
            }
        })
        .collect()
}

/// 扫描模型：底座 models/ 中的模型使用相对路径（models/xxx.basalt），
/// 自定义模型目录中的模型使用绝对路径（引擎配置加载支持绝对路径）。
/// 若配置了自定义模型目录，则两处都列出（按文件名去重，底座目录优先）。
pub fn scan_basalt_models(basalt_dir: &str, custom_models_dir: &str) -> Vec<ModelEntryInfo> {
    let default_dir = Path::new(basalt_dir).join("models");
    let mut out = scan_models_dir(&default_dir, false);
    let c = custom_models_dir.trim();
    if !c.is_empty() {
        let custom = PathBuf::from(c);
        if !same_path(&custom, &default_dir) {
            let seen: std::collections::HashSet<String> =
                out.iter().map(|m| m.filename.to_lowercase()).collect();
            for m in scan_models_dir(&custom, true) {
                if !seen.contains(&m.filename.to_lowercase()) {
                    out.push(m);
                }
            }
        }
    }
    out
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct BasaltServeConfig {
    pub model: String,
    pub alias: String,
    pub gpu: String,
    pub kv: String,
    pub kv_resident: String,
    pub max_context: u64,
    pub max_running: u32,
    pub ple_io: String,
    pub vision: String,
    pub drafter: String,
    pub reasoning_effort: String,
    pub vram_reserve_mib: u32,
    pub ram_reserve_mib: u32,
    pub checkpoint_pool_mib: u32,
    pub expert_profile_save: String,
    pub expert_profile: String,
    pub host: String,
    pub port: u16,
    pub api_key: String,
    pub extra_model_fields: Map<String, Value>,
    pub extra_server_fields: Map<String, Value>,
}

impl Default for BasaltServeConfig {
    fn default() -> Self {
        Self {
            model: "models/Qwen4-35B-A3B-Uncensored-STQ-2.750bpw-12GB.basalt".to_string(),
            alias: "qwen4-uncensored".to_string(),
            gpu: "0".to_string(),
            kv: "int8".to_string(),
            kv_resident: "0".to_string(),
            max_context: 131072,
            max_running: 1,
            ple_io: "direct".to_string(),
            vision: "dynamic".to_string(),
            drafter: String::new(),
            reasoning_effort: String::new(),
            vram_reserve_mib: 350,
            ram_reserve_mib: 2048,
            checkpoint_pool_mib: 256,
            expert_profile_save: "models/qwen4-uncensored.prof".to_string(),
            expert_profile: String::new(),
            host: "127.0.0.1".to_string(),
            port: 8081,
            api_key: String::new(),
            extra_model_fields: Map::new(),
            extra_server_fields: Map::new(),
        }
    }
}

fn val_to_str(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        Value::Bool(b) => b.to_string(),
        _ => String::new(),
    }
}

impl BasaltServeConfig {
    pub fn load_from_dir(basalt_dir: &str, custom_models_dir: &str) -> Self {
        let cfg_path = Path::new(basalt_dir).join("basalt_config.json");
        let mut cfg = Self::default();
        let Ok(text) = fs::read_to_string(&cfg_path) else {
            let models = scan_basalt_models(basalt_dir, custom_models_dir);
            if let Some(first) = models.first() {
                cfg.model = first.rel_path.clone();
            }
            return cfg;
        };
        let Ok(raw) = serde_json::from_str::<Value>(&text) else {
            return cfg;
        };

        let known_m = [
            "model",
            "alias",
            "gpu",
            "kv",
            "kv-resident",
            "max-context",
            "max-running",
            "ple-io",
            "vision",
            "drafter",
            "reasoning-effort",
            "vram-reserve-mib",
            "ram-reserve-mib",
            "checkpoint-pool-mib",
            "expert-profile-save",
            "expert-profile",
        ];
        let known_s = ["host", "port", "api-key"];

        if let Some(m0) = raw
            .get("models")
            .and_then(|v| v.as_array())
            .and_then(|arr| arr.first())
            .and_then(|v| v.as_object())
        {
            if let Some(v) = m0.get("model") {
                cfg.model = val_to_str(v);
            }
            if let Some(v) = m0.get("alias") {
                cfg.alias = val_to_str(v);
            }
            if let Some(v) = m0.get("gpu") {
                cfg.gpu = val_to_str(v);
            }
            if let Some(v) = m0.get("kv") {
                cfg.kv = val_to_str(v);
            }
            cfg.kv_resident = m0
                .get("kv-resident")
                .map(val_to_str)
                .unwrap_or_else(|| "0".to_string());
            if let Some(v) = m0.get("max-context").and_then(|x| x.as_u64()) {
                cfg.max_context = v;
            }
            if let Some(v) = m0.get("max-running").and_then(|x| x.as_u64()) {
                cfg.max_running = v as u32;
            }
            if let Some(v) = m0.get("ple-io") {
                cfg.ple_io = val_to_str(v);
            }
            if let Some(v) = m0.get("vision") {
                cfg.vision = val_to_str(v);
            }
            cfg.drafter = m0.get("drafter").map(val_to_str).unwrap_or_default();
            cfg.reasoning_effort = m0
                .get("reasoning-effort")
                .map(val_to_str)
                .unwrap_or_default();
            if let Some(v) = m0.get("vram-reserve-mib").and_then(|x| x.as_u64()) {
                cfg.vram_reserve_mib = v as u32;
            }
            if let Some(v) = m0.get("ram-reserve-mib").and_then(|x| x.as_u64()) {
                cfg.ram_reserve_mib = v as u32;
            }
            if let Some(v) = m0.get("checkpoint-pool-mib").and_then(|x| x.as_u64()) {
                cfg.checkpoint_pool_mib = v as u32;
            }
            cfg.expert_profile_save = m0
                .get("expert-profile-save")
                .map(val_to_str)
                .unwrap_or_default();
            cfg.expert_profile = m0.get("expert-profile").map(val_to_str).unwrap_or_default();

            for (k, v) in m0 {
                if !known_m.contains(&k.as_str()) {
                    cfg.extra_model_fields.insert(k.clone(), v.clone());
                }
            }
        }

        if let Some(srv) = raw.get("server").and_then(|v| v.as_object()) {
            cfg.host = srv
                .get("host")
                .map(val_to_str)
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "127.0.0.1".to_string());
            if let Some(v) = srv.get("port").and_then(|x| x.as_u64()) {
                cfg.port = v as u16;
            }
            cfg.api_key = srv.get("api-key").map(val_to_str).unwrap_or_default();
            for (k, v) in srv {
                if !known_s.contains(&k.as_str()) {
                    cfg.extra_server_fields.insert(k.clone(), v.clone());
                }
            }
        }
        // The engine refuses to start when api-key sits in basalt_config.json, so the
        // key lives in a sidecar file; fall back to it when the JSON has no key.
        if cfg.api_key.trim().is_empty() {
            if let Ok(text) = fs::read_to_string(Path::new(basalt_dir).join("engine_api_key.txt")) {
                cfg.api_key = text.lines().next().unwrap_or("").trim().to_string();
            }
        }
        cfg
    }

    pub fn to_basalt_json(&self) -> Value {
        let mut m = Map::new();
        m.insert("model".into(), Value::String(self.model.clone()));
        let alias = if self.alias.trim().is_empty() {
            "qwen4-uncensored"
        } else {
            self.alias.trim()
        };
        m.insert("alias".into(), Value::String(alias.to_string()));
        if let Ok(g) = self.gpu.trim().parse::<u64>() {
            m.insert("gpu".into(), Value::Number(g.into()));
        } else {
            m.insert("gpu".into(), Value::String(self.gpu.trim().to_string()));
        }
        m.insert("kv".into(), Value::String(self.kv.clone()));
        let kr = self.kv_resident.trim();
        if !kr.is_empty() && kr != "0" {
            if let Ok(n) = kr.parse::<u64>() {
                m.insert("kv-resident".into(), Value::Number(n.into()));
            } else {
                m.insert("kv-resident".into(), Value::String(kr.to_string()));
            }
        }
        m.insert("max-context".into(), Value::Number(self.max_context.into()));
        m.insert("max-running".into(), Value::Number(self.max_running.into()));
        m.insert("ple-io".into(), Value::String(self.ple_io.clone()));
        let vision_val = if self.vision.trim().eq_ignore_ascii_case("on") {
            "dynamic".to_string()
        } else {
            self.vision.trim().to_string()
        };
        if let Ok(vg) = vision_val.parse::<u64>() {
            m.insert("vision".into(), Value::Number(vg.into()));
        } else {
            m.insert("vision".into(), Value::String(vision_val));
        }
        if !self.drafter.trim().is_empty() {
            m.insert("drafter".into(), Value::String(self.drafter.trim().into()));
        }
        if !self.reasoning_effort.trim().is_empty() {
            m.insert(
                "reasoning-effort".into(),
                Value::String(self.reasoning_effort.trim().into()),
            );
        }
        m.insert(
            "vram-reserve-mib".into(),
            Value::Number(self.vram_reserve_mib.into()),
        );
        m.insert(
            "ram-reserve-mib".into(),
            Value::Number(self.ram_reserve_mib.into()),
        );
        m.insert(
            "checkpoint-pool-mib".into(),
            Value::Number(self.checkpoint_pool_mib.into()),
        );
        if !self.expert_profile_save.trim().is_empty() {
            m.insert(
                "expert-profile-save".into(),
                Value::String(self.expert_profile_save.trim().into()),
            );
        }
        if !self.expert_profile.trim().is_empty() {
            m.insert(
                "expert-profile".into(),
                Value::String(self.expert_profile.trim().into()),
            );
        }
        for (k, v) in &self.extra_model_fields {
            if !m.contains_key(k) {
                m.insert(k.clone(), v.clone());
            }
        }

        let mut srv = Map::new();
        srv.insert("port".into(), Value::Number(self.port.into()));
        let host = self.host.trim();
        if !host.is_empty() && host != "127.0.0.1" {
            srv.insert("host".into(), Value::String(host.to_string()));
        }
        for (k, v) in &self.extra_server_fields {
            if !srv.contains_key(k) {
                srv.insert(k.clone(), v.clone());
            }
        }

        let mut root = Map::new();
        root.insert("version".into(), Value::Number(2.into()));
        root.insert("models".into(), Value::Array(vec![Value::Object(m)]));
        root.insert("server".into(), Value::Object(srv));
        Value::Object(root)
    }

    pub fn save_to_dir(&self, basalt_dir: &str) -> Result<String, String> {
        let cfg_path = Path::new(basalt_dir).join("basalt_config.json");
        let text = serde_json::to_string_pretty(&self.to_basalt_json()).map_err(|e| e.to_string())?;
        fs::write(&cfg_path, format!("{}\n", text))
            .map_err(|e| format!("写入 basalt_config.json 失败: {}", e))?;
        let key_path = Path::new(basalt_dir).join("engine_api_key.txt");
        let key = self.api_key.trim();
        if key.is_empty() {
            let _ = fs::remove_file(&key_path);
        } else {
            fs::write(&key_path, format!("{}\n", key))
                .map_err(|e| format!("写入 engine_api_key.txt 失败: {}", e))?;
        }
        Ok(cfg_path.to_string_lossy().to_string())
    }

    /// Whether the vision/multimodal capability is enabled (anything other than off/empty).
    pub fn vision_enabled(&self) -> bool {
        let v = self.vision.trim();
        !v.is_empty() && !v.eq_ignore_ascii_case("off")
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct EnvHealth {
    pub exists: bool,
    pub exe: bool,
    pub cublas: bool,
    pub venv: bool,
    pub server_py: bool,
    pub config: bool,
    pub ready: bool,
}

pub fn check_basalt_environment(basalt_dir: &str) -> EnvHealth {
    let root = Path::new(basalt_dir);
    let exe = root.join("bin").join("basalt.exe").is_file();
    let cublas = root.join("bin").join("cublas64_13.dll").is_file();
    let venv = root.join(".venv").join("Scripts").join("python.exe").is_file();
    let server_py = root.join("serve").join("server.py").is_file();
    let config = root.join("basalt_config.json").is_file();
    EnvHealth {
        exists: root.is_dir(),
        exe,
        cublas,
        venv,
        server_py,
        config,
        ready: exe && server_py,
    }
}
