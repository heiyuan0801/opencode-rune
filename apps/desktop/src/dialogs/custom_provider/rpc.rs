use opencode_kit::client::Server;
use opencode_kit::integration::location_query;
use opencode_kit::wire_error::{WireError, WireKind};
use serde_json::{Value, json};

use super::{CustomProviderItem, MutationResult, Protocol};

const RPC_UNAVAILABLE: &str = "自定义 OpenAI 插件正在初始化或尚未加载，请点击「重新加载」重试（若持续出现请重启 WeiLai）。";

fn is_rpc_unavailable(error: &WireError) -> bool {
    let lower = error.kind.to_string().to_ascii_lowercase();
    error.status() == Some(404)
        || lower.contains("rpc is unavailable")
        || (lower.contains("not found") && lower.contains("custom-openai"))
}

fn friendly_rpc_error(method: &str, error: &WireError) -> String {
    // The transport error can contain the workspace path and an echo of the request body.
    match &error.kind {
        WireKind::Tls(_) => "无法建立安全连接，请检查服务地址与证书".into(),
        WireKind::Unreachable(_) => "无法连接当前服务，请检查网络和服务状态".into(),
        WireKind::Status { status: 401 | 403, .. } => "当前服务拒绝访问，请检查连接与权限".into(),
        WireKind::Status { status: 429, .. } => "请求过于频繁，请稍后再试".into(),
        _ if matches!(method, "save" | "remove") && !error.failed_for_sure() => {
            "尚未确认配置是否已更新，请点击「重新加载」核对后再操作".into()
        }
        WireKind::TimedOut => "请求超时，请检查连接后重试".into(),
        WireKind::Status { status, .. } => format!("供应商服务请求失败（HTTP {status}），请检查配置和插件版本"),
        _ => "供应商服务暂时不可用，请检查连接后重试".into(),
    }
}

fn parse_provider_items(arr: &[Value]) -> Vec<CustomProviderItem> {
    arr.iter()
        .filter_map(|v| {
            let id = v["id"].as_str()?.to_owned();
            let name = v["name"].as_str()?.to_owned();
            let base_url = v["baseURL"].as_str()?.to_owned();
            let has_key = v["hasKey"].as_bool().unwrap_or(false);
            let masked_key = v["maskedKey"].as_str().unwrap_or("").to_owned();
            let manual_models = v["manualModels"]
                .as_array()
                .map(|m| m.iter().filter_map(|s| s.as_str().map(str::to_owned)).collect())
                .unwrap_or_default();
            let model_count = v["modelCount"].as_u64().unwrap_or(0) as usize;
            let error = v["error"].as_str().filter(|s| !s.is_empty()).map(str::to_owned);
            let count = |key: &str| v[key].as_array().map_or(0, Vec::len);
            let revision = v["revision"].as_str().map(str::to_owned);
            let source = v["discovery"].as_str().map(|state| {
                if state == "loading" {
                    return "正在读取模型目录…".to_owned();
                }
                format!(
                    "远端发现 {} · 手填未验证 {} · 已过期 {}",
                    count("remoteModels"),
                    count("unverifiedModels"),
                    count("staleModels")
                )
            });
            let warning =
                v["warning"].as_str().filter(|msg| !msg.is_empty() && Some(*msg) != error.as_deref()).map(str::to_owned);
            let protocol = match v["protocol"].as_str() {
                Some("gemini") => Protocol::Gemini,
                Some("openai-images") => Protocol::Images,
                _ => Protocol::Compatible,
            };
            Some(CustomProviderItem {
                protocol,
                id,
                name,
                base_url,
                has_key,
                masked_key,
                manual_models,
                model_count,
                error,
                revision,
                source,
                warning,
            })
        })
        .collect()
}

