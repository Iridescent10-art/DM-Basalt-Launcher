 use serde_json::{json, Value};
 use std::fs;
 use std::path::Path;

 /// Client-facing capabilities propagated to Codex (magpie-models.json + config.toml)
 /// and dsh (settings.yaml) so that "set once in the launcher" takes effect everywhere.
 #[derive(Debug, Clone)]
 pub struct ClientCapabilities {
     pub vision_enabled: bool,
     pub reasoning_levels: Vec<String>,
     pub default_effort: String,
     pub model_alias: String,
     pub provider_id: String,
 }

 /// Canonical reasoning levels exposed by the model side (serve.server /v1/models).
 pub fn model_reasoning_levels() -> Vec<String> {
     vec![
         "none".to_string(),
         "low".to_string(),
         "high".to_string(),
         "xhigh".to_string(),
     ]
 }

 /// Pick the default effort: prefer the global Codex effort, then the per-model
 /// effort, then a sane fallback. Always normalized to a supported level.
 pub fn resolve_default_effort(codex_effort: &str, model_effort: &str) -> String {
     let levels = model_reasoning_levels();
     let candidate = if !codex_effort.trim().is_empty() {
         codex_effort.trim()
     } else if !model_effort.trim().is_empty() {
         model_effort.trim()
     } else {
         "high"
     };
     normalize_effort(candidate, &levels)
 }

 /// Normalize an arbitrary effort string (e.g. "ultra", "max") to a supported level.
 fn normalize_effort(effort: &str, levels: &[String]) -> String {
     let e = effort.trim();
     if levels.iter().any(|l| l == e) {
         return e.to_string();
     }
     let mapped = match e.to_lowercase().as_str() {
         "ultra" | "max" | "xhigh" | "extra" => "xhigh",
         "medium" | "mid" => "high",
         "minimal" | "off" | "disabled" | "" => "none",
         "low" => "low",
         "high" => "high",
         _ => "high",
     };
     if levels.iter().any(|l| l == mapped) {
         mapped.to_string()
     } else {
         levels.last().cloned().unwrap_or_else(|| "high".to_string())
     }
 }

 /// Sync every installed client config. Returns human-readable log lines for the UI.
 /// Best-effort: a missing file simply produces no log line and never fails the save.
 pub fn sync_all(caps: &ClientCapabilities) -> Vec<String> {
     let home = match std::env::var("USERPROFILE") {
         Ok(h) if !h.is_empty() => h,
        _ => return Vec::new(),
     };
    sync_all_with_home(&home, caps)
}

