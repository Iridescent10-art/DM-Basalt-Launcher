// Basalt Launcher v2.0 (Tauri v2 · Win11 Fluent · Universal 30/40/50 Series)
const { invoke } = window.__TAURI__.core;
const { listen } = window.__TAURI__.event;
const { getCurrentWindow } = window.__TAURI__.window;
const dialog = window.__TAURI__.dialog;

let appSettings = null;
let serveCfg = null;
let localModels = [];
let branchesMeta = [];
let lanIp = "127.0.0.1";
let lastHwSnap = null;
let lastPresetTierKey = "";
let engineStatus = { state: "stopped", pid: null, url: "http://127.0.0.1:8081", uptime_secs: 0 };
let latestReleaseUrl = "https://github.com/jesdga95/basalt/releases";
let dlActive = false;
const dlRowInfo = new Map(); // filename -> { fill, status } 行内进度条/状态单元格
const dlSizes = new Map(); // filename -> 远端体积 bytes
let logLines = [];
let engineBases = [];
let uninstallArmed = null; // 卸载二次确认：已点过一次的底座路径
let updateArmed = null; // 更新二次确认：已点过一次的底座路径
let baseUpdatingPath = null; // 正在原地更新的底座路径
let modelUninstallArmed = null; // 模型卸载二次确认：已点过一次的模型 full_path
let launcherUpdate = null; // 启动器最新版本信息
let mirrorNodes = []; // GitHub 下载节点列表
let mirrorLatency = {}; // id -> MirrorTestResult（测速后的延迟/速度）

// Agent Hub state
let activeProto = "openai"; // openai | responses | anthropic
let activeHostScope = "local"; // local | lan
let activeSnippet = "codex"; // codex | json | claude | python | curl
let keyRevealed = false;

const $ = (id) => document.getElementById(id);

function showToast(title, msg, kind = "info", ms = 3000) {
  const box = $("toast-container");
  const el = document.createElement("div");
  el.className = `toast toast-${kind}`;
  el.innerHTML = `<div class="toast-title"></div><div class="toast-msg"></div>`;
  el.querySelector(".toast-title").textContent = title;
  el.querySelector(".toast-msg").textContent = msg;
  box.appendChild(el);
  setTimeout(() => {
    el.style.opacity = "0";
    el.style.transition = "opacity 0.2s";
    setTimeout(() => el.remove(), 220);
  }, ms);
}

async function copyText(text, label = "内容") {
  try {
    await navigator.clipboard.writeText(text);
    showToast(`已复制${label}`, text.length > 90 ? text.slice(0, 90) + "..." : text, "success", 2200);
  } catch (e) {
    showToast("复制失败", String(e), "error");
  }
}

function applyTheme(mode, accent, mica) {
  let eff = mode;
  if (mode === "auto") {
    eff = window.matchMedia("(prefers-color-scheme: dark)").matches ? "dark" : "light";
  }
  document.documentElement.setAttribute("data-theme", eff);
  if (accent) {
    document.documentElement.style.setProperty("--accent", accent);
    const hex = accent.replace("#", "");
    if (hex.length === 6) {
      const r = parseInt(hex.slice(0, 2), 16) / 255;
      const g = parseInt(hex.slice(2, 4), 16) / 255;
      const b = parseInt(hex.slice(4, 6), 16) / 255;
      const lum = 0.2126 * r + 0.7152 * g + 0.0722 * b;
      document.documentElement.style.setProperty("--accent-text", lum > 0.62 ? "#0D1117" : "#FFFFFF");
    }
  }
  $("app").classList.toggle("mica-on", Boolean(mica));
  document.querySelectorAll(".swatch").forEach((b) => {
    b.classList.toggle("active", b.dataset.color.toLowerCase() === (accent || "").toLowerCase());
  });
}

function switchPage(pageId) {
  document.querySelectorAll(".nav-item").forEach((b) => {
    b.classList.toggle("active", b.dataset.page === pageId);
  });
  document.querySelectorAll(".page").forEach((p) => {
    p.classList.toggle("active", p.id === `page-${pageId}`);
  });
  if (pageId === "agent") renderAgentHub();
}

function resolveEffectiveBranch() {
  const chosen = appSettings?.engine_branch || "auto";
  if (chosen !== "auto") return chosen;
  const arch = lastHwSnap?.gpu_arch || "other";
  if (arch === "blackwell") return "official";
  if (arch === "ampere") return "ampere";
  return "ada";
}

function getBranchLabel(branchId) {
  const found = branchesMeta.find((b) => b.id === branchId);
  return found ? found.label : { official: "官方 Basalt", ada: "Basalt-Ada", ampere: "Basalt-Ampere" }[branchId] || "Basalt";
}

async function refreshAfterDeploy() {
  const bundle = await invoke("get_init_bundle");
  appSettings = bundle.settings;
  serveCfg = bundle.serve_cfg;
  localModels = bundle.models;
  populateSettings(appSettings, bundle.system_proxy);
  renderHealth(bundle.health);
  populateConfigForm(serveCfg);
  renderModelsTable();
  renderHome();
  renderEngineStatus(bundle.engine_status);
  renderAgentHub();
  await scanEngineBases();
  await loadMirrorNodes();
  autoTestMirrors(); // 后台静默测速一次，让下载节点显示延迟
}

// ===== 已安装底座扫描 / 卸载 =====
function fmtBaseSize(mib) {
  return mib >= 1024 ? `${(mib / 1024).toFixed(2)} GiB` : `${Math.round(mib)} MiB`;
}

function branchIdForBase(branch) {
  const b = String(branch || "").toLowerCase();
  if (b.includes("ada")) return "ada";
  if (b.includes("ampere")) return "ampere";
  return "official";
}

// 顶部「分支 + 底座版本」选择器指定的目标版本；分支不匹配时返回空串（= 该底座分支最新版）
function selectedBaseTargetTag(branchId) {
  const sel = $("base-branch");
  if (!sel) return "";
  let selBranch = sel.value || "auto";
  if (selBranch === "auto") {
    const arch = lastHwSnap?.gpu_arch || "other";
    selBranch = arch === "blackwell" ? "official" : arch === "ampere" ? "ampere" : "ada";
  }
  if (selBranch !== branchId) return "";
  return $("base-version")?.value || "";
}

