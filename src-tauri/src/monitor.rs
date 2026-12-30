use serde::Serialize;
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::Command;
use sysinfo::{Disks, System};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Debug, Clone, Serialize)]
pub struct HardwareSnapshot {
    pub gpu_name: String,
    pub gpu_arch: String, // blackwell | ada | ampere | other
    pub vram_used_mib: u64,
    pub vram_total_mib: u64,
    pub gpu_util: u32,
    pub gpu_temp: u32,
    pub driver_ver: String,
    pub ram_used_gb: f64,
    pub ram_total_gb: f64,
    pub ram_free_gb: f64,
    pub ram_percent: f64,
    pub disk_free_gb: f64,
    pub disk_total_gb: f64,
    pub disk_drive: String,
}

fn detect_gpu_arch(name: &str) -> String {
    let l = name.to_lowercase();
    if l.contains("5090")
        || l.contains("5080")
        || l.contains("5070")
        || l.contains("5060")
        || l.contains("5050")
        || l.contains("blackwell")
        || l.contains("rtx 50")
        || l.contains("rtx pro 6000")
        || l.contains("b100")
        || l.contains("b200")
        || l.contains("gb10")
    {
        "blackwell".to_string()
    } else if l.contains("4090")
        || l.contains("4080")
        || l.contains("4070")
        || l.contains("4060")
        || l.contains("4050")
        || l.contains("ada")
        || l.contains("rtx 40")
        || l.contains("l40")
        || l.contains("l4")
    {
        "ada".to_string()
    } else if l.contains("3090")
        || l.contains("3080")
        || l.contains("3070")
        || l.contains("3060")
        || l.contains("3050")
        || l.contains("ampere")
        || l.contains("rtx 30")
        || l.contains("a100")
        || l.contains("a6000")
        || l.contains("a5000")
        || l.contains("a4000")
    {
        "ampere".to_string()
    } else {
        "other".to_string()
    }
}

pub fn collect_snapshot(watch_path: &str) -> HardwareSnapshot {
    let mut sys = System::new();
    sys.refresh_memory();

    let total_ram = sys.total_memory() as f64 / (1024.0 * 1024.0 * 1024.0);
    let avail_ram = sys.available_memory() as f64 / (1024.0 * 1024.0 * 1024.0);
    let used_ram = (total_ram - avail_ram).max(0.0);
    let ram_pct = if total_ram > 0.0 {
        (used_ram / total_ram) * 100.0
    } else {
        0.0
    };

    let target_drive = Path::new(watch_path)
        .to_string_lossy()
        .chars()
        .take(2)
        .collect::<String>()
        .to_uppercase();
    let drive_prefix = if target_drive.ends_with(':') {
        target_drive
    } else {
        "C:".to_string()
    };

    let mut disk_free_gb = 0.0;
    let mut disk_total_gb = 0.0;
    let disks = Disks::new_with_refreshed_list();
    for d in disks.list() {
        let mp = d.mount_point().to_string_lossy().to_uppercase();
        if mp.starts_with(&drive_prefix) {
            disk_free_gb = d.available_space() as f64 / (1024.0 * 1024.0 * 1024.0);
            disk_total_gb = d.total_space() as f64 / (1024.0 * 1024.0 * 1024.0);
            break;
        }
    }

    let mut snap = HardwareSnapshot {
        gpu_name: "未检测到 NVIDIA GPU".to_string(),
        gpu_arch: "other".to_string(),
        vram_used_mib: 0,
        vram_total_mib: 0,
        gpu_util: 0,
        gpu_temp: 0,
        driver_ver: String::new(),
        ram_used_gb: used_ram,
        ram_total_gb: total_ram,
        ram_free_gb: avail_ram,
        ram_percent: ram_pct,
        disk_free_gb,
        disk_total_gb,
        disk_drive: drive_prefix,
    };

    if let Ok(output) = Command::new("nvidia-smi")
        .args([
            "--query-gpu=name,memory.used,memory.total,utilization.gpu,temperature.gpu,driver_version",
            "--format=csv,noheader,nounits",
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
    {
        if output.status.success() {
            let stdout = String::from_utf8_lossy(&output.stdout);
            if let Some(first_line) = stdout.lines().next() {
                let parts: Vec<&str> = first_line.split(',').map(|s| s.trim()).collect();
                if parts.len() >= 6 {
                    snap.gpu_name = parts[0].to_string();
                    snap.gpu_arch = detect_gpu_arch(parts[0]);
                    snap.vram_used_mib = parts[1].parse::<f64>().unwrap_or(0.0) as u64;
                    snap.vram_total_mib = parts[2].parse::<f64>().unwrap_or(0.0) as u64;
                    snap.gpu_util = parts[3].parse::<f64>().unwrap_or(0.0) as u32;
                    snap.gpu_temp = parts[4].parse::<f64>().unwrap_or(0.0) as u32;
                    snap.driver_ver = parts[5].to_string();
                }
            }
        }
    }

    snap
}
