use serde::Serialize;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Serialize)]
pub struct ProtocolCheckItem {
    pub id: String,
    pub label: String,
    pub endpoint: String,
    pub ok: bool,
    pub status: u16,
    pub latency_ms: u64,
    pub detail: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct ProtocolProbeResult {
    pub base_url: String,
    pub models: Vec<String>,
    pub checks: Vec<ProtocolCheckItem>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ModelTestResult {
    pub ok: bool,
    pub model: String,
    pub ttft_ms: u64,
    pub total_ms: u64,
    pub completion_tokens: u64,
    pub tok_per_sec: f64,
    pub reply_preview: String,
    pub error: String,
}

fn normalize_origin(raw: &str) -> String {
    let mut s = raw.trim().trim_end_matches('/').to_string();
    if s.ends_with("/v1") {
        s.truncate(s.len() - 3);
    }
    s
}

pub async fn probe_protocols(
    base_url: String,
    api_key: String,
    preferred_model: String,
) -> Result<ProtocolProbeResult, String> {
    let origin = normalize_origin(&base_url);
    if origin.is_empty() {
        return Err("Base URL 不能为空".to_string());
    }

    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(12))
        .build()
        .map_err(|e| e.to_string())?;

    let mut checks = Vec::new();
    let mut discovered_models: Vec<String> = Vec::new();

    // 1. GET /health
    {
        let ep = format!("{}/health", origin);
        let t0 = Instant::now();
        match client.get(&ep).send().await {
            Ok(resp) => {
                let code = resp.status().as_u16();
                let ms = t0.elapsed().as_millis() as u64;
                let ok = resp.status().is_success();
                checks.push(ProtocolCheckItem {
                    id: "health".into(),
                    label: "服务健康检查".into(),
                    endpoint: "/health".into(),
                    ok,
                    status: code,
                    latency_ms: ms,
                    detail: if ok {
                        "服务在线".into()
                    } else {
                        format!("HTTP {}", code)
                    },
                });
            }
            Err(e) => {
                checks.push(ProtocolCheckItem {
                    id: "health".into(),
                    label: "服务健康检查".into(),
                    endpoint: "/health".into(),
                    ok: false,
                    status: 0,
                    latency_ms: t0.elapsed().as_millis() as u64,
                    detail: format!("连接失败: {}", e),
                });
                return Ok(ProtocolProbeResult {
                    base_url: origin,
                    models: discovered_models,
                    checks,
                });
            }
        }
    }

    // 2. GET /v1/models
    {
        let ep = format!("{}/v1/models", origin);
        let mut req = client.get(&ep);
        if !api_key.trim().is_empty() {
            req = req.bearer_auth(api_key.trim());
        }
        let t0 = Instant::now();
        match req.send().await {
            Ok(resp) => {
                let code = resp.status().as_u16();
                let ms = t0.elapsed().as_millis() as u64;
                let ok = resp.status().is_success();
                let mut detail = format!("HTTP {}", code);
                if ok {
                    if let Ok(json) = resp.json::<serde_json::Value>().await {
                        if let Some(arr) = json.get("data").and_then(|v| v.as_array()) {
                            for item in arr {
                                if let Some(id) = item.get("id").and_then(|v| v.as_str()) {
                                    discovered_models.push(id.to_string());
                                }
                            }
                        }
                    }
                    detail = if discovered_models.is_empty() {
                        "已响应（列表为空）".into()
                    } else {
                        format!("发现模型: {}", discovered_models.join(", "))
                    };
                }
                checks.push(ProtocolCheckItem {
                    id: "models".into(),
                    label: "模型列表接口".into(),
                    endpoint: "/v1/models".into(),
                    ok,
                    status: code,
                    latency_ms: ms,
                    detail,
                });
            }
            Err(e) => checks.push(ProtocolCheckItem {
                id: "models".into(),
                label: "模型列表接口".into(),
                endpoint: "/v1/models".into(),
                ok: false,
                status: 0,
                latency_ms: t0.elapsed().as_millis() as u64,
                detail: format!("{}", e),
            }),
        }
    }

    let model_id = if !preferred_model.trim().is_empty() {
        preferred_model.trim().to_string()
    } else {
        discovered_models
            .first()
            .cloned()
            .unwrap_or_else(|| "default".to_string())
    };

    // 3. POST /v1/chat/completions (OpenAI compatible)
    {
        let ep = format!("{}/v1/chat/completions", origin);
        let body = serde_json::json!({
            "model": model_id,
            "messages": [{"role": "user", "content": "hi"}],
            "max_tokens": 1,
            "stream": false
        });
        let mut req = client.post(&ep).json(&body);
        if !api_key.trim().is_empty() {
            req = req.bearer_auth(api_key.trim());
        }
        let t0 = Instant::now();
        match req.send().await {
            Ok(resp) => {
                let code = resp.status().as_u16();
                let ms = t0.elapsed().as_millis() as u64;
                let ok = resp.status().is_success();
                checks.push(ProtocolCheckItem {
                    id: "openai_chat".into(),
                    label: "OpenAI 兼容".into(),
                    endpoint: "/v1/chat/completions".into(),
                    ok,
                    status: code,
                    latency_ms: ms,
                    detail: if ok {
                        "可用".into()
                    } else {
                        format!("HTTP {}", code)
                    },
                });
            }
            Err(e) => checks.push(ProtocolCheckItem {
                id: "openai_chat".into(),
                label: "OpenAI 兼容".into(),
                endpoint: "/v1/chat/completions".into(),
                ok: false,
                status: 0,
                latency_ms: t0.elapsed().as_millis() as u64,
                detail: format!("{}", e),
            }),
        }
    }

    // 4. POST /v1/responses (OpenAI Responses API)
    {
        let ep = format!("{}/v1/responses", origin);
        let body = serde_json::json!({
            "model": model_id,
            "input": "hi",
            "max_output_tokens": 1,
            "stream": false
        });
        let mut req = client.post(&ep).json(&body);
        if !api_key.trim().is_empty() {
            req = req.bearer_auth(api_key.trim());
        }
        let t0 = Instant::now();
        match req.send().await {
            Ok(resp) => {
                let code = resp.status().as_u16();
                let ms = t0.elapsed().as_millis() as u64;
                let ok = resp.status().is_success();
                checks.push(ProtocolCheckItem {
                    id: "openai_responses".into(),
                    label: "OpenAI Responses".into(),
                    endpoint: "/v1/responses".into(),
                    ok,
                    status: code,
                    latency_ms: ms,
                    detail: if ok {
                        "可用 (Codex 原生)".into()
                    } else {
                        format!("HTTP {}", code)
                    },
                });
            }
            Err(e) => checks.push(ProtocolCheckItem {
                id: "openai_responses".into(),
                label: "OpenAI Responses".into(),
                endpoint: "/v1/responses".into(),
                ok: false,
                status: 0,
                latency_ms: t0.elapsed().as_millis() as u64,
                detail: format!("{}", e),
            }),
        }
    }

    // 5. POST /v1/messages (Anthropic compatible)
    {
        let ep = format!("{}/v1/messages", origin);
        let body = serde_json::json!({
            "model": model_id,
            "messages": [{"role": "user", "content": "hi"}],
            "max_tokens": 1,
            "stream": false
        });
        let mut req = client
            .post(&ep)
            .header("anthropic-version", "2023-06-01")
            .json(&body);
        if !api_key.trim().is_empty() {
            req = req.header("x-api-key", api_key.trim());
        }
        let t0 = Instant::now();
        match req.send().await {
            Ok(resp) => {
                let code = resp.status().as_u16();
                let ms = t0.elapsed().as_millis() as u64;
                let ok = resp.status().is_success();
                checks.push(ProtocolCheckItem {
                    id: "anthropic".into(),
                    label: "Anthropic 兼容".into(),
                    endpoint: "/v1/messages".into(),
                    ok,
                    status: code,
                    latency_ms: ms,
                    detail: if ok {
                        "可用 (Claude Code 原生)".into()
                    } else {
                        format!("HTTP {}", code)
                    },
                });
            }
            Err(e) => checks.push(ProtocolCheckItem {
                id: "anthropic".into(),
                label: "Anthropic 兼容".into(),
                endpoint: "/v1/messages".into(),
                ok: false,
                status: 0,
                latency_ms: t0.elapsed().as_millis() as u64,
                detail: format!("{}", e),
            }),
        }
    }

    Ok(ProtocolProbeResult {
        base_url: origin,
        models: discovered_models,
        checks,
    })
}

pub async fn test_model_chat(
    base_url: String,
    api_key: String,
    model_id: String,
    prompt: String,
) -> ModelTestResult {
    let origin = normalize_origin(&base_url);
    let client = match reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(60))
        .build()
    {
        Ok(c) => c,
        Err(e) => {
            return ModelTestResult {
                ok: false,
                model: model_id,
                ttft_ms: 0,
                total_ms: 0,
                completion_tokens: 0,
                tok_per_sec: 0.0,
                reply_preview: String::new(),
                error: e.to_string(),
            }
        }
    };