function renderBasesTable() {
  const tbody = document.querySelector("#bases-table tbody");
  if (!tbody) return;
  tbody.innerHTML = "";
  const empty = $("base-scan-empty");
  if (!engineBases.length) {
    empty.textContent = "未扫描到已安装的底座。";
    return;
  }
  empty.textContent =
    "共有 " + engineBases.length + " 个底座；「更新」会在原目录原地替换引擎文件（保留模型 / 配置 / 虚拟环境）。在顶部「底座版本」选择具体版本后点「更新/回退」，可原地切换或回退到该版本。卸载底座会删除引擎文件，但会保留模型数据（真实 models 目录会迁移到同级 basalt-models 并设为自定义模型目录；被其它底座 junction 引用的目录原位保留），模型可在模型列表中单独卸载；服务运行中需先停止服务，当前底座卸载后自动切换到其它已安装底座。";
  for (const b of engineBases) {
    const tr = document.createElement("tr");
    const status = b.is_current
      ? '<span class="fit-pill">当前使用中</span>'
      : b.shared_data
        ? '<span class="fit-pill">可选 · 保留数据卸载</span>'
        : '<span class="fit-pill">可选</span>';
    const armed = uninstallArmed === b.path;
    const armedUpdate = updateArmed === b.path;
    const updating = baseUpdatingPath === b.path;
    const busy = !!baseUpdatingPath;
    const safePath = b.path.replace(/"/g, "&quot;");
    const branchId = branchIdForBase(b.branch);
    const selectedTag = selectedBaseTargetTag(branchId);
    const updateLabel = updating ? "更新中..." : armedUpdate ? "再次点击确认更新" : selectedTag ? "更新/回退" : "更新";
    const updateTitle = selectedTag ? `原地更新/回退到 ${selectedTag}` : "原地更新到该分支最新版";
    const switchBtn = b.is_current
      ? ""
      : `<button class="btn btn-primary btn-sm btn-switch-base" data-path="${safePath}" ${busy ? "disabled" : ""}>切换</button>`;
    const updateBtn = `<button class="btn ${armedUpdate ? "btn-primary" : "btn-secondary"} btn-sm btn-update-base" data-path="${safePath}" data-branch="${branchId}" title="${updateTitle}" ${busy ? "disabled" : ""}>${updateLabel}</button>`;
    const action = `<div class="row-actions">${updateBtn}${switchBtn}<button class="btn ${armed ? "btn-primary" : "btn-secondary"} btn-sm btn-uninstall-base" data-path="${safePath}" ${busy ? "disabled" : ""}>${armed ? "再次点击确认" : b.shared_data ? "卸载(保留数据)" : "卸载"}</button></div>`;
    tr.innerHTML = `
      <td>${b.version}</td>
      <td>${b.branch}</td>
      <td class="mono-text" title="${b.path.replace(/"/g, "&quot;")}">${b.path}</td>
      <td>${fmtBaseSize(b.size_mib)}</td>
      <td>${status}</td>
      <td>${action}</td>
    `;
    tbody.appendChild(tr);
  }
  tbody.querySelectorAll(".btn-uninstall-base").forEach((btn) => {
    btn.addEventListener("click", async () => {
      const path = btn.dataset.path;
      if (uninstallArmed !== path) {
        uninstallArmed = path;
        updateArmed = null;
        renderBasesTable();
        return;
      }
      uninstallArmed = null;
      btn.disabled = true;
      $("base-scan-hint").textContent = "正在卸载...";
      let msg;
      try {
        msg = await invoke("uninstall_engine_base", { path });
      } catch (e) {
        showToast("卸载失败", String(e), "error", 5000);
        await scanEngineBases();
        return;
      }
      showToast("卸载完成", msg, "success", 5000);
      try {
        await refreshAfterDeploy();
      } catch (e) {
        console.error("refresh after uninstall failed:", e);
      }
      await scanEngineBases();
    });
  });
  tbody.querySelectorAll(".btn-update-base").forEach((btn) => {
    btn.addEventListener("click", async () => {
      if (baseUpdatingPath) return;
      const path = btn.dataset.path;
      if (updateArmed !== path) {
        updateArmed = path;
        uninstallArmed = null;
        renderBasesTable();
        return;
      }
      updateArmed = null;
      const branch = btn.dataset.branch || "";
      await updateEngineBase(path, branch, selectedBaseTargetTag(branch));
    });
  });
  tbody.querySelectorAll(".btn-switch-base").forEach((btn) => {
    btn.addEventListener("click", async () => {
      if (engineStatus.state !== "stopped") {
        return showToast("服务运行中", "请先停止服务再切换底座", "warn", 4000);
      }
      const path = btn.dataset.path;
      try {
        appSettings = { ...appSettings, basalt_dir: path };
        await invoke("save_launcher_settings", { newSettings: appSettings });
        $("set-basalt-dir").value = path;
        serveCfg = await invoke("load_serve_config");
        localModels = await invoke("refresh_models");
        populateConfigForm(serveCfg);
        renderModelsTable();
        renderHome();
        renderAgentHub();
        showToast("已切换底座", path, "success", 4000);
        await scanEngineBases();
      } catch (e) {
        showToast("切换底座失败", String(e), "error", 5000);
      }
    });
  });
}

async function scanEngineBases() {
  try {
    engineBases = await invoke("scan_engine_bases");
    uninstallArmed = null;
    updateArmed = null;
    const t = new Date().toLocaleTimeString();
    $("base-scan-hint").textContent = `上次扫描 ${t} · 共 ${engineBases.length} 个底座`;
    renderBasesTable();
  } catch (e) {
    $("base-scan-hint").textContent = "扫描失败";
    showToast("扫描底座失败", String(e), "error", 4000);
  }
}

// 原地更新指定已安装底座到最新版 / 所选版本（含回退），保留目录 / 配置 / 模型 / venv
async function updateEngineBase(path, branch, tag = "") {
  if (baseUpdatingPath) return;
  baseUpdatingPath = path;
  updateArmed = null;
  uninstallArmed = null;
  renderBasesTable();
  $("base-progress-bar").classList.remove("hidden");
  $("base-log").textContent = "";
  $("btn-cancel-base").disabled = false;
  $("base-status-text").textContent = `正在检查 ${getBranchLabel(branch)} ${tag ? "版本 " + tag : "最新版本"}...`;
  try {
    const rep = await invoke("update_engine_base", { path, branch, tag });
    $("base-status-text").textContent = rep.message;
    showToast("底座更新完成", rep.message, "success", 6000);
    try {
      await refreshAfterDeploy();
    } catch (e) {
      console.error("refresh after base update failed:", e);
    }
  } catch (e) {
    const msg = String(e);
    $("base-status-text").textContent = "底座更新失败: " + msg;
    showToast("底座更新失败", msg, "error", 6000);
  } finally {
    baseUpdatingPath = null;
    $("btn-cancel-base").disabled = true;
    $("base-progress-bar").classList.add("hidden");
    updateArmed = null;
    await scanEngineBases();
  }
}

function getSmartPresets(vramGiB, ramGiB) {
  const highRam = ramGiB >= 46;
  const lowRam = ramGiB > 0 && ramGiB < 22;

  if (vramGiB > 0 && vramGiB < 10) {
    return [
      {
        id: "t8_fast",
        title: "轻量流畅 32K (2.00 bpw)",
        desc: "6–8GB 显存起步 · k8v4 省显存 · 适合日常问答与低内存设备",
        matchToken: "2.000bpw",
        overrides: {
          kv: "k8v4", kv_resident: "0", max_context: 32768, max_running: 1,
          ple_io: "direct", vision: "off", drafter: "mtp",
          vram_reserve_mib: 350, ram_reserve_mib: lowRam ? 2048 : 3072, checkpoint_pool_mib: 128,
        },
      },
      {
        id: "t8_bal",
        title: highRam ? "均衡推荐 128K (2.50 bpw)" : "均衡推荐 64K (2.50 bpw)",
        desc: "8GB 显存主力档 · k8v4 + 内存协同 · 兼顾质量与速度",
        matchToken: "2.500bpw",
        overrides: {
          kv: "k8v4", kv_resident: "0", max_context: highRam ? 131072 : 65536, max_running: 1,
          ple_io: "direct", vision: "off", drafter: "mtp",
          vram_reserve_mib: 350, ram_reserve_mib: lowRam ? 2048 : 4096, checkpoint_pool_mib: 256,
        },
      },
      {
        id: "t8_hq",
        title: "高画质越级 32K (2.75 bpw)",
        desc: highRam ? "8GB 显存 + 大内存协同 · 更高推理精度" : "8GB 显存 + ≥32GB 内存推荐 · 更稳长逻辑",
        matchToken: "2.750bpw",
        overrides: {
          kv: "k8v4", kv_resident: "20480", max_context: 32768, max_running: 1,
          ple_io: "direct", vision: "dynamic", drafter: "",
          vram_reserve_mib: 350, ram_reserve_mib: 4096, checkpoint_pool_mib: 256,
        },
      },
    ];
  }

  if (vramGiB >= 22) {
    return [
      {
        id: "t24_max",
        title: "满血全显存 256K (4.00 bpw)",
        desc: "24GB+ 全专家常驻显存 · int8 KV · 近无损 BF16 精度",
        matchToken: "4.000bpw",
        overrides: {
          kv: "int8", kv_resident: "0", max_context: 262144, max_running: 1,
          ple_io: highRam ? "ram" : "direct", vision: "dynamic", drafter: "",
          vram_reserve_mib: 400, ram_reserve_mib: 2048, checkpoint_pool_mib: 512,
        },
      },
      {
        id: "t24_fp16",
        title: "无损 KV 128K (4.00 bpw)",
        desc: "fp16 无损 KV Cache + 动态视觉 · 极限精度推理",
        matchToken: "4.000bpw",
        overrides: {
          kv: "fp16", kv_resident: "0", max_context: 131072, max_running: 1,
          ple_io: "direct", vision: "dynamic", drafter: "",
          vram_reserve_mib: 400, ram_reserve_mib: 2048, checkpoint_pool_mib: 512,
        },
      },
      {
        id: "t24_multi",
        title: "双并发 Agent 128K (4.00 bpw)",
        desc: "max-running = 2 · 适合多 Agent 或多人同时调用",
        matchToken: "4.000bpw",
        overrides: {
          kv: "int8", kv_resident: "0", max_context: 131072, max_running: 2,
          ple_io: "direct", vision: "dynamic", drafter: "",
          vram_reserve_mib: 400, ram_reserve_mib: 2048, checkpoint_pool_mib: 512,
        },
      },
    ];
  }

  if (vramGiB >= 15) {
    return [
      {
        id: "t16_fast",
        title: "全显存极速 256K (3.00 bpw)",
        desc: "16GB 显存 100% 专家常驻 · int8 KV · 超长上下文零溢出",
        matchToken: "3.000bpw",
        overrides: {
          kv: "int8", kv_resident: "0", max_context: 262144, max_running: 1,
          ple_io: "direct", vision: "dynamic", drafter: "",
          vram_reserve_mib: 350, ram_reserve_mib: 2048, checkpoint_pool_mib: 256,
        },
      },
      {
        id: "t16_hq",
        title: "近无损旗舰 128K (4.00 bpw)",
        desc: highRam ? "16GB 显存 + 大内存 · ~97% 热专家命中 · KLD ~0.07" : "16GB 显存 + ≥32GB 内存 · 高精度主力",
        matchToken: "4.000bpw",
        overrides: {
          kv: "int8", kv_resident: "0", max_context: 131072, max_running: 1,
          ple_io: "direct", vision: "dynamic", drafter: "",
          vram_reserve_mib: 350, ram_reserve_mib: 3072, checkpoint_pool_mib: 256,
        },
      },
      {
        id: "t16_ctx",
        title: "超长上下文 256K (4.00 bpw)",
        desc: "k8v4 省显存混合 KV · 兼顾 4.00 bpw 精度与 256K 容量",
        matchToken: "4.000bpw",
        overrides: {
          kv: "k8v4", kv_resident: "0", max_context: 262144, max_running: 1,
          ple_io: "direct", vision: "dynamic", drafter: "",
          vram_reserve_mib: 350, ram_reserve_mib: 4096, checkpoint_pool_mib: 256,
        },
      },
    ];
  }

  // 10-14 GB tier & universal fallback
  return [
    {
      id: "t12_fast",
      title: "极速长上下文 128K (2.75 bpw)",
      desc: "12GB 显存甜点档 · int8 KV · 高显存命中 · 适合高频长对话",
      matchToken: "2.750bpw",
      overrides: {
        kv: "int8", kv_resident: "0", max_context: 131072, max_running: 1,
        ple_io: "direct", vision: "off", drafter: "",
        vram_reserve_mib: 350, ram_reserve_mib: 2048, checkpoint_pool_mib: 256,
      },
    },
    {
      id: "t12_bal",
      title: "均衡推荐 128K (3.00 bpw)",
      desc: "更高精度 + 流畅速度 · k8v4 省显存 KV · 128K 上下文 · 兼顾推理质量",
      matchToken: "3.000bpw",
      overrides: {
        kv: "k8v4", kv_resident: "0", max_context: 131072, max_running: 1,
        ple_io: "direct", vision: "dynamic", drafter: "",
        vram_reserve_mib: 350, ram_reserve_mib: lowRam ? 2048 : 3072, checkpoint_pool_mib: 256,
      },
    },
    {
      id: "t12_hq",
      title: "近无损高画质 128K (4.00 bpw)",
      desc: "KLD ~0.07 近原版 BF16 · 显存 + 内存协同 · 128K 上下文 · 建议 ≥32GB 内存",
      matchToken: "4.000bpw",
      overrides: {
        kv: "int8", kv_resident: "0", max_context: 131072, max_running: 1,
        ple_io: "direct", vision: "off", drafter: "",
        vram_reserve_mib: 350, ram_reserve_mib: lowRam ? 1536 : 2048, checkpoint_pool_mib: 256,
      },
    },
  ];
}

function estimateModelFit(sizeGib) {
  // Basalt packs contain ~10.7 GiB PLE table streamed from SSD via --ple-io direct
  const activeGib = Math.max(4, sizeGib - 10.73);
  const vramGib = lastHwSnap && lastHwSnap.vram_total_mib > 0 ? lastHwSnap.vram_total_mib / 1024 : 0;
  const ramGib = lastHwSnap ? lastHwSnap.ram_total_gb : 0;
  if (vramGib <= 0) return { cls: "fit-ram", text: "待识别硬件" };
  if (activeGib + 2.5 <= vramGib) return { cls: "fit-vram", text: "显存全驻 · 极速" };
  if (activeGib + 2.5 <= vramGib + Math.max(0, ramGib - 10)) return { cls: "fit-ram", text: "显存+内存协同" };
  return { cls: "fit-tight", text: "可能溢出 SSD" };
}

function deriveProviderName(modelPath) {
  const fname = (modelPath || "").split(/[\\/]/).pop() || "";
  const cleaned = fname.replace(/\.basalt$/i, "").replace(/-\d+(\.\d+)?bpw.*$/i, "");
  return cleaned || "Basalt-Local";
}

function buildBasaltPreviewJson(cfg) {
  const m = {
    model: cfg.model,
    alias: (cfg.alias || "qwen4-uncensored").trim(),
    gpu: /^\d+$/.test(String(cfg.gpu).trim()) ? Number(cfg.gpu) : cfg.gpu,
    kv: cfg.kv,
    "max-context": Number(cfg.max_context),
    "max-running": Number(cfg.max_running),
    "ple-io": cfg.ple_io,
    vision: cfg.vision,
    "vram-reserve-mib": Number(cfg.vram_reserve_mib),
    "ram-reserve-mib": Number(cfg.ram_reserve_mib),
    "checkpoint-pool-mib": Number(cfg.checkpoint_pool_mib),
  };
  const kr = String(cfg.kv_resident || "").trim();
  if (kr && kr !== "0") m["kv-resident"] = /^\d+$/.test(kr) ? Number(kr) : kr;
  if ((cfg.drafter || "").trim()) m.drafter = cfg.drafter.trim();
  if ((cfg.reasoning_effort || "").trim()) m["reasoning-effort"] = cfg.reasoning_effort.trim();
  if ((cfg.expert_profile_save || "").trim()) m["expert-profile-save"] = cfg.expert_profile_save.trim();
  if (cfg.extra_model_fields) {
    for (const [k, v] of Object.entries(cfg.extra_model_fields)) {
      if (!(k in m)) m[k] = v;
    }
  }
  const srv = { port: Number(cfg.port) };
  if (cfg.host && cfg.host.trim() && cfg.host.trim() !== "127.0.0.1") srv.host = cfg.host.trim();
  if (cfg.api_key && cfg.api_key.trim()) srv["api-key"] = cfg.api_key.trim();
  if (cfg.extra_server_fields) {
    for (const [k, v] of Object.entries(cfg.extra_server_fields)) {
      if (!(k in srv)) srv[k] = v;
    }
  }
  return { version: 2, models: [m], server: srv };
}

function getAgentOrigin() {
  const host = activeHostScope === "lan" && lanIp ? lanIp : "127.0.0.1";
  const port = serveCfg?.port || 8081;
  return `http://${host}:${port}`;
}

function getAgentBaseUrl(proto = activeProto) {
  const origin = getAgentOrigin();
  if (proto === "anthropic") return origin;
  return `${origin}/v1`;
}

function renderAgentHub() {
  if (!serveCfg || !appSettings) return;
  const alias = (serveCfg.alias || "local-model").trim();
  const pid = ($("agent-provider-id").value || appSettings.provider_id || "custom").trim() || "custom";
  const pname = $("agent-provider-name").value.trim() || appSettings.provider_name || deriveProviderName(serveCfg.model);
  if (!$("agent-provider-name").value.trim()) $("agent-provider-name").value = pname;
  if (!$("agent-provider-id").value.trim()) $("agent-provider-id").value = pid;

  $("pill-codex-model").textContent = alias;
  $("pill-dsh-model").textContent = alias;
  $("pill-claude-model").textContent = alias;
  $("agent-id-hint").innerHTML = `Agent 里按 <code>${pid}/${alias}</code> 选它的模型`;
  $("lan-tab-btn").textContent = `局域网 ${lanIp}`;

  const baseUrl = getAgentBaseUrl(activeProto);
  $("agent-base-url").value = baseUrl;
  const epMap = {
    openai: `${baseUrl}/chat/completions`,
    responses: `${baseUrl}/responses`,
    anthropic: `${baseUrl}/v1/messages`,
  };
  $("agent-endpoint-hint").textContent = `完整请求地址: ${epMap[activeProto]}`;

  const rawKey = (serveCfg.api_key || "").trim();
  const hasKey = rawKey.length > 0;
  $("agent-key-display").textContent = hasKey
    ? (keyRevealed ? rawKey : "•".repeat(Math.min(16, Math.max(8, rawKey.length))))
    : (keyRevealed ? "sk-local (未设密钥，任意值可用)" : "••••••••（免密钥）");
  $("agent-concurrency-lbl").textContent = `并发 ${serveCfg.max_running || 1}`;

  const running = engineStatus.state === "running";
  $("agent-key-dot").classList.toggle("on", running);
  $("agent-account-status").classList.toggle("on", running);
  $("agent-account-status").textContent = running ? "使用中" : "未启动";
  $("agent-live-badge").className = `badge ${running ? "badge-running" : engineStatus.state === "starting" ? "badge-starting" : "badge-idle"}`;
  $("agent-live-badge").textContent = running ? "服务在线" : engineStatus.state === "starting" ? "加载中..." : "未启动";

  // Render snippet
  const effKey = rawKey || "sk-local";
  const origin = getAgentOrigin();
  const codexEffort = ($("agent-codex-effort") && $("agent-codex-effort").value) || "xhigh";
  const snippets = {
    codex: `model_provider = "${pid}"\nmodel = "${pid}/${alias}"\nmodel_reasoning_effort = "${codexEffort}"\n\n[model_providers.${pid}]\nname = "${pname}"\nbase_url = "${origin}/v1"\nwire_api = "responses"\n\n[desktop]\nenabled-reasoning-efforts = ["low", "high", "xhigh", "none"]\n# Codex config.toml (~/.codex/config.toml)\n# 环境变量如需要可设: OPENAI_API_KEY=${effKey}`,
    json: JSON.stringify(
      {
        name: pname,
        id: pid,
        type: activeProto === "anthropic" ? "anthropic" : "openai",
        baseURL: baseUrl,
        apiKey: effKey,
        models: [alias],
      },
      null,
      2
    ),
    claude: `# PowerShell\n$env:ANTHROPIC_BASE_URL="${origin}"\n$env:ANTHROPIC_API_KEY="${effKey}"\n$env:ANTHROPIC_MODEL="${alias}"\nclaude`,
    python: `from openai import OpenAI\n\nclient = OpenAI(\n    base_url="${origin}/v1",\n    api_key="${effKey}",\n)\nresp = client.chat.completions.create(\n    model="${alias}",\n    messages=[{"role": "user", "content": "你好"}],\n)\nprint(resp.choices[0].message.content)`,
    curl: `curl ${origin}/v1/chat/completions \\\n  -H "Content-Type: application/json" \\\n  -H "Authorization: Bearer ${effKey}" \\\n  -d '{"model":"${alias}","messages":[{"role":"user","content":"你好"}],"max_tokens":128}'`,
  };
  $("agent-snippet-box").textContent = snippets[activeSnippet] || snippets.codex;
}

function renderHome() {
  if (!serveCfg) return;
  const fname = serveCfg.model.split(/[\\/]/).pop() || serveCfg.model;
  $("home-model-name").textContent = fname;
  const kvStr = serveCfg.kv + (serveCfg.kv_resident && serveCfg.kv_resident !== "0" ? ` (常驻 ${serveCfg.kv_resident})` : "");
  const draftStr = serveCfg.drafter || "自动 (dmtp)";
  const profStr = serveCfg.expert_profile_save ? "已启用画像" : "未启用画像";
  $("home-model-meta").textContent =
    `KV: ${kvStr}  ·  上下文: ${Number(serveCfg.max_context).toLocaleString()}  ·  PLE: ${serveCfg.ple_io}  ·  投机: ${draftStr}  ·  视觉: ${serveCfg.vision}  ·  ${profStr}`;
  const host = !serveCfg.host || serveCfg.host === "0.0.0.0" ? "127.0.0.1" : serveCfg.host;
  $("home-api-hint").textContent = `OpenAI / Responses / Anthropic 接口: http://${host}:${serveCfg.port}/v1   |   别名: ${serveCfg.alias}`;
  $("home-json-preview").textContent = JSON.stringify(buildBasaltPreviewJson(serveCfg), null, 2);

  const vramGiB = lastHwSnap && lastHwSnap.vram_total_mib > 0 ? lastHwSnap.vram_total_mib / 1024 : 0;
  const ramGiB = lastHwSnap ? lastHwSnap.ram_total_gb : 0;
  const gpuLabel = lastHwSnap && lastHwSnap.vram_total_mib > 0
    ? `${lastHwSnap.gpu_name} · ${Math.round(vramGiB)}GB + ${Math.round(ramGiB)}GB RAM`
    : "通用显存档位";
  $("presets-section-label").textContent = `智能硬件场景预设（已适配：${gpuLabel}）`;

  const grid = $("presets-grid");
  grid.innerHTML = "";
  for (const p of getSmartPresets(vramGiB, ramGiB)) {
    const found = localModels.some((m) => m.filename.toLowerCase().includes(p.matchToken.toLowerCase()));
    const card = document.createElement("div");
    card.className = "preset-card";
    card.innerHTML = `
      <div class="preset-title">${p.title}</div>
      <div class="preset-desc">${p.desc}</div>
      <div class="preset-foot">
        <span class="caption">${found ? "✅ 模型就绪" : "未检测到模型"}</span>
        <button class="btn btn-secondary btn-sm">应用预设</button>
      </div>
    `;
    card.querySelector("button").addEventListener("click", () => applyPreset(p));
    grid.appendChild(card);
  }

  // Custom presets
  const customs = appSettings?.custom_presets || [];
  $("custom-presets-wrap").classList.toggle("hidden", customs.length === 0);
  const cgrid = $("custom-presets-grid");
  cgrid.innerHTML = "";
  for (const cp of customs) {
    const card = document.createElement("div");
    card.className = "preset-card";
    const meta = `${cp.kv} · ${Math.round(cp.max_context / 1024)}K · ${(cp.model || "").split(/[\\/]/).pop()}`;
    card.innerHTML = `
      <div class="section-row">
        <div class="preset-title"></div>
        <button class="preset-del" title="删除此预设">删除</button>
      </div>
      <div class="preset-desc"></div>
      <div class="preset-foot">
        <span class="caption">${meta}</span>
        <button class="btn btn-secondary btn-sm apply-cp">应用</button>
      </div>
    `;
    card.querySelector(".preset-title").textContent = cp.title;
    card.querySelector(".preset-desc").textContent = cp.desc || "用户保存的自定义预设";
    card.querySelector(".preset-del").addEventListener("click", async () => {
      appSettings.custom_presets = await invoke("delete_custom_preset", { id: cp.id });
      renderHome();
      showToast("已删除预设", cp.title, "info", 1800);
    });
    card.querySelector(".apply-cp").addEventListener("click", () => applyCustomPreset(cp));
    cgrid.appendChild(card);
  }
}

function modelBasename(p) {
  return (p || "").split(/[\\/]/).pop() || "";
}

// 上栏「当前使用」胶囊：始终显示配置中实际生效的模型。
function updateCurrentModelDisplay() {
  const el = $("cfg-current-model");
  if (!el) return;
  const name = modelBasename(serveCfg?.model);
  el.textContent = "";
  el.append("当前使用 ");
  const span = document.createElement("span");
  span.className = "cm-name";
  span.textContent = name || "—（未配置模型）";
  el.append(span);
}

// 当列表中选中的模型与已保存（生效）的模型不一致时，提示需要保存才会真正切换。
function updateModelSwitchHint() {
  const hint = $("cfg-model-switch-hint");
  if (!hint) return;
  const active = modelBasename(serveCfg?.model);
  const selected = modelBasename($("cfg-model")?.value);
  if (active && selected && selected !== active) {
    hint.textContent = `列表中选中的「${selected}」尚未生效——点击行只会修改表单，需点击右上角「保存配置」或「保存并重启」才会真正切换模型。`;
    hint.classList.remove("hidden");
  } else {
    hint.classList.add("hidden");
  }
}

function renderModelsTable() {
  $("cfg-model-count").textContent = `共 ${localModels.length} 个模型`;
  const tbody = $("models-table").querySelector("tbody");
  tbody.innerHTML = "";
  const curName = (serveCfg?.model || "").split(/[\\/]/).pop()?.toLowerCase() || "";
  for (const m of localModels) {
    const fit = estimateModelFit(m.size_gib);
    const tr = document.createElement("tr");
    if (m.filename.toLowerCase() === curName) tr.classList.add("selected");
    const inUse = m.filename.toLowerCase() === curName;
    const armed = modelUninstallArmed === m.full_path;
    tr.innerHTML = `
      <td><div class="model-file-cell"><span class="model-file-name">${m.filename}</span>${inUse ? '<span class="badge badge-running">使用中</span>' : ""}</div></td>
      <td>${m.bpw_tag}</td>
      <td>${m.size_gib.toFixed(2)} GiB</td>
      <td><span class="fit-pill ${fit.cls}">${fit.text}</span></td>
      <td>${m.has_profile ? "已有 .prof" : "—"}</td>
      <td><button class="btn ${armed ? "btn-primary" : "btn-secondary"} btn-sm btn-uninstall-model">${armed ? (inUse ? "再次点击确认(配置在用)" : "再次点击确认") : "卸载"}</button></td>
    `;
    tr.addEventListener("click", () => {
      $("cfg-model").value = m.rel_path;
      tbody.querySelectorAll("tr").forEach((r) => r.classList.remove("selected"));
      tr.classList.add("selected");
      updateModelSwitchHint();
    });
    tr.querySelector(".btn-uninstall-model").addEventListener("click", async (ev) => {
      ev.stopPropagation();
      if (modelUninstallArmed !== m.full_path) {
        modelUninstallArmed = m.full_path;
        renderModelsTable();
        return;
      }
      await doUninstallModel(m.full_path);
    });
    tbody.appendChild(tr);
  }
  updateCurrentModelDisplay();
  updateModelSwitchHint();
  renderInstalledModels();
}

async function doUninstallModel(fullPath) {
  modelUninstallArmed = null;
  try {
    const msg = await invoke("uninstall_model", { path: fullPath });
    showToast("卸载完成", msg, "success", 4000);
  } catch (e) {
    showToast("卸载失败", String(e), "error", 5000);
  }
  try {
    localModels = await invoke("refresh_models");
    renderModelsTable();
    renderHome();
    renderAgentHub();
  } catch (e) {
    /* ignore */
  }
}

// 模型下载页：显示已安装模型与模型位置
function renderInstalledModels() {
  const table = $("dl-installed-table");
  if (!table) return;
  const tbody = table.querySelector("tbody");
  tbody.innerHTML = "";
  const baseDir = (appSettings?.basalt_dir || "").replace(/[\\/]+$/, "");
  const customDir = (appSettings?.models_dir || "").trim();
  const appDir = customDir || (baseDir ? baseDir + "\\models" : "");
  $("dl-installed-dir").textContent = `模型位置: ${appDir}`;
  const curName = (serveCfg?.model || "").split(/[\\/]/).pop()?.toLowerCase() || "";
  if (!localModels.length) {
    $("dl-installed-empty").textContent = "当前没有已安装的模型。";
    return;
  }
  $("dl-installed-empty").textContent = customDir
    ? `共 ${localModels.length} 个已安装模型（底座 models/ 与自定义模型目录 ${customDir} 合并显示）`
    : `共 ${localModels.length} 个已安装模型`;
  for (const m of localModels) {
    const inUse = m.filename.toLowerCase() === curName;
    const armed = modelUninstallArmed === m.full_path;
    const dir = (m.full_path || "").replace(/[\\/][^\\/]+$/, "");
    const tr = document.createElement("tr");
    tr.innerHTML = `
      <td>${m.filename}</td>
      <td>${m.size_gib.toFixed(2)} GiB</td>
      <td class="mono-text" title="${(m.full_path || "").replace(/"/g, "&quot;")}">${dir}</td>
      <td>${inUse ? "当前配置在用" : "已安装"}</td>
      <td><button class="btn ${armed ? "btn-primary" : "btn-secondary"} btn-sm btn-uninstall-model2">${armed ? (inUse ? "再次点击确认(配置在用)" : "再次点击确认") : "卸载"}</button></td>
    `;
    tr.querySelector(".btn-uninstall-model2").addEventListener("click", async (ev) => {
      ev.stopPropagation();
      if (modelUninstallArmed !== m.full_path) {
        modelUninstallArmed = m.full_path;
        renderModelsTable();
        return;
      }
      await doUninstallModel(m.full_path);
    });
    tbody.appendChild(tr);
  }
}

function populateConfigForm(cfg) {
  $("cfg-model").value = cfg.model || "";
  $("cfg-alias").value = cfg.alias || "qwen4-uncensored";
  $("cfg-kv").value = cfg.kv || "int8";
  $("cfg-kv-resident").value = cfg.kv_resident || "0";
  $("cfg-ctx").value = cfg.max_context || 131072;
  $("cfg-max-running").value = cfg.max_running || 1;
  $("cfg-ple-io").value = cfg.ple_io || "direct";
  $("cfg-drafter").value = cfg.drafter || "";
  $("cfg-vision").value = cfg.vision === "on" ? "dynamic" : (cfg.vision || "dynamic");
  $("cfg-effort").value = cfg.reasoning_effort || "";
  $("cfg-vram-res").value = cfg.vram_reserve_mib ?? 350;
  $("cfg-ram-res").value = cfg.ram_reserve_mib ?? 2048;
  $("cfg-ckpt").value = cfg.checkpoint_pool_mib ?? 256;
  const hasProf = Boolean((cfg.expert_profile_save || "").trim());
  $("cfg-prof-en").checked = hasProf;
  $("cfg-prof-path").value = cfg.expert_profile_save || "models/qwen4-uncensored.prof";
  $("cfg-prof-path").disabled = !hasProf;
  $("cfg-gpu").value = String(cfg.gpu ?? "0");
  $("cfg-host").value = cfg.host || "127.0.0.1";
  $("cfg-port").value = cfg.port || 8081;
  $("cfg-apikey").value = cfg.api_key || "";
}

function readConfigForm() {
  return {
    ...serveCfg,
    model: $("cfg-model").value.trim(),
    alias: $("cfg-alias").value.trim() || "qwen4-uncensored",
    gpu: $("cfg-gpu").value.trim() || "0",
    kv: $("cfg-kv").value,
    kv_resident: $("cfg-kv-resident").value.trim() || "0",
    max_context: Number($("cfg-ctx").value) || 131072,
    max_running: Number($("cfg-max-running").value) || 1,
    ple_io: $("cfg-ple-io").value,
    vision: $("cfg-vision").value,
    drafter: $("cfg-drafter").value,
    reasoning_effort: $("cfg-effort").value,
    vram_reserve_mib: Number($("cfg-vram-res").value) || 0,
    ram_reserve_mib: Number($("cfg-ram-res").value) || 0,
    checkpoint_pool_mib: Number($("cfg-ckpt").value) || 0,
    expert_profile_save: $("cfg-prof-en").checked ? $("cfg-prof-path").value.trim() : "",
    host: $("cfg-host").value.trim() || "127.0.0.1",
    port: Number($("cfg-port").value) || 8081,
    api_key: $("cfg-apikey").value.trim(),
  };
}

function renderEngineStatus(st) {
  engineStatus = st;
  const badge = $("home-state-badge");
  const launchBtn = $("btn-launch");
  const running = st.state === "running";
  const active = st.state === "running" || st.state === "starting";

  badge.className = "badge";
  if (st.state === "running") {
    badge.classList.add("badge-running");
    badge.textContent = "运行中";
    launchBtn.textContent = "停止服务";
    launchBtn.className = "btn btn-danger btn-lg";
    launchBtn.disabled = false;
  } else if (st.state === "starting") {
    badge.classList.add("badge-starting");
    badge.textContent = "加载模型中...";
    launchBtn.textContent = "中止启动";
    launchBtn.className = "btn btn-danger btn-lg";
    launchBtn.disabled = false;
  } else if (st.state === "stopping") {
    badge.classList.add("badge-idle");
    badge.textContent = "正在停止...";
    launchBtn.disabled = true;
  } else {
    badge.classList.add("badge-idle");
    badge.textContent = "已停止";
    launchBtn.textContent = "启动服务";
    launchBtn.className = "btn btn-primary btn-lg";
    launchBtn.disabled = false;
  }

  $("btn-webui").disabled = !running;
  $("btn-trim").disabled = !running;
  $("btn-clear-cache").disabled = !running;
  $("btn-con-webui").disabled = !running;
  $("btn-con-stop").disabled = !active;

  const h = String(Math.floor(st.uptime_secs / 3600)).padStart(2, "0");
  const m = String(Math.floor((st.uptime_secs % 3600) / 60)).padStart(2, "0");
  const s = String(st.uptime_secs % 60).padStart(2, "0");
  const zh = { stopped: "已停止", starting: "加载模型中", running: "运行中", stopping: "停止中" }[st.state] || st.state;
  $("console-status").textContent = `状态: ${zh}  |  PID: ${st.pid ?? "--"}  |  运行时长: ${h}:${m}:${s}`;
  renderAgentHub();
}

function updateBranchBadge() {
  const eff = resolveEffectiveBranch();
  if ($("set-branch-detect") && lastHwSnap) {
    const archZh = { blackwell: "Blackwell (RTX 50 系)", ada: "Ada Lovelace (RTX 40 系)", ampere: "Ampere (RTX 30 系)" }[lastHwSnap.gpu_arch] || "其他 / 通用";
    $("set-branch-detect").textContent = `已识别架构: ${archZh}  →  推荐分支: ${getBranchLabel(eff)}`;
  }
}

function renderHardware(snap) {
  lastHwSnap = snap;
  if (snap.vram_total_mib > 0) {
    const used = (snap.vram_used_mib / 1024).toFixed(1);
    const tot = (snap.vram_total_mib / 1024).toFixed(1);
    const pct = Math.min(100, Math.round((snap.vram_used_mib * 100) / snap.vram_total_mib));
    $("gpu-val").textContent = `${used} / ${tot} GiB`;
    $("gpu-bar").style.width = `${pct}%`;
    $("gpu-badge").textContent = `${snap.gpu_util}% · ${snap.gpu_temp}°C`;
    $("gpu-sub").textContent = `${snap.gpu_name} (驱动 ${snap.driver_ver})`;
  } else {
    $("gpu-val").textContent = "--";
    $("gpu-sub").textContent = snap.gpu_name;
  }

  $("ram-val").textContent = `${snap.ram_used_gb.toFixed(1)} / ${snap.ram_total_gb.toFixed(1)} GiB`;
  $("ram-bar").style.width = `${Math.min(100, Math.round(snap.ram_percent))}%`;
  $("ram-badge").textContent = `可用 ${snap.ram_free_gb.toFixed(1)} GiB`;
  $("ram-sub").textContent = `内存占用率 ${snap.ram_percent.toFixed(0)}%`;

  if (snap.disk_total_gb > 0) {
    const pctD = Math.min(100, Math.round(((snap.disk_total_gb - snap.disk_free_gb) * 100) / snap.disk_total_gb));
    $("disk-val").textContent = `剩余 ${snap.disk_free_gb.toFixed(1)} GiB`;
    $("disk-bar").style.width = `${pctD}%`;
    $("disk-badge").textContent = `${snap.disk_drive} 盘`;
    $("disk-sub").textContent = `总容量 ${snap.disk_total_gb.toFixed(0)} GiB (建议 NVMe SSD)`;
  }

  const tierKey = `${snap.gpu_name}_${Math.round(snap.vram_total_mib / 1024)}_${Math.round(snap.ram_total_gb)}`;
  if (tierKey !== lastPresetTierKey) {
    lastPresetTierKey = tierKey;
    renderHome();
    renderModelsTable();
    updateBranchBadge();
  }

  // Smart RAM warning: pre-launch check, or critical < 2.0 GiB while running
  const warn = $("home-ram-warning");
  const vramGiB = snap.vram_total_mib / 1024;
  if (engineStatus.state === "running" && snap.ram_free_gb < 1.8) {
    warn.textContent = `注意：当前系统剩余内存仅 ${snap.ram_free_gb.toFixed(1)} GiB，建议点击「实时日志 → 回收内存」或关闭部分后台程序以防卡顿。`;
    warn.classList.remove("hidden");
  } else if (
    engineStatus.state === "stopped" &&
    serveCfg &&
    serveCfg.model.toLowerCase().includes("4.000bpw") &&
    vramGiB < 20 &&
    snap.ram_free_gb < 15.0
  ) {
    warn.textContent = `提示：当前可用内存为 ${snap.ram_free_gb.toFixed(1)} GiB，启动 4.000bpw 建议先空出 16 GiB+ 内存以避免专家溢出到 SSD 降速。`;
    warn.classList.remove("hidden");
  } else {
    warn.classList.add("hidden");
  }
}

function renderHealth(h) {
  const pill = (label, ok) =>
    `<span class="health-pill ${ok ? "health-ok" : "health-bad"}">${ok ? "✓" : "✗"} ${label}</span>`;
  $("set-health-row").innerHTML =
    pill("bin/basalt.exe", h.exe) +
    pill("cublas64_13.dll", h.cublas) +
    pill(".venv", h.venv) +
    pill("serve/server.py", h.server_py) +
    pill("basalt_config.json", h.config);
}

function populateSettings(s, sysProxy) {
  $("set-basalt-dir").value = s.basalt_dir;
  $("base-deploy-dir").value = s.deploy_root || "";
  $("dl-models-dir").value = s.models_dir || "";
  const mirrorEp = s.hf_mirror || "";
  $("dl-mirror-input").value = mirrorEp || "https://huggingface.co";
  $("dl-mirror-preset").value =
    mirrorEp === "" ? "https://huggingface.co" : mirrorEp === "https://hf-mirror.com" ? "https://hf-mirror.com" : "custom";
  $("set-engine-branch").value = s.engine_branch || "auto";
  $("set-theme").value = s.theme_mode;
  $("set-mica").checked = Boolean(s.mica_enabled);
  $("set-auto-open").checked = Boolean(s.auto_open_webui);
  $("set-close-action").value = s.close_action || "ask";
  $("set-proxy-mode").value = s.proxy_mode;
  $("set-custom-proxy").value = s.custom_proxy;
  $("set-custom-proxy").disabled = s.proxy_mode !== "custom";
  $("set-sys-proxy-hint").textContent = `当前 Windows 系统代理: ${sysProxy || "未启用"}`;
  $("set-xet-conc").value = s.hf_xet_concurrency;
  $("set-xet-cache").value = s.hf_xet_cache_gb;
  $("agent-provider-id").value = s.provider_id || "custom";
  $("agent-provider-name").value = s.provider_name || deriveProviderName(serveCfg?.model);
  $("agent-codex-effort").value = s.codex_reasoning_effort || "xhigh";
  $("set-auto-check-update").checked = s.launcher_auto_check !== false;
  $("set-auto-popup-update").checked = Boolean(s.launcher_auto_popup);
  setMirrorSelectValue(s.gh_mirror_node || "auto");
  applyTheme(s.theme_mode, s.accent_color, s.mica_enabled);
  updateBranchBadge();
}

function mirrorOptionLabel(node) {
  const t = mirrorLatency[node.id];
  if (!t) return node.label;
  return t.ok ? `${node.label} — ${t.latency_ms}ms · ${Math.round(t.speed_kbps)} KB/s` : `${node.label} — 不可用`;
}

function updateMirrorLatencyHint() {
  const el = $("base-mirror-latency");
  if (!el) return;
  const t = mirrorLatency[$("base-mirror-node")?.value];
  el.textContent = !t ? "" : t.ok ? `延迟 ${t.latency_ms}ms · ${Math.round(t.speed_kbps)} KB/s` : "节点不可用";
}

function refreshMirrorSelects() {
  const opts = mirrorNodes
    .map((n) => `<option value="${n.id}" title="${n.desc || ""}">${mirrorOptionLabel(n)}</option>`)
    .join("");
  for (const id of ["set-gh-mirror", "base-mirror-node"]) {
    const sel = $(id);
    if (!sel) continue;
    const cur = sel.value;
    sel.innerHTML = opts;
    if (cur && Array.from(sel.options).some((o) => o.value === cur)) sel.value = cur;
    else setMirrorSelectValue(appSettings?.gh_mirror_node || "auto");
  }
  updateMirrorLatencyHint();
}

function setMirrorSelectValue(v) {
  for (const id of ["set-gh-mirror", "base-mirror-node"]) {
    const sel = $(id);
    if (!sel) continue;
    sel.value = Array.from(sel.options).some((o) => o.value === v) ? v : "auto";
  }
  updateMirrorLatencyHint();
}

async function loadMirrorNodes() {
  try {
    mirrorNodes = await invoke("list_gh_mirrors");
    refreshMirrorSelects();
  } catch (e) {
    /* 镜像节点列表获取失败时保持默认选项 */
  }
}

async function autoTestMirrors() {
  if (!mirrorNodes.length) return;
  try {
    const res = await invoke("test_gh_mirrors");
    for (const r of res) mirrorLatency[r.id] = r;
    refreshMirrorSelects();
  } catch (e) {
    /* 后台测速失败时静默忽略，节点保持无延迟显示 */
  }
}

async function runMirrorSpeedTest(btn) {
  if (btn) btn.disabled = true;
  const textEl = $("mirror-test-text");
  if (textEl) textEl.textContent = "正在并发测速全部节点...";
  try {
    const res = await invoke("test_gh_mirrors");
    for (const r of res) mirrorLatency[r.id] = r;
    if (textEl) {
      textEl.textContent = res
        .map((r) =>
          r.ok
            ? `${r.label}: ${r.latency_ms}ms · ${Math.round(r.speed_kbps)} KB/s`
            : `${r.label}: 不可用（${r.error}）`
        )
        .join("  |  ");
    }
    refreshMirrorSelects();
    const ok = res.filter((r) => r.ok);
    if (ok.length) {
      const best = ok.reduce((a, b) => (b.speed_kbps > a.speed_kbps ? b : a));
      $("set-gh-mirror").value = best.id;
      await saveSettingsNow();
      showToast("测速完成", `已选用最快节点: ${best.label} (${Math.round(best.speed_kbps)} KB/s · ${best.latency_ms}ms)`, "success", 4000);
    } else {
      showToast("测速失败", "所有镜像节点均不可用", "error", 4000);
    }
  } catch (e) {
    if (textEl) textEl.textContent = String(e);
    showToast("镜像测速失败", String(e), "error", 4000);
  } finally {
    if (btn) btn.disabled = false;
  }
}

// ===== 启动器自更新（顶层函数：refreshAfterDeploy 等顶层代码也会调用）=====
function showLauncherUpdateModal(info) {
  $("update-modal-title").textContent = `发现新版本 v${info.latest}`;
  $("update-modal-text").textContent = `当前版本 v${info.current} · 发布于 ${info.published_at}`;
  $("update-modal-notes").textContent = info.notes || "";
  $("update-modal").classList.remove("hidden");
}

async function checkLauncherUpdate(silent = false) {
  $("btn-launcher-update").disabled = true;
  $("launcher-update-text").textContent = "正在检查启动器更新...";
  try {
    const info = await invoke("check_launcher_update");
    launcherUpdate = info;
    $("launcher-version").textContent = `v${info.current}`;
    $("btn-launcher-install").disabled = !info.has_update;
    $("launcher-update-text").textContent = info.has_update
      ? `发现新版本 v${info.latest}（当前 v${info.current}，发布于 ${info.published_at}）`
      : `已是最新版本 v${info.current}`;
    if (!silent) {
      showToast(
        info.has_update ? "发现启动器新版本" : "启动器已是最新",
        info.has_update ? `v${info.latest}（当前 v${info.current}）` : `当前 v${info.current}`,
        info.has_update ? "info" : "success",
        4000
      );
    }
    return info;
  } catch (e) {
    $("launcher-update-text").textContent = String(e);
    if (!silent) showToast("检查启动器更新失败", String(e), "error", 5000);
    return null;
  } finally {
    $("btn-launcher-update").disabled = false;
  }
}

async function doInstallLauncherUpdate() {
  $("btn-launcher-install").disabled = true;
  $("update-modal-install").disabled = true;
  $("launcher-update-text").textContent = "正在下载新版本并准备重启...";
  $("launcher-update-progress-wrap").classList.remove("hidden");
  $("launcher-update-progress-bar").style.width = "0%";
  $("launcher-update-progress-text").textContent = "准备下载...";
  try {
    const msg = await invoke("install_launcher_update");
    showToast("启动器更新", msg, "success", 5000);
    $("launcher-update-text").textContent = msg;
    $("launcher-update-progress-wrap").classList.add("hidden");
    $("update-modal").classList.add("hidden");
    // If nothing was scheduled (e.g. already up to date), the app stays running: re-enable.
    if (/已是最新/.test(msg)) {
      $("btn-launcher-install").disabled = false;
      $("update-modal-install").disabled = false;
    }
  } catch (e) {
    $("launcher-update-text").textContent = String(e);
    $("launcher-update-progress-wrap").classList.add("hidden");
    showToast("启动器更新失败", String(e), "error", 6000);
    $("btn-launcher-install").disabled = false;
    $("update-modal-install").disabled = false;
  }
}

// 启动器更新下载进度条
function setupLauncherUpdateProgress() {
  listen("launcher-update-progress", (e) => {
    const p = e.payload;
    const wrap = $("launcher-update-progress-wrap");
    const bar = $("launcher-update-progress-bar");
    const txt = $("launcher-update-progress-text");
    if (!wrap || !p || !p.active) return;
    wrap.classList.remove("hidden");
    bar.style.width = `${Math.max(0, Math.min(100, Math.round(p.percent)))}%`;
    const mb = (p.downloaded / (1024 * 1024)).toFixed(1);
    const tot = p.total > 0 ? (p.total / (1024 * 1024)).toFixed(1) : "?";
    txt.textContent = `${p.node} · ${mb} / ${tot} MB · ${p.speed_mbs.toFixed(1)} MB/s`;
  });
}

async function applyPreset(preset) {
  const matched = localModels.find((m) => m.filename.toLowerCase().includes(preset.matchToken.toLowerCase()));
  serveCfg = { ...serveCfg, ...preset.overrides };
  if (matched) serveCfg.model = matched.rel_path;
  try {
    await invoke("save_serve_config", { cfg: serveCfg });
    populateConfigForm(serveCfg);
    renderModelsTable();
    renderHome();
    renderAgentHub();
    if (matched) {
      showToast(`已应用预设: ${preset.title}`, `已切换至 ${matched.filename}`, "success");
    } else {
      showToast(`已应用参数: ${preset.title}`, `尚未检测到含 ${preset.matchToken} 的模型文件`, "warn", 4000);
    }
  } catch (e) {
    showToast("应用预设失败", String(e), "error");
  }
}

async function applyCustomPreset(cp) {
  serveCfg = {
    ...serveCfg,
    model: cp.model || serveCfg.model,
    kv: cp.kv,
    kv_resident: cp.kv_resident,
    max_context: cp.max_context,
    max_running: cp.max_running,
    ple_io: cp.ple_io,
    vision: cp.vision,
    drafter: cp.drafter,
    reasoning_effort: cp.reasoning_effort,
    vram_reserve_mib: cp.vram_reserve_mib,
    ram_reserve_mib: cp.ram_reserve_mib,
    checkpoint_pool_mib: cp.checkpoint_pool_mib,
  };
  try {
    await invoke("save_serve_config", { cfg: serveCfg });
    populateConfigForm(serveCfg);
    renderModelsTable();
    renderHome();
    renderAgentHub();
    showToast("已应用自定义预设", cp.title, "success");
  } catch (e) {
    showToast("应用失败", String(e), "error");
  }
}

async function saveSettingsNow() {
  appSettings = {
    ...appSettings,
    basalt_dir: $("set-basalt-dir").value.trim(),
    engine_branch: $("set-engine-branch").value,
    theme_mode: $("set-theme").value,
    mica_enabled: $("set-mica").checked,
    auto_open_webui: $("set-auto-open").checked,
    close_action: $("set-close-action").value,
    proxy_mode: $("set-proxy-mode").value,
    custom_proxy: $("set-custom-proxy").value.trim(),
    hf_xet_concurrency: Number($("set-xet-conc").value) || 16,
    hf_xet_cache_gb: Number($("set-xet-cache").value) || 18,
    provider_id: $("agent-provider-id").value.trim() || "custom",
    provider_name: $("agent-provider-name").value.trim(),
    codex_reasoning_effort: $("agent-codex-effort").value || "xhigh",
    gh_mirror_node: $("set-gh-mirror").value || "auto",
    launcher_auto_check: $("set-auto-check-update").checked,
    launcher_auto_popup: $("set-auto-popup-update").checked,
  };
  $("set-custom-proxy").disabled = appSettings.proxy_mode !== "custom";
  setMirrorSelectValue(appSettings.gh_mirror_node || "auto");
  applyTheme(appSettings.theme_mode, appSettings.accent_color, appSettings.mica_enabled);
  updateBranchBadge();
  try {
    const health = await invoke("save_launcher_settings", { newSettings: appSettings });
    renderHealth(health);
  } catch (e) {
    showToast("保存设置失败", String(e), "error");
  }
}

async function bootstrap() {
  invoke("get_app_version")
    .then((v) => { const el = $("app-version-badge"); if (el) el.textContent = "v" + v; })
    .catch(() => {});
  const win = getCurrentWindow();
  $("win-min").addEventListener("click", () => win.minimize()); // 最小化到任务栏
  $("win-max").addEventListener("click", () => win.toggleMaximize());
  $("win-close").addEventListener("click", () => win.close());

  // Close-choice modal: Rust intercepts X per close_action and emits "close-requested" in ask mode
  const hideCloseModal = () => $("close-modal").classList.add("hidden");
  async function rememberCloseAction(action) {
    if ($("close-remember").checked) {
      appSettings = { ...appSettings, close_action: action };
      try { await invoke("set_close_action", { action }); } catch (e) { /* ignore */ }
    }
  }
  $("close-cancel").addEventListener("click", hideCloseModal);
  $("close-minimize").addEventListener("click", async () => {
    hideCloseModal();
    await rememberCloseAction("minimize");
    win.hide();
  });
  $("close-exit").addEventListener("click", async () => {
    hideCloseModal();
    await rememberCloseAction("exit");
    try { await invoke("exit_app"); } catch (e) { /* app is exiting */ }
  });
  listen("close-requested", () => $("close-modal").classList.remove("hidden"));
  setupLauncherUpdateProgress();
  $("nav-toggle-btn").addEventListener("click", () => $("sidebar").classList.toggle("collapsed"));
  document.querySelectorAll(".nav-item").forEach((btn) => {
    btn.addEventListener("click", () => switchPage(btn.dataset.page));
  });

  // Home actions
  $("btn-launch").addEventListener("click", async () => {
    if (engineStatus.state === "running" || engineStatus.state === "starting") {
      await invoke("stop_engine");
      return;
    }
    try {
      await invoke("start_engine", { cfg: serveCfg });
      showToast("正在启动 Basalt", "模型加载中，可在「实时日志」查看进度", "info");
    } catch (e) {
      showToast("启动失败", String(e), "error", 4500);
    }
  });
  $("btn-webui").addEventListener("click", () => invoke("open_external", { target: engineStatus.url }));
  $("btn-con-webui").addEventListener("click", () => invoke("open_external", { target: engineStatus.url }));
  $("btn-copy-api").addEventListener("click", () => {
    const host = !serveCfg.host || serveCfg.host === "0.0.0.0" ? "127.0.0.1" : serveCfg.host;
    copyText(`http://${host}:${serveCfg.port}/v1`, " API 地址");
  });
  $("btn-goto-config").addEventListener("click", () => switchPage("config"));
  $("btn-goto-agent").addEventListener("click", () => switchPage("agent"));

  // Custom preset modal
  $("btn-save-preset-home").addEventListener("click", () => {
    $("preset-modal-name").value = `${serveCfg.alias || "Basalt"} · ${Math.round(serveCfg.max_context / 1024)}K`;
    $("preset-modal-desc").value = "";
    $("preset-modal").classList.remove("hidden");
  });
  $("preset-modal-cancel").addEventListener("click", () => $("preset-modal").classList.add("hidden"));
  $("preset-modal-ok").addEventListener("click", async () => {
    const title = $("preset-modal-name").value.trim();
    if (!title) return showToast("请输入预设名称", "名称不能为空", "warn");
    const preset = {
      id: `cp_${Date.now()}`,
      title,
      desc: $("preset-modal-desc").value.trim(),
      model: serveCfg.model,
      kv: serveCfg.kv,
      kv_resident: serveCfg.kv_resident || "0",
      max_context: Number(serveCfg.max_context),
      max_running: Number(serveCfg.max_running),
      ple_io: serveCfg.ple_io,
      vision: serveCfg.vision,
      drafter: serveCfg.drafter || "",
      reasoning_effort: serveCfg.reasoning_effort || "",
      vram_reserve_mib: Number(serveCfg.vram_reserve_mib),
      ram_reserve_mib: Number(serveCfg.ram_reserve_mib),
      checkpoint_pool_mib: Number(serveCfg.checkpoint_pool_mib),
    };
    appSettings.custom_presets = await invoke("save_custom_preset", { preset });
    $("preset-modal").classList.add("hidden");
    renderHome();
    showToast("自定义预设已保存", title, "success");
  });

  // Agent Hub interactions
  $("agent-provider-name").addEventListener("input", () => renderAgentHub());
  $("agent-provider-name").addEventListener("change", saveSettingsNow);
  $("agent-provider-id").addEventListener("input", () => renderAgentHub());
  $("agent-provider-id").addEventListener("change", saveSettingsNow);
  $("agent-codex-effort").addEventListener("change", () => { renderAgentHub(); saveSettingsNow(); });

  $("btn-copy-name").addEventListener("click", () => copyText($("agent-provider-name").value.trim(), "名称"));
  $("btn-copy-full-model").addEventListener("click", () => {
    const pid = $("agent-provider-id").value.trim() || "custom";
    copyText(`${pid}/${serveCfg.alias}`, "完整模型名");
  });
  $("btn-copy-baseurl").addEventListener("click", () => copyText($("agent-base-url").value, " Base URL"));
  $("btn-copy-snippet").addEventListener("click", () => copyText($("agent-snippet-box").textContent, "配置模板"));
  $("btn-toggle-key").addEventListener("click", () => {
    keyRevealed = !keyRevealed;
    $("btn-toggle-key").textContent = keyRevealed ? "隐藏" : "显示";
    renderAgentHub();
  });
  $("btn-copy-key").addEventListener("click", () => copyText((serveCfg.api_key || "").trim() || "sk-local", "密钥"));
  $("btn-edit-key").addEventListener("click", () => {
    switchPage("config");
    setTimeout(() => $("cfg-apikey").focus(), 100);
  });

  $("pill-codex").addEventListener("click", () => {
    activeSnippet = "codex";
    document.querySelectorAll("#snippet-tabs .seg-tab").forEach((t) => t.classList.toggle("active", t.dataset.snip === "codex"));
    renderAgentHub();
    copyText(serveCfg.alias, " Codex 模型名");
  });
  $("pill-dsh").addEventListener("click", () => {
    activeSnippet = "json";
    document.querySelectorAll("#snippet-tabs .seg-tab").forEach((t) => t.classList.toggle("active", t.dataset.snip === "json"));
    renderAgentHub();
    copyText(serveCfg.alias, "模型名");
  });
  $("pill-claude").addEventListener("click", () => {
    activeSnippet = "claude";
    document.querySelectorAll("#snippet-tabs .seg-tab").forEach((t) => t.classList.toggle("active", t.dataset.snip === "claude"));
    renderAgentHub();
    copyText($("agent-snippet-box").textContent, " Claude Code 环境变量");
  });

  document.querySelectorAll("#protocol-tabs .seg-tab").forEach((tab) => {
    tab.addEventListener("click", () => {
      activeProto = tab.dataset.proto;
      document.querySelectorAll("#protocol-tabs .seg-tab").forEach((t) => t.classList.toggle("active", t === tab));
      renderAgentHub();
    });
  });
  document.querySelectorAll("#host-scope-tabs .seg-tab").forEach((tab) => {
    tab.addEventListener("click", () => {
      activeHostScope = tab.dataset.scope;
      document.querySelectorAll("#host-scope-tabs .seg-tab").forEach((t) => t.classList.toggle("active", t === tab));
      renderAgentHub();
    });
  });
  document.querySelectorAll("#snippet-tabs .seg-tab").forEach((tab) => {
    tab.addEventListener("click", () => {
      activeSnippet = tab.dataset.snip;
      document.querySelectorAll("#snippet-tabs .seg-tab").forEach((t) => t.classList.toggle("active", t === tab));
      renderAgentHub();
    });
  });

  $("btn-probe-proto").addEventListener("click", async () => {
    $("btn-probe-proto").disabled = true;
    $("btn-probe-proto").textContent = "检测中...";
    try {
      const res = await invoke("probe_agent_protocols", {
        baseUrl: getAgentOrigin(),
        apiKey: (serveCfg.api_key || "").trim(),
        preferredModel: $("agent-test-model").value.trim() || serveCfg.alias || "",
      });
      $("probe-results-card").classList.remove("hidden");
      const okCnt = res.checks.filter((c) => c.ok).length;
      $("probe-summary").textContent = `通过 ${okCnt} / ${res.checks.length} 项  |  模型: ${res.models.join(", ") || "无"}`;
      const grid = $("probe-grid");
      grid.innerHTML = "";
      for (const c of res.checks) {
        const div = document.createElement("div");
        div.className = `probe-item ${c.ok ? "ok" : "bad"}`;
        div.innerHTML = `
          <div class="probe-head"><span>${c.ok ? "✅" : "❌"} ${c.label}</span><span class="caption">${c.latency_ms} ms</span></div>
          <div class="probe-ep">${c.endpoint}</div>
          <div class="probe-detail"></div>
        `;
        div.querySelector(".probe-detail").textContent = c.detail;
        grid.appendChild(div);
      }
      showToast("协议检测完成", `通过 ${okCnt} / ${res.checks.length} 项`, okCnt >= 3 ? "success" : "warn");
    } catch (e) {
      showToast("检测失败", String(e), "error");
    } finally {
      $("btn-probe-proto").disabled = false;
      $("btn-probe-proto").textContent = "检测协议";
    }
  });

  $("btn-test-model").addEventListener("click", async () => {
    $("btn-test-model").disabled = true;
    $("btn-test-model").textContent = "测速中...";
    try {
      const res = await invoke("test_agent_model", {
        baseUrl: getAgentOrigin(),
        apiKey: (serveCfg.api_key || "").trim(),
        modelId: $("agent-test-model").value.trim() || serveCfg.alias || "",
        prompt: "用一句话介绍你自己。",
      });
      $("model-test-card").classList.remove("hidden");
      if (res.ok) {
        $("test-metrics-lbl").textContent = `模型: ${res.model}  |  TTFT: ${res.ttft_ms} ms  |  总耗时: ${res.total_ms} ms  |  输出: ${res.completion_tokens} tok  |  速度: ${res.tok_per_sec} tok/s`;
        $("test-reply-box").textContent = res.reply_preview || "（无文本输出）";
        showToast("模型测速成功", `TTFT ${res.ttft_ms} ms · ${res.tok_per_sec} tok/s`, "success");
      } else {
        $("test-metrics-lbl").textContent = `模型: ${res.model}  |  失败`;
        $("test-reply-box").textContent = res.error;
        showToast("模型测试失败", res.error, "error");
      }
    } catch (e) {
      showToast("测试失败", String(e), "error");
    } finally {
      $("btn-test-model").disabled = false;
      $("btn-test-model").textContent = "检测模型 / 测速";
    }
  });

  // Config actions
  $("cfg-model").addEventListener("input", updateModelSwitchHint);
  $("cfg-ctx-quick").addEventListener("change", (e) => {
    if (e.target.value) {
      $("cfg-ctx").value = e.target.value;
      e.target.value = "";
    }
  });
  $("cfg-prof-en").addEventListener("change", (e) => {
    $("cfg-prof-path").disabled = !e.target.checked;
  });
  $("btn-refresh-models").addEventListener("click", async () => {
    localModels = await invoke("refresh_models");
    renderModelsTable();
    renderHome();
    showToast("模型列表已刷新", `检测到 ${localModels.length} 个 .basalt 模型`, "info", 1800);
  });
  $("btn-open-models-dir").addEventListener("click", async () => {
    try { await invoke("open_models_folder"); } catch (e) { showToast("无法打开目录", String(e), "warn"); }
  });
  $("btn-export-cfg").addEventListener("click", async () => {
    const dest = await dialog.save({
      defaultPath: "basalt_config.json",
      filters: [{ name: "JSON", extensions: ["json"] }],
    });
    if (dest) {
      await invoke("export_serve_config", { path: dest, cfg: readConfigForm() });
      showToast("配置已导出", dest, "success");
    }
  });
  $("btn-import-cfg").addEventListener("click", async () => {
    const src = await dialog.open({
      filters: [{ name: "JSON", extensions: ["json"] }],
    });
    if (src) {
      try {
        serveCfg = await invoke("import_serve_config", { path: src });
        populateConfigForm(serveCfg);
        renderModelsTable();
        renderHome();
        renderAgentHub();
        showToast("配置已导入", src, "success");
      } catch (e) {
        showToast("导入失败", String(e), "error");
      }
    }
  });

  async function doSaveCfg(restart) {
    serveCfg = readConfigForm();
    if (!serveCfg.model) {
      showToast("配置无效", "请先选择一个 .basalt 模型", "error");
      return;
    }
    try {
      await invoke("save_serve_config", { cfg: serveCfg });
      renderHome();
      renderModelsTable();
      renderAgentHub();
      showToast("配置已保存", "已写入 basalt_config.json", "success", 2200);
      if (restart) {
        if (engineStatus.state === "running" || engineStatus.state === "starting") {
          await invoke("stop_engine");
          await new Promise((r) => setTimeout(r, 700));
        }
        await invoke("start_engine", { cfg: serveCfg });
      }
    } catch (e) {
      showToast("操作失败", String(e), "error");
    }
  }
  $("btn-save-cfg").addEventListener("click", () => doSaveCfg(false));
  $("btn-save-restart").addEventListener("click", () => doSaveCfg(true));

  // Console actions
  $("btn-clear-cache").addEventListener("click", async () => {
    try { showToast("KV 缓存已清空", await invoke("clear_engine_cache"), "success"); }
    catch (e) { showToast("清空失败", String(e), "warn"); }
  });
  $("btn-trim").addEventListener("click", async () => {
    try { showToast("内存回收完成", await invoke("trim_engine_memory"), "success"); }
    catch (e) { showToast("回收失败", String(e), "warn"); }
  });
  $("btn-con-restart").addEventListener("click", () => doSaveCfg(true));
  $("btn-con-stop").addEventListener("click", () => invoke("stop_engine"));
  $("btn-copy-log").addEventListener("click", () => copyText($("console-output").textContent, "日志"));
  $("btn-clear-log").addEventListener("click", () => {
    logLines = [];
    $("console-output").textContent = "";
  });

  // Download actions
  $("dl-preset-repo").addEventListener("change", (e) => {
    $("dl-repo-input").value = e.target.value;
  });
  async function loadDlFiles() {
    const repo = $("dl-repo-input").value.trim();
    const files = await invoke("list_hf_files", { repoId: repo });
      const tbody = $("dl-table").querySelector("tbody");
      tbody.innerHTML = "";
      dlRowInfo.clear();
      dlSizes.clear();
      for (const f of files) {
        const tr = document.createElement("tr");
        const partialGiB = (f.partial_bytes || 0) / (1024 * 1024 * 1024);
        tr.innerHTML = `
          <td><input type="checkbox" class="dl-chk" data-fn="${f.filename}" /></td>
          <td>${f.filename}</td>
          <td>${f.size_gib.toFixed(2)} GiB</td>
          <td><div class="row-prog"><div class="row-prog-fill"></div></div></td>
          <td><span class="dl-status-txt">${f.exists_local ? "✅ 已存在本地" : "未下载"}</span></td>
          <td>${!f.exists_local && partialGiB > 0.01 ? `<button class="btn btn-secondary btn-sm dl-del-btn">删除断点 ${partialGiB.toFixed(2)} GiB</button>` : ""}</td>
        `;
        dlSizes.set(f.filename, f.size_bytes || 0);
        const delBtn = tr.querySelector(".dl-del-btn");
        dlRowInfo.set(f.filename, {
          fill: tr.querySelector(".row-prog-fill"),
          status: tr.querySelector(".dl-status-txt"),
          del: delBtn,
        });
        if (delBtn) {
          delBtn.addEventListener("click", async (ev) => {
            ev.stopPropagation();
            delBtn.disabled = true;
            try {
              const freed = await invoke("delete_partial_download", { filename: f.filename });
              delBtn.remove();
              const info = dlRowInfo.get(f.filename);
              if (info) {
                info.fill.style.width = "0%";
                info.fill.classList.remove("done");
                info.status.textContent = "未下载";
              }
              showToast("断点已删除", `释放 ${(freed / (1024 * 1024 * 1024)).toFixed(2)} GiB 磁盘空间`, "success");
            } catch (e) {
              showToast("删除断点失败", String(e), "error");
              delBtn.disabled = false;
            }
          });
        }
        tr.addEventListener("click", (ev) => {
          if (ev.target.tagName !== "INPUT") {
            const c = tr.querySelector("input");
            c.checked = !c.checked;
          }
        });
        tbody.appendChild(tr);
      }
    $("btn-start-dl").disabled = files.length === 0 || dlActive;
    return files;
  }

  $("btn-fetch-repo").addEventListener("click", async () => {
    const repo = $("dl-repo-input").value.trim();
    $("btn-fetch-repo").disabled = true;
    $("dl-progress-bar").classList.remove("hidden");
    $("dl-status-text").textContent = `正在查询 ${repo} ...`;
    try {
      const files = await loadDlFiles();
      $("dl-status-text").textContent = `找到 ${files.length} 个 .basalt 模型文件（支持勾选多个并发拉取）`;
    } catch (e) {
      $("dl-status-text").textContent = String(e);
      showToast("拉取列表失败", String(e), "error");
    } finally {
      $("btn-fetch-repo").disabled = false;
      if (!dlActive) $("dl-progress-bar").classList.add("hidden");
    }
  });
  $("btn-start-dl").addEventListener("click", async () => {
    const chosen = Array.from(document.querySelectorAll(".dl-chk:checked")).map((c) => c.dataset.fn);
    if (chosen.length === 0) return showToast("未选择文件", "请先勾选至少一个 .basalt 模型文件", "warn");
    dlActive = true;
    $("btn-start-dl").disabled = true;
    $("btn-cancel-dl").disabled = false;
    $("dl-progress-bar").classList.remove("hidden");
    $("dl-progress-det").classList.add("hidden");
    for (const info of dlRowInfo.values()) {
      info.fill.style.width = "0%";
      info.fill.classList.remove("done");
    }
    try {
      await invoke("start_model_download", {
        repoId: $("dl-repo-input").value.trim(),
        filenames: chosen,
        sizes: chosen.map((n) => dlSizes.get(n) || 0),
      });
    } catch (e) {
      dlActive = false;
      $("btn-start-dl").disabled = false;
      $("btn-cancel-dl").disabled = true;
      $("dl-progress-bar").classList.add("hidden");
      showToast("启动下载失败", String(e), "error");
    }
  });
  $("btn-cancel-dl").addEventListener("click", async () => {
    $("btn-cancel-dl").disabled = true;
    $("dl-status-text").textContent = "正在取消下载...";
    await invoke("cancel_model_download");
  });

  // Settings actions
  $("btn-browse-dir").addEventListener("click", async () => {
    const picked = await dialog.open({ directory: true, defaultPath: $("set-basalt-dir").value });
    if (picked) {
      $("set-basalt-dir").value = picked;
      await applyBasaltDir();
    }
  });
  async function applyBasaltDir() {
    await saveSettingsNow();
    serveCfg = await invoke("load_serve_config");
    localModels = await invoke("refresh_models");
    populateConfigForm(serveCfg);
    renderModelsTable();
    renderHome();
    renderAgentHub();
    showToast("已更新引擎目录", appSettings.basalt_dir, "success");
  }
  $("btn-apply-dir").addEventListener("click", applyBasaltDir);
  $("set-engine-branch").addEventListener("change", saveSettingsNow);
  $("set-theme").addEventListener("change", saveSettingsNow);
  $("set-mica").addEventListener("change", saveSettingsNow);
  $("set-auto-open").addEventListener("change", saveSettingsNow);
  $("set-close-action").addEventListener("change", saveSettingsNow);
  $("set-proxy-mode").addEventListener("change", saveSettingsNow);
  $("set-custom-proxy").addEventListener("change", saveSettingsNow);
  $("set-xet-conc").addEventListener("change", saveSettingsNow);
  $("set-xet-cache").addEventListener("change", saveSettingsNow);
  $("set-gh-mirror").addEventListener("change", saveSettingsNow);
  $("base-mirror-node").addEventListener("change", async () => {
    $("set-gh-mirror").value = $("base-mirror-node").value;
    await saveSettingsNow();
    const sel = $("base-mirror-node");
    showToast("下载节点已切换", sel.selectedOptions[0]?.textContent || sel.value, "info", 2500);
    updateMirrorLatencyHint();
  });
  $("set-auto-check-update").addEventListener("change", saveSettingsNow);
  $("set-auto-popup-update").addEventListener("change", saveSettingsNow);

  // ===== 启动器自更新 & 镜像测速 =====
  $("btn-launcher-update").addEventListener("click", async () => {
    const info = await checkLauncherUpdate(false);
    if (info?.has_update && appSettings.launcher_auto_popup) showLauncherUpdateModal(info);
  });
  $("btn-launcher-install").addEventListener("click", doInstallLauncherUpdate);
  $("btn-open-project").addEventListener("click", () => {
    invoke("open_external", { target: "https://github.com/Iridescent10-art/DM-Basalt-Launcher" }).catch(
      (e) => showToast("打开项目页面失败", String(e), "error")
    );
  });
  $("update-modal-install").addEventListener("click", doInstallLauncherUpdate);
  $("update-modal-later").addEventListener("click", () => $("update-modal").classList.add("hidden"));
  $("update-modal-open").addEventListener("click", () => {
    if (launcherUpdate?.html_url) invoke("open_external", { target: launcherUpdate.html_url });
  });
  $("btn-test-mirrors").addEventListener("click", () => runMirrorSpeedTest($("btn-test-mirrors")));
  $("btn-test-mirrors-base").addEventListener("click", () => runMirrorSpeedTest($("btn-test-mirrors-base")));
  document.querySelectorAll(".swatch").forEach((sw) => {
    sw.addEventListener("click", () => {
      appSettings.accent_color = sw.dataset.color;
      saveSettingsNow();
    });
  });

  $("btn-check-upd").addEventListener("click", async () => {
    const branch = resolveEffectiveBranch();
    $("btn-check-upd").disabled = true;
    $("set-upd-text").textContent = `正在查询 ${getBranchLabel(branch)} 最新 Release...`;
    try {
      const rel = await invoke("check_update", { branch });
      latestReleaseUrl = rel.html_url;
      $("set-upd-text").textContent =
        `[${rel.label} · ${rel.repo}] 最新版本：${rel.tag}（发布于 ${rel.published_at}）  |  Windows 包：${rel.win_asset_name || "见发布页"}`;
      showToast("检查更新完成", `${rel.label} 最新版本: ${rel.tag}`, "info");
    } catch (e) {
      $("set-upd-text").textContent = String(e);
      showToast("检查更新失败", String(e), "error");
    } finally {
      $("btn-check-upd").disabled = false;
    }
  });
  $("btn-open-rel").addEventListener("click", () => invoke("open_external", { target: latestReleaseUrl }));

  // 一键原地更新当前底座到所选分支的最新版（保留目录 / 配置 / 模型 / venv）
  $("btn-update-base-now").addEventListener("click", async () => {
    const branch = resolveEffectiveBranch();
    const btn = $("btn-update-base-now");
    btn.disabled = true;
    $("set-upd-text").textContent = `正在原地更新 ${getBranchLabel(branch)} 底座到最新版...（详细日志见「模型下载」页）`;
    try {
      const rep = await invoke("update_base_in_place", { branch });
      $("set-upd-text").textContent = rep.message;
      showToast("底座更新完成", rep.message, "success", 6000);
      try {
        await refreshAfterDeploy();
      } catch (e) {
        console.error("refresh after base update failed:", e);
      }
    } catch (e) {
      const msg = String(e);
      $("set-upd-text").textContent = "底座更新失败: " + msg;
      showToast("底座更新失败", msg, "error", 6000);
    } finally {
      btn.disabled = false;
    }
  });

  // Events
  await listen("hw-snapshot", (e) => renderHardware(e.payload));
  await listen("engine-status", (e) => {
    const prev = engineStatus.state;
    renderEngineStatus(e.payload);
    if (prev !== "running" && e.payload.state === "running") {
      showToast("Basalt 服务已就绪", `服务监听在 ${e.payload.url}`, "success", 3500);
    }
  });

  // 启动台引擎指标轮询（与浮窗同源 /metrics）
  function fmtHM(n) {
    if (n == null) return "—";
    const a = Math.abs(n);
    if (a >= 1e9) return (n / 1e9).toFixed(1) + "B";
    if (a >= 1e6) return (n / 1e6).toFixed(1) + "M";
    if (a >= 1e3) return (n / 1e3).toFixed(1) + "K";
    return String(Math.round(n));
  }
  function fmtUptimeHM(s) {
    if (s == null) return "—";
    const m = Math.floor(s / 60);
    const sec = Math.floor(s % 60);
    return m > 0 ? m + "m " + sec + "s" : sec + "s";
  }
  function renderHomeEngineMetrics(m) {
    const el = $("home-engine-metrics");
    if (!el) return;
    const live = m && m.live;
    const t = m && m.totals;
    const eng = m && m.engine;
    const reqs = (m && m.requests) || [];
    let tok = null;
    if (live && live.tok_s != null) tok = live.tok_s;
    else if (reqs[0] && reqs[0].decode_tok_s != null) tok = reqs[0].decode_tok_s;
    let pfill = null;
    if (live && live.prefill_tok_s_mean != null) pfill = live.prefill_tok_s_mean;
    else if (t && t.prompt_ms > 0 && t.prompt > t.reused) pfill = (t.prompt - t.reused) / (t.prompt_ms / 1000);
    else if (reqs[0] && reqs[0].prompt_ms > 0) pfill = reqs[0].prompt_tokens / (reqs[0].prompt_ms / 1000);
    const decs = reqs.slice(0, 12).filter((r) => r.decode_tok_s != null).map((r) => r.decode_tok_s);
    const tiles = [
      [tok != null ? tok.toFixed(0) + " tok/s" : "—", "解码速度 tok/s"],
      [t && t.prompt > 0 ? ((t.reused / t.prompt) * 100).toFixed(1) + "%" : "—", "前缀缓存命中率"],
      [t ? fmtHM(t.requests) : "—", "累计请求"],
      [engineStatus.state === "running" ? fmtUptimeHM(engineStatus.uptime_secs) : "—", "运行时长"],
      [live && live.slots ? live.slots.active + " / " + live.slots.total : "—", "活跃槽位"],
      [decs.length ? (decs.reduce((a, b) => a + b, 0) / decs.length).toFixed(0) + " tok/s" : "—", "平均解码 tok/s"],
      [pfill != null ? pfill.toFixed(0) + " tok/s" : "—", "预填充 tok/s"],
      [t ? fmtHM(t.prompt) : "—", "提示词 token 累计"],
      [t ? fmtHM(t.reused) : "—", "缓存复用 token"],
      [live && live.kv && live.kv.capacity_tokens ? fmtHM(live.kv.used_tokens) + " / " + fmtHM(live.kv.capacity_tokens) : "—", "KV 上下文"],
      [eng && eng.engine ? "v" + eng.engine + " · " + (eng.kv || "—") : "—", "引擎版本 / KV 精度"],
    ];
    el.innerHTML = tiles
      .map(([v, k]) => '<div class="home-metric"><div class="v">' + v + '</div><div class="k">' + k + "</div></div>")
      .join("");
  }
  setInterval(async () => {
    try {
      engineStatus = await invoke("engine_status");
    } catch (e) {
      /* 保留上次状态 */
    }
    try {
      renderHomeEngineMetrics(await invoke("engine_metrics", { url: engineStatus.url }));
    } catch (e) {
      /* 引擎未启动时保留当前显示 */
    }
  }, 2000);
  await listen("engine-log", (e) => {
    const line = String(e.payload);
    const kw = $("log-filter").value.trim().toLowerCase();
    if (kw && !line.toLowerCase().includes(kw)) return;
    logLines.push(line);
    if (logLines.length > 3000) logLines.shift();
    const out = $("console-output");
    out.textContent = logLines.join("\n");
    if ($("log-autoscroll").checked) out.scrollTop = out.scrollHeight;
  });
  await listen("dl-log", (e) => {
    const el = $("dl-log");
    el.textContent += (el.textContent ? "\n" : "") + String(e.payload);
    el.scrollTop = el.scrollHeight;
  });
  await listen("dl-progress", (e) => {
    const p = e.payload || {};
    $("dl-status-text").textContent = p.text;
    const files = Array.isArray(p.files) ? p.files : [];
    if (files.length || (p.percent || 0) > 0) {
      $("dl-progress-bar").classList.add("hidden");
      $("dl-progress-det").classList.remove("hidden");
      $("dl-progress-fill").style.width =
        Math.min(100, Math.max(0, p.percent || 0)).toFixed(1) + "%";
    }
    for (const f of files) {
      const info = dlRowInfo.get(f.filename);
      if (!info) continue;
      const pct = Math.min(100, Math.max(0, f.percent || 0));
      info.fill.style.width = pct.toFixed(1) + "%";
      info.fill.classList.toggle("done", f.state === "exists" || pct >= 99.9);
      info.status.textContent =
        f.state === "exists"
          ? "✅ 已存在本地"
          : f.state === "downloading"
            ? `下载中 ${pct.toFixed(0)}%`
            : "排队中";
      // 文件完成后隐藏残留的「删除断点」按钮
      if (f.state === "exists" && info.del) {
        info.del.remove();
        info.del = null;
      }
    }
  });
  await listen("dl-finished", async (e) => {
    dlActive = false;
    $("btn-start-dl").disabled = false;
    $("btn-cancel-dl").disabled = true;
    $("dl-progress-bar").classList.add("hidden");
    $("dl-progress-det").classList.add("hidden");
    if (e.payload.ok) {
      for (const info of dlRowInfo.values()) {
        info.fill.style.width = "100%";
        info.fill.classList.add("done");
        info.status.textContent = "✅ 已存在本地";
        if (info.del) {
          info.del.remove();
          info.del = null;
        }
      }
    }
    $("dl-status-text").textContent = e.payload.message;
    // 无论取消还是完成，重新拉取列表：更新断点占用、显示/隐藏「删除断点」按钮、重置行状态
    try {
      await loadDlFiles();
    } catch (e) {
      /* 刷新失败不影响主流程 */
    }
    showToast(e.payload.ok ? "下载完成" : "下载结束", e.payload.message, e.payload.ok ? "success" : "warn", 4000);
    if (e.payload.ok) {
      localModels = await invoke("refresh_models");
      renderModelsTable();
      renderHome();
    }
  });

  // ===== 一键部署底座 (引擎运行时) =====
  function resolveBaseBranch() {
    let branch = $("base-branch").value;
    if (branch === "auto") {
      const arch = lastHwSnap?.gpu_arch || "other";
      branch = arch === "blackwell" ? "official" : arch === "ampere" ? "ampere" : "ada";
    }
    return branch;
  }
  async function loadBaseVersions() {
    const branch = resolveBaseBranch();
    const sel = $("base-version");
    const prev = sel.value;
    sel.innerHTML = '<option value="">最新版 (latest)</option>';
    $("base-version-hint").textContent = "正在获取版本列表...";
    try {
      const list = await invoke("list_base_releases", { branch });
      for (const r of list) {
        const opt = document.createElement("option");
        opt.value = r.tag;
        opt.textContent = `${r.tag}${r.prerelease ? " (预发布)" : ""} · ${r.published_at}`;
        sel.appendChild(opt);
      }
      sel.value = list.some((r) => r.tag === prev) ? prev : "";
      $("base-version-hint").textContent = `共 ${list.length} 个可安装版本`;
    } catch (e) {
      $("base-version-hint").textContent = String(e);
      showToast("获取版本列表失败", String(e), "error", 4000);
    }
  }
  $("btn-list-versions").addEventListener("click", loadBaseVersions);
  $("base-branch").addEventListener("change", () => {
    $("base-version").innerHTML = '<option value="">最新版 (latest)</option>';
    $("base-version-hint").textContent = "";
    renderBasesTable();
  });
  $("base-version").addEventListener("change", renderBasesTable);
  $("btn-deploy-base").addEventListener("click", async () => {
    const branch = resolveBaseBranch();
    const customRoot = $("base-deploy-dir").value.trim();
    const tag = $("base-version").value || "";
    $("btn-deploy-base").disabled = true;
    $("btn-cancel-base").disabled = false;
    $("base-progress-bar").classList.remove("hidden");
    $("base-log").textContent = "";
    $("base-status-text").textContent = `正在部署 ${getBranchLabel(branch)} 底座...`;
    try {
      const rep = await invoke("deploy_base", { branch, customRoot, tag });
      $("base-status-text").textContent = rep.message;
      showToast("底座部署完成", rep.message, "success", 5000);
      try {
        await refreshAfterDeploy();
      } catch (e) {
        console.error("refresh after deploy failed:", e);
      }
    } catch (e) {
      const msg = String(e);
      $("base-status-text").textContent = msg;
      showToast("底座部署失败", msg, "error", 6000);
    } finally {
      $("btn-deploy-base").disabled = false;
      $("btn-cancel-base").disabled = true;
      $("base-progress-bar").classList.add("hidden");
    }
  });
  $("btn-cancel-base").addEventListener("click", () => {
    $("base-status-text").textContent = "正在取消部署...";
    invoke("cancel_base_deploy");
  });
  listen("base-log", (e) => {
    const el = $("base-log");
    el.textContent += (el.textContent ? "\n" : "") + String(e.payload);
    el.scrollTop = el.scrollHeight;
  });
  listen("base-progress", (e) => {
    $("base-status-text").textContent = e.payload.text;
  });
  $("btn-scan-bases").addEventListener("click", scanEngineBases);

  // ===== 自定义路径：底座部署根目录 / 模型保存目录 =====
  async function persistPaths(patch) {
    appSettings = { ...appSettings, ...patch };
    try {
      await invoke("save_launcher_settings", { newSettings: appSettings });
    } catch (e) {
      showToast("保存路径失败", String(e), "error");
    }
  }
  $("btn-browse-deploy-dir").addEventListener("click", async () => {
    const picked = await dialog.open({ directory: true, defaultPath: $("base-deploy-dir").value || appSettings.basalt_dir || "" });
    if (!picked) return;
    $("base-deploy-dir").value = picked;
    await persistPaths({ deploy_root: picked });
    showToast("已更新部署根目录", picked, "success", 2500);
  });
  $("base-deploy-dir").addEventListener("change", async () => {
    await persistPaths({ deploy_root: $("base-deploy-dir").value.trim() });
  });
  async function applyModelsDir() {
    const v = $("dl-models-dir").value.trim();
    await persistPaths({ models_dir: v });
    try {
      localModels = await invoke("refresh_models");
      renderModelsTable();
      $("dl-status-text").textContent = v
        ? `模型保存目录: ${v}（下载将保存到此目录，模型列表已合并显示）`
        : `模型保存目录: ${appSettings.basalt_dir}\\models（默认）`;
      showToast("已更新模型保存目录", v || "恢复默认 models/ 目录", "success", 2500);
    } catch (e) {
      showToast("刷新模型列表失败", String(e), "error");
    }
  }
  $("btn-browse-models-dir").addEventListener("click", async () => {
    const picked = await dialog.open({ directory: true, defaultPath: $("dl-models-dir").value || appSettings.basalt_dir || "" });
    if (!picked) return;
    $("dl-models-dir").value = picked;
    await applyModelsDir();
  });
  $("dl-models-dir").addEventListener("change", applyModelsDir);

  // ===== 下载镜像源 / 打开原生页面 =====
  async function persistMirror(v) {
    await persistPaths({ hf_mirror: v });
    $("dl-status-text").textContent = `镜像源已更新为 ${v || "https://huggingface.co"}，重新「拉取文件列表」后生效`;
    showToast("已更新下载镜像源", v || "https://huggingface.co", "success", 2200);
  }
  $("dl-mirror-preset").addEventListener("change", async () => {
    const v = $("dl-mirror-preset").value;
    if (v === "custom") {
      $("dl-mirror-input").focus();
      return;
    }
    $("dl-mirror-input").value = v;
    await persistMirror(v === "https://huggingface.co" ? "" : v);
  });
  $("dl-mirror-input").addEventListener("change", async () => {
    let v = $("dl-mirror-input").value.trim().replace(/\/+$/, "");
    if (v === "https://huggingface.co") v = "";
    $("dl-mirror-preset").value =
      v === "" ? "https://huggingface.co" : v === "https://hf-mirror.com" ? "https://hf-mirror.com" : "custom";
    await persistMirror(v);
  });
  $("btn-open-repo").addEventListener("click", async () => {
    const repo = $("dl-repo-input").value.trim();
    if (!repo) {
      showToast("未填写仓库", "请先填写 Hugging Face 仓库 ID", "warn");
      return;
    }
    try {
      await invoke("open_external", { target: `https://huggingface.co/${repo}` });
    } catch (e) {
      showToast("打开失败", String(e), "error");
    }
  });
  $("btn-open-base-rel").addEventListener("click", async () => {
    let branch = $("base-branch").value;
    if (branch === "auto") {
      const arch = lastHwSnap?.gpu_arch || "other";
      branch = arch === "blackwell" ? "official" : arch === "ampere" ? "ampere" : "ada";
    }
    const meta = branchesMeta.find((b) => b.id === branch);
    const repo = meta?.repo || "KurrynDev13/Basalt-Ada";
    try {
      await invoke("open_external", { target: `https://github.com/${repo}/releases` });
    } catch (e) {
      showToast("打开失败", String(e), "error");
    }
  });
  $("btn-open-models-dir2").addEventListener("click", async () => {
    try {
      await invoke("open_models_folder");
    } catch (e) {
      showToast("打开目录失败", String(e), "error");
    }
  });

  // Initial load
  const bundle = await invoke("get_init_bundle");
  appSettings = bundle.settings;
  serveCfg = bundle.serve_cfg;
  localModels = bundle.models;
  branchesMeta = bundle.branches || [];
  lanIp = bundle.lan_ip || "127.0.0.1";
  populateSettings(appSettings, bundle.system_proxy);
  $("base-branch").value = appSettings.engine_branch || "auto";
  renderHealth(bundle.health);
  populateConfigForm(serveCfg);
  renderModelsTable();
  renderHome();
  renderEngineStatus(bundle.engine_status);
  renderAgentHub();
  await scanEngineBases();
  await loadMirrorNodes();
  if (appSettings.launcher_auto_check !== false) {
    checkLauncherUpdate(true).then((info) => {
      if (info?.has_update) {
        showToast("发现启动器新版本", `v${info.latest}（当前 v${info.current}）`, "info", 5000);
        if (appSettings.launcher_auto_popup) showLauncherUpdateModal(info);
      }
    });
  }
}

bootstrap().catch((err) => {
  console.error(err);
  showToast("初始化异常", String(err), "error", 6000);
});