/// Same as [`sync_all`] but with an explicit home directory (for tests / custom installs).
pub fn sync_all_with_home(home: &str, caps: &ClientCapabilities) -> Vec<String> {
    let mut log = Vec::new();
     if let Some(msg) = sync_magpie_models(&home, caps) {
         log.push(msg);
     }
     if let Some(msg) = sync_codex_config_toml(&home, caps) {
         log.push(msg);
     }
     if let Some(msg) = sync_dsh_settings(&home, caps) {
         log.push(msg);
     }
     log
 }

 /// Codex model catalog: input_modalities / supported_reasoning_levels / default_reasoning_level.
 fn sync_magpie_models(home: &str, caps: &ClientCapabilities) -> Option<String> {
     let path = Path::new(home).join(".codex").join("magpie-models.json");
     let text = fs::read_to_string(&path).ok()?;
     let mut val: Value = serde_json::from_str(&text).ok()?;
     let models = val.get_mut("models")?.as_array_mut()?;

     let full_slug = format!("{}/{}", caps.provider_id, caps.model_alias);
     let alias_suffix = format!("/{}", caps.model_alias);
     let mut mods = vec![json!("text")];
     if caps.vision_enabled {
         mods.push(json!("image"));
     }
     let levels: Vec<Value> = caps
         .reasoning_levels
         .iter()
         .map(|e| json!({ "effort": e, "description": "" }))
         .collect();

     let mut updated = false;
     for m in models.iter_mut() {
         let slug = m.get("slug").and_then(|v| v.as_str()).unwrap_or("");
         if slug == full_slug || slug == caps.model_alias || slug.ends_with(&alias_suffix) {
             m["input_modalities"] = Value::Array(mods.clone());
             m["supported_reasoning_levels"] = Value::Array(levels.clone());
             m["default_reasoning_level"] = json!(caps.default_effort);
             updated = true;
         }
     }
     if !updated {
         return None;
     }
     let out = serde_json::to_string_pretty(&val).ok()?;
     fs::write(&path, format!("{}\n", out)).ok()?;
     Some("已同步 Codex 模型目录 (magpie-models.json)".to_string())
 }

 /// Magpie gateway upstream key: keep provider keys in sync with the engine API key so
 /// Codex/dsh requests routed through magpie don't 401 once the engine enforces auth.
 pub fn sync_magpie_provider_key(home: &str, port: u16, api_key: &str) -> Option<String> {
     let key = api_key.trim();
     if key.is_empty() {
         return None;
     }
     let path = Path::new(home)
         .join(".config")
         .join("magpie")
         .join("providers.json");
     let text = fs::read_to_string(&path).ok()?;
     let mut val: Value = serde_json::from_str(&text).ok()?;
     let providers = val.get_mut("providers")?.as_array_mut()?;
     let suffix = format!(":{}", port);
     let mut updated = false;
     for p in providers.iter_mut() {
         let chat = p.get("chat").and_then(|v| v.as_str()).unwrap_or("");
         let local = chat.contains("127.0.0.1") || chat.contains("localhost");
         if !local {
             continue;
         }
         let hits_port = match chat.rfind(&suffix) {
             Some(i) => {
                 let rest = &chat[i + suffix.len()..];
                 rest.is_empty() || rest.starts_with('/')
             }
             None => false,
         };
         if hits_port && p.get("key").and_then(|v| v.as_str()) != Some(key) {
             p["key"] = json!(key);
             updated = true;
         }
     }
     if !updated {
         return None;
     }
     let out = serde_json::to_string_pretty(&val).ok()?;
     fs::write(&path, format!("{}\n", out)).ok()?;
     Some("已同步 Magpie 上游 API 密钥".to_string())
 }

 /// Codex config.toml: top-level model_reasoning_effort + [desktop] enabled-reasoning-efforts.
 /// Line-based edit preserves comments and unrelated sections.
 fn sync_codex_config_toml(home: &str, caps: &ClientCapabilities) -> Option<String> {
     let path = Path::new(home).join(".codex").join("config.toml");
     let text = fs::read_to_string(&path).ok()?;
     let efforts_array = format!(
         "[{}]",
         caps.reasoning_levels
             .iter()
             .map(|e| format!("\"{}\"", e))
             .collect::<Vec<_>>()
             .join(", ")
     );

     let mut out: Vec<String> = Vec::new();
     let mut section = String::new();
     let mut changed_effort = false;
     let mut changed_levels = false;

     for line in text.lines() {
         let trimmed = line.trim();
         if trimmed.starts_with('[') && trimmed.ends_with(']') {
             section = trimmed.trim_matches(|c| c == '[' || c == ']').to_string();
             out.push(line.to_string());
             continue;
         }
         let t = line.trim_start();
         let indent = &line[..line.len() - t.len()];
         if section.is_empty() && t.starts_with("model_reasoning_effort") && t.contains('=') {
             out.push(format!(
                 "{}model_reasoning_effort = \"{}\"",
                 indent, caps.default_effort
             ));
             changed_effort = true;
         } else if section == "desktop"
             && t.starts_with("enabled-reasoning-efforts")
             && t.contains('=')
         {
             out.push(format!(
                 "{}enabled-reasoning-efforts = {}",
                 indent, efforts_array
             ));
             changed_levels = true;
         } else {
             out.push(line.to_string());
         }
     }
     if !changed_effort && !changed_levels {
         return None;
     }
     fs::write(&path, format!("{}\n", out.join("\n"))).ok()?;
     Some("已同步 Codex 默认配置 (config.toml)".to_string())
 }

 /// dsh settings.yaml: per-model `input: [...]` and the `reasoningEfforts:` mapping block.
 fn sync_dsh_settings(home: &str, caps: &ClientCapabilities) -> Option<String> {
     let path = Path::new(home).join(".dsh").join("settings.yaml");
     let text = fs::read_to_string(&path).ok()?;
     let input_val = if caps.vision_enabled {
         "[text, image]"
     } else {
         "[text]"
     };

     let lines: Vec<&str> = text.lines().collect();
     let mut out: Vec<String> = Vec::new();
     let mut i = 0;
     let mut changed_input = false;
     let mut changed_efforts = false;

     while i < lines.len() {
         let line = lines[i];
         let t = line.trim_start();
         let indent = &line[..line.len() - t.len()];

         if t.starts_with("input:") && t.contains('[') && t.contains("text") {
             out.push(format!("{}input: {}", indent, input_val));
             changed_input = true;
             i += 1;
         } else if t.starts_with("reasoningEfforts:") {
             out.push(format!("{}reasoningEfforts:", indent));
             let child_indent = format!("{}  ", indent);
             for lvl in &caps.reasoning_levels {
                 let label = if lvl == "none" { "\"off\"" } else { lvl.as_str() };
                 out.push(format!("{}{}: {}", child_indent, label, lvl));
             }
             let mut j = i + 1;
             while j < lines.len() {
                 let nl = lines[j];
                 let nt = nl.trim_start();
                 if nt.is_empty() {
                     j += 1;
                     continue;
                 }
                 if nl.len() - nt.len() > indent.len() {
                     j += 1;
                 } else {
                     break;
                 }
             }
             i = j;
             changed_efforts = true;
         } else {
             out.push(line.to_string());
             i += 1;
         }
     }
     if !changed_input && !changed_efforts {
         return None;
     }
     fs::write(&path, format!("{}\n", out.join("\n"))).ok()?;
     Some("已同步 dsh 配置 (settings.yaml)".to_string())
 }