    let target_model = if model_id.trim().is_empty() {
        let mut req = client.get(format!("{}/v1/models", origin));
        if !api_key.trim().is_empty() {
            req = req.bearer_auth(api_key.trim());
        }
        let mut found = None;
        if let Ok(r) = req.send().await {
            if r.status().is_success() {
                if let Ok(j) = r.json::<serde_json::Value>().await {
                    found = j
                        .get("data")
                        .and_then(|v| v.as_array())
                        .and_then(|a| a.first())
                        .and_then(|item| item.get("id"))
                        .and_then(|v| v.as_str())
                        .map(|s| s.to_string());
                }
            }
        }
        found.unwrap_or_else(|| "default".to_string())
    } else {
        model_id.trim().to_string()
    };

    let user_prompt = if prompt.trim().is_empty() {
        "用一句话介绍你自己。".to_string()
    } else {
        prompt.trim().to_string()
    };

    let body = serde_json::json!({
        "model": target_model,
        "messages": [{"role": "user", "content": user_prompt}],
        "max_tokens": 128,
        "stream": true,
        "stream_options": {"include_usage": true}
    });

    let mut req = client
        .post(format!("{}/v1/chat/completions", origin))
        .json(&body);
    if !api_key.trim().is_empty() {
        req = req.bearer_auth(api_key.trim());
    }