async fn call_rpc(srv: &Server, dir: Option<&str>, method: &str, body: Value) -> Result<Value, String> {
    let path = format!("/api/rpc/rune.custom-openai/{method}{}", location_query(dir));
    // Cold workspaces lazy-load plugins on first request; retry briefly when RPC is still initializing.
    for delay_ms in [0u64, 300, 600, 900, 1200] {
        if delay_ms > 0 {
            opencode_kit::async_task::sleep_async(std::time::Duration::from_millis(delay_ms)).await;
        }
        match srv.write_with_timeout("POST", &path, Some(json!({ "input": body.clone() })), std::time::Duration::from_secs(35)).await {
            Ok(v) => return Ok(v.get("output").cloned().unwrap_or(v)),
            Err(e) => {
                if is_rpc_unavailable(&e) {
                    if delay_ms < 1200 {
                        continue;
                    }
                    return Err(RPC_UNAVAILABLE.into());
                }
                return Err(friendly_rpc_error(method, &e));
            }
        }
    }
    Err(RPC_UNAVAILABLE.into())
}

pub(super) async fn rpc_list(srv: &Server, dir: Option<&str>) -> Result<Vec<CustomProviderItem>, String> {
    let out = call_rpc(srv, dir, "list", json!({})).await?;
    out["providers"].as_array().map(|a| parse_provider_items(a)).ok_or_else(|| "未收到最新供应商列表，请重新加载核对".to_owned())
}

pub(super) async fn rpc_save(
    srv: &Server,
    dir: Option<&str>,
    editing: (Option<&str>, Option<&str>, Protocol),
    name: &str,
    base_url: &str,
    api_key: &str,
    models: &[String],
) -> Result<MutationResult, String> {
    let mut body = json!({
        "id": editing.0, "name": name, "baseURL": base_url,
        "apiKey": if api_key.is_empty() { Value::Null } else { Value::String(api_key.to_owned()) },
        "models": models,
    });
    // Older servers reject new fields. A chat-only add stays compatible.
    if editing.2 != Protocol::Compatible || editing.1.is_some() {
        body["protocol"] = json!(editing.2.wire());
    }
    if let Some(version) = editing.1 {
        body["revision"] = json!(version);
    }
    let out = call_rpc(srv, dir, "save", body).await?;
    if !out["ok"].as_bool().unwrap_or(false) {
        let msg = out["error"].as_str().filter(|msg| api_key.is_empty() || !msg.contains(api_key));
        return Err(msg.unwrap_or("保存自定义供应商失败，请检查接口和密钥").to_owned());
    }
    parse_mutation(&out, None)
}

fn parse_mutation(out: &Value, error: Option<String>) -> Result<MutationResult, String> {
    let Some(arr) = out["providers"].as_array() else {
        return Err(error.unwrap_or_else(|| "未收到最新供应商列表，请重新加载核对".to_owned()));
    };
    Ok(MutationResult {
        providers: parse_provider_items(arr),
        model_count: out["modelCount"].as_u64().unwrap_or(0) as usize,
        warning: out["warning"].as_str().filter(|s| !s.is_empty()).map(str::to_owned),
        error,
    })
}

pub(super) async fn rpc_refresh(srv: &Server, dir: Option<&str>, id: &str) -> Result<MutationResult, String> {
    let out = call_rpc(srv, dir, "refresh", json!({ "id": id })).await?;
    let error = (out["ok"] != true).then(|| out["error"].as_str().unwrap_or("刷新模型列表失败").to_owned());
    parse_mutation(&out, error)
}

pub(super) async fn rpc_remove(srv: &Server, dir: Option<&str>, id: &str, revision: Option<&str>) -> Result<MutationResult, String> {
    let mut body = json!({ "id": id });
    if let Some(version) = revision {
        body["revision"] = json!(version);
    }
    let out = call_rpc(srv, dir, "remove", body).await?;
    if !out["ok"].as_bool().unwrap_or(false) {
        return Err(out["error"].as_str().unwrap_or("删除自定义供应商失败").to_owned());
    }
    parse_mutation(&out, None)
}
