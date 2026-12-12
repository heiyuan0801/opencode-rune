use opencode_kit::client::Server;
use opencode_kit::integration::location_query;
use serde_json::{Value, json};

use super::{CustomProviderItem, MutationResult};

fn is_rpc_unavailable(raw: &str) -> bool {
    let lower = raw.to_ascii_lowercase();
    lower.contains("rpc is unavailable") || (lower.contains("not found") && lower.contains("custom-openai"))
}

fn friendly_rpc_error(raw: &str) -> String {
    if is_rpc_unavailable(raw) {
        return "自定义 OpenAI 插件正在初始化或尚未加载，请点击「重新加载」重试（若持续出现请重启 WeiLai）。".into();
    }
    raw.to_owned()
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
                format!("远端发现 {} · 手填未验证 {} · 已过期 {}",
                    count("remoteModels"), count("unverifiedModels"), count("staleModels"))
            });
            let warning = v["warning"].as_str().filter(|msg| !msg.is_empty() && Some(*msg) != error.as_deref()).map(str::to_owned);
            Some(CustomProviderItem { id, name, base_url, has_key, masked_key, manual_models, model_count, error, revision, source, warning })
        })
        .collect()
}

fn call_rpc(srv: &Server, dir: Option<&str>, method: &str, body: Value) -> Result<Value, String> {
    let path = format!("/api/rpc/rune.custom-openai/{method}{}", location_query(dir));
    // Cold workspaces lazy-load plugins on first request; retry briefly when RPC is still initializing.
    for delay_ms in [0u64, 300, 600, 900, 1200] {
        if delay_ms > 0 {
            std::thread::sleep(std::time::Duration::from_millis(delay_ms));
        }
        match srv.write("POST", &path, Some(json!({ "input": body.clone() }))) {
            Ok(v) => return Ok(v.get("output").cloned().unwrap_or(v)),
            Err(e) => {
                let raw = e.to_string();
                if delay_ms < 1200 && is_rpc_unavailable(&raw) {
                    continue;
                }
                return Err(friendly_rpc_error(&raw));
            }
        }
    }
    Err(friendly_rpc_error("RPC is unavailable"))
}

pub(super) fn rpc_list(srv: &Server, dir: Option<&str>) -> Result<Vec<CustomProviderItem>, String> {
    let out = call_rpc(srv, dir, "list", json!({}))?;
    Ok(out["providers"].as_array().map(|a| parse_provider_items(a)).unwrap_or_default())
}

pub(super) fn rpc_save(
    srv: &Server,
    dir: Option<&str>,
    editing: (Option<&str>, Option<&str>),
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
    // Older servers reject unknown fields. Include only revisions the list actually returned.
    if let Some(version) = editing.1 {
        body["revision"] = json!(version);
    }
    let out = call_rpc(srv, dir, "save", body)?;
    if !out["ok"].as_bool().unwrap_or(false) {
        return Err(out["error"].as_str().unwrap_or("保存自定义供应商失败").to_owned());
    }
    Ok(MutationResult {
        providers: out["providers"].as_array().map(|a| parse_provider_items(a)).unwrap_or_default(),
        model_count: out["modelCount"].as_u64().unwrap_or(0) as usize,
        warning: out["warning"].as_str().filter(|s| !s.is_empty()).map(str::to_owned),
    })
}

pub(super) fn rpc_refresh(srv: &Server, dir: Option<&str>, id: &str) -> Result<MutationResult, String> {
    let out = call_rpc(srv, dir, "refresh", json!({ "id": id }))?;
    if !out["ok"].as_bool().unwrap_or(false) {
        return Err(out["error"].as_str().unwrap_or("刷新模型列表失败").to_owned());
    }
    Ok(MutationResult {
        providers: out["providers"].as_array().map(|a| parse_provider_items(a)).unwrap_or_default(),
        model_count: out["modelCount"].as_u64().unwrap_or(0) as usize,
        warning: out["warning"].as_str().filter(|s| !s.is_empty()).map(str::to_owned),
    })
}

pub(super) fn rpc_remove(srv: &Server, dir: Option<&str>, id: &str, revision: Option<&str>) -> Result<Vec<CustomProviderItem>, String> {
    let mut body = json!({ "id": id });
    if let Some(version) = revision {
        body["revision"] = json!(version);
    }
    let out = call_rpc(srv, dir, "remove", body)?;
    if !out["ok"].as_bool().unwrap_or(false) {
        return Err(out["error"].as_str().unwrap_or("删除自定义供应商失败").to_owned());
    }
    Ok(out["providers"].as_array().map(|a| parse_provider_items(a)).unwrap_or_default())
}