    let t0 = Instant::now();
    let mut resp = match req.send().await {
        Ok(r) => r,
        Err(e) => {
            return ModelTestResult {
                ok: false,
                model: target_model,
                ttft_ms: 0,
                total_ms: t0.elapsed().as_millis() as u64,
                completion_tokens: 0,
                tok_per_sec: 0.0,
                reply_preview: String::new(),
                error: format!("请求失败: {}", e),
            }
        }
    };

    if !resp.status().is_success() {
        let code = resp.status().as_u16();
        let txt = resp.text().await.unwrap_or_default();
        return ModelTestResult {
            ok: false,
            model: target_model,
            ttft_ms: 0,
            total_ms: t0.elapsed().as_millis() as u64,
            completion_tokens: 0,
            tok_per_sec: 0.0,
            reply_preview: String::new(),
            error: format!("HTTP {} {}", code, txt.chars().take(160).collect::<String>()),
        };
    }

    let mut ttft_ms: Option<u64> = None;
    let mut reply = String::new();
    let mut reasoning_seen = false;
    let mut usage_tokens: u64 = 0;
    let mut chunk_count: u64 = 0;
    let mut buf = String::new();

    while let Ok(Some(bytes)) = resp.chunk().await {
        buf.push_str(&String::from_utf8_lossy(&bytes));
        while let Some(pos) = buf.find('\n') {
            let line = buf[..pos].trim().to_string();
            buf = buf[pos + 1..].to_string();
            if !line.starts_with("data:") {
                continue;
            }
            let payload = line[5..].trim();
            if payload == "[DONE]" {
                continue;
            }
            if let Ok(json) = serde_json::from_str::<serde_json::Value>(payload) {
                if let Some(u) = json
                    .get("usage")
                    .and_then(|u| u.get("completion_tokens"))
                    .and_then(|v| v.as_u64())
                {
                    usage_tokens = u;
                }
                if let Some(delta) = json
                    .get("choices")
                    .and_then(|c| c.as_array())
                    .and_then(|a| a.first())
                    .and_then(|x| x.get("delta"))
                {
                    let c = delta.get("content").and_then(|v| v.as_str()).unwrap_or("");
                    let r = delta
                        .get("reasoning_content")
                        .and_then(|v| v.as_str())
                        .unwrap_or("");
                    if !c.is_empty() || !r.is_empty() {
                        if ttft_ms.is_none() {
                            ttft_ms = Some(t0.elapsed().as_millis() as u64);
                        }
                        chunk_count += 1;
                    }
                    if !r.is_empty() {
                        reasoning_seen = true;
                    }
                    if !c.is_empty() && reply.chars().count() < 240 {
                        reply.push_str(c);
                    }
                }
            }
        }
    }

    let total_ms = t0.elapsed().as_millis() as u64;
    let tokens = if usage_tokens > 0 {
        usage_tokens
    } else {
        chunk_count
    };
    let ttft = ttft_ms.unwrap_or(total_ms);
    let decode_secs = (total_ms.saturating_sub(ttft) as f64) / 1000.0;
    let tps = if tokens > 1 && decode_secs > 0.02 {
        (tokens.saturating_sub(1) as f64) / decode_secs
    } else if tokens > 0 && total_ms > 0 {
        (tokens as f64) / (total_ms as f64 / 1000.0)
    } else {
        0.0
    };

    let preview = if reply.trim().is_empty() && reasoning_seen {
        "（模型在思考阶段用完了 max_tokens，但接口响应正常）".to_string()
    } else {
        reply.trim().to_string()
    };

    ModelTestResult {
        ok: true,
        model: target_model,
        ttft_ms: ttft,
        total_ms,
        completion_tokens: tokens,
        tok_per_sec: (tps * 10.0).round() / 10.0,
        reply_preview: preview,
        error: String::new(),
    }
}