#[cfg(test)]
mod tests {
    use super::*;

    fn write(p: &Path, s: &str) {
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, s).unwrap();
    }

    #[test]
    fn sync_updates_all_three_files() {
        let dir = std::env::temp_dir().join("basalt_client_sync_test");
        let _ = fs::remove_dir_all(&dir);

        write(
            &dir.join(".codex/magpie-models.json"),
            r#"{"models":[{"slug":"custom/qwen4-uncensored","input_modalities":["text"],"supported_reasoning_levels":[{"effort":"low"}],"default_reasoning_level":"low"}]}"#,
        );
        write(
            &dir.join(".codex/config.toml"),
            "# keep me\nmodel_reasoning_effort = \"low\"\n[desktop]\nenabled-reasoning-efforts = [\"low\"]\n",
        );
        write(
            &dir.join(".dsh/settings.yaml"),
            "llm-pi-ai:\n  providers:\n    magpie:\n      models:\n        - id: custom/qwen4-uncensored\n          input: [text]\n          reasoningEfforts:\n            \"off\": none\n          compat:\n            supportsReasoningEffort: true\n",
        );

        let caps = ClientCapabilities {
            vision_enabled: true,
            reasoning_levels: model_reasoning_levels(),
            default_effort: "xhigh".into(),
            model_alias: "qwen4-uncensored".into(),
            provider_id: "custom".into(),
        };
        let log = sync_all_with_home(dir.to_str().unwrap(), &caps);
        assert_eq!(log.len(), 3, "should sync all three files: {:?}", log);

        let mj: Value =
            serde_json::from_str(&fs::read_to_string(dir.join(".codex/magpie-models.json")).unwrap())
                .unwrap();
        let m = &mj["models"][0];
        assert_eq!(m["input_modalities"], json!(["text", "image"]));
        assert_eq!(m["default_reasoning_level"], json!("xhigh"));
        assert_eq!(m["supported_reasoning_levels"][0]["effort"], json!("none"));
        assert_eq!(m["supported_reasoning_levels"][3]["effort"], json!("xhigh"));

        let toml = fs::read_to_string(dir.join(".codex/config.toml")).unwrap();
        assert!(toml.contains("# keep me"), "comment lost:\n{}", toml);
        assert!(
            toml.contains("model_reasoning_effort = \"xhigh\""),
            "{}",
            toml
        );
        assert!(
            toml.contains("enabled-reasoning-efforts = [\"none\", \"low\", \"high\", \"xhigh\"]"),
            "{}",
            toml
        );

        let yaml = fs::read_to_string(dir.join(".dsh/settings.yaml")).unwrap();
        assert!(yaml.contains("input: [text, image]"), "{}", yaml);
        assert!(yaml.contains("\"off\": none"), "{}", yaml);
        assert!(yaml.contains("xhigh: xhigh"), "{}", yaml);
        assert!(
            yaml.contains("supportsReasoningEffort: true"),
            "compat block lost:\n{}",
            yaml
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn vision_off_drops_image() {
        let dir = std::env::temp_dir().join("basalt_client_sync_test_off");
        let _ = fs::remove_dir_all(&dir);
        write(
            &dir.join(".codex/magpie-models.json"),
            r#"{"models":[{"slug":"custom/qwen4-uncensored","input_modalities":["text","image"]}]}"#,
        );
        write(
            &dir.join(".dsh/settings.yaml"),
            "        - id: custom/qwen4-uncensored\n          input: [text, image]\n",
        );
        let caps = ClientCapabilities {
            vision_enabled: false,
            reasoning_levels: model_reasoning_levels(),
            default_effort: "high".into(),
            model_alias: "qwen4-uncensored".into(),
            provider_id: "custom".into(),
        };
        sync_all_with_home(dir.to_str().unwrap(), &caps);
        let mj: Value =
            serde_json::from_str(&fs::read_to_string(dir.join(".codex/magpie-models.json")).unwrap())
                .unwrap();
        assert_eq!(mj["models"][0]["input_modalities"], json!(["text"]));
        let yaml = fs::read_to_string(dir.join(".dsh/settings.yaml")).unwrap();
        assert!(yaml.contains("input: [text]"), "{}", yaml);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn normalizes_ultra_to_xhigh() {
        let levels = model_reasoning_levels();
        assert_eq!(normalize_effort("ultra", &levels), "xhigh");
        assert_eq!(normalize_effort("max", &levels), "xhigh");
        assert_eq!(normalize_effort("high", &levels), "high");
        assert_eq!(normalize_effort("", &levels), "none");
    }
}
