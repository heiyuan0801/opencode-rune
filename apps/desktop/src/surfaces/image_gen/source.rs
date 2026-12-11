//! RPC orchestration, local/RPC image loading, lightbox, save, clipboard, and prompt reuse
//! for the WeiLai.Chat online image generation Studio.

use std::sync::Arc;
use std::time::Duration;

use base64::Engine as _;
use opencode_kit::integration::location_query;
use rune::Tx;
use serde_json::{Value, json};

use crate::App;
use crate::jobs::Apply;

use super::{CachedImageState, CatalogState, GenPhase, GeneratedImage, HistoryOp, IMAGE_GEN, ImageModel};

const LIST_PATH: &str = "/api/rpc/rune.weilai-chat/listImageModels";
const GENERATE_PATH: &str = "/api/rpc/rune.weilai-chat/generateImage";
const READ_PATH: &str = "/api/rpc/rune.weilai-chat/readImage";
const DELETE_PATH: &str = "/api/rpc/rune.weilai-chat/deleteImageHistory";

const GENERATE_TIMEOUT: Duration = Duration::from_secs(240);
const READ_TIMEOUT: Duration = Duration::from_secs(60);
const PRELOAD_GALLERY_COUNT: usize = super::MAX_CACHED_IMAGES;

fn active_dir(s: &App) -> Option<String> {
    let dir = match &*s.route {
        crate::Route::Session { id, .. } => s.session_untracked(id).map(|se| se.directory.as_str()).unwrap_or_default(),
        _ => s.draft_dir(),
    };
    (!dir.is_empty()).then(|| dir.to_owned())
}

fn rpc_path(base: &str, dir: Option<&str>) -> String {
    format!("{base}{}", location_query(dir))
}

fn friendly_error(raw: &str) -> String {
    let trimmed = raw.trim();
    let lower = trimmed.to_ascii_lowercase();
    if lower.contains("connection refused") || lower.contains("failed to connect") {
        return "无法连接到本地 WeiLai 服务，请稍后重试".into();
    }
    if lower.contains("timed out") || lower.contains("timeout") {
        return "生图请求超时，请尝试简化提示词或更换模型".into();
    }
    if lower.contains("not found") && lower.contains("weilai-chat") {
        return "WeiLai.Chat 插件尚未就绪，请稍后点击刷新".into();
    }
    if trimmed.is_empty() {
        "操作失败，请稍后重试".into()
    } else {
        trimmed.to_owned()
    }
}

fn parse_model(v: &Value) -> Option<ImageModel> {
    let key = v.get("key")?.as_str()?.trim();
    if key.is_empty() {
        return None;
    }
    let model_id = v.get("modelID").and_then(Value::as_str).unwrap_or_default().trim().to_owned();
    let name = v
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| model_id.clone());
    Some(ImageModel {
        key: key.to_owned(),
        provider_id: v.get("providerID").and_then(Value::as_str).unwrap_or_default().to_owned(),
        group_name: v.get("groupName").and_then(Value::as_str).unwrap_or_default().to_owned(),
        model_id,
        name,
        dedicated: v.get("dedicated").and_then(Value::as_bool).unwrap_or(false),
    })
}

fn parse_image(v: &Value) -> Option<GeneratedImage> {
    let id = v.get("id")?.as_str()?.trim();
    if id.is_empty() {
        return None;
    }
    Some(GeneratedImage {
        id: id.to_owned(),
        created_at: v.get("createdAt").and_then(Value::as_i64).unwrap_or(0),
        prompt: v.get("prompt").and_then(Value::as_str).unwrap_or_default().to_owned(),
        revised_prompt: v
            .get("revisedPrompt")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned),
        model_id: v.get("modelID").and_then(Value::as_str).unwrap_or_default().to_owned(),
        group_name: v.get("groupName").and_then(Value::as_str).unwrap_or_default().to_owned(),
        size: v.get("size").and_then(Value::as_str).unwrap_or("1024x1024").to_owned(),
        mime: v.get("mime").and_then(Value::as_str).unwrap_or("image/png").to_owned(),
        file_path: v.get("filePath").and_then(Value::as_str).unwrap_or_default().to_owned(),
        bytes_size: v.get("bytesSize").and_then(Value::as_u64).unwrap_or(0),
    })
}

struct ListReply {
    status: String,
    models: Vec<ImageModel>,
    history: Vec<GeneratedImage>,
    storage_dir: Option<String>,
    message: Option<String>,
}

fn parse_list_reply(reply: &Value) -> ListReply {
    let out = reply.get("output").unwrap_or(reply);
    let status = out.get("status").and_then(Value::as_str).unwrap_or("unavailable").to_owned();
    let models = out
        .get("models")
        .and_then(Value::as_array)
        .map(|arr| arr.iter().filter_map(parse_model).collect())
        .unwrap_or_default();
    let history = out
        .get("history")
        .and_then(Value::as_array)
        .map(|arr| arr.iter().filter_map(parse_image).collect())
        .unwrap_or_default();
    let storage_dir = out
        .get("storageDir")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let message = out
        .get("message")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    ListReply { status, models, history, storage_dir, message }
}

struct GenerateReply {
    ok: bool,
    status: String,
    images: Vec<GeneratedImage>,
    message: Option<String>,
}

fn parse_generate_reply(reply: &Value) -> GenerateReply {
    let out = reply.get("output").unwrap_or(reply);
    let ok = out.get("ok").and_then(Value::as_bool).unwrap_or(false);
    let status = out.get("status").and_then(Value::as_str).unwrap_or("error").to_owned();
    let images = out
        .get("images")
        .and_then(Value::as_array)
        .map(|arr| arr.iter().filter_map(parse_image).collect())
        .unwrap_or_default();
    let message = out
        .get("message")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    GenerateReply { ok, status, images, message }
}

/// Ensures the catalog & history are loaded when entering `Route::ImageGen`.
pub fn ensure_loaded(s: &mut App, tx: &mut Tx) {
    let Some(server) = s.live_server_ref().map(|srv| srv.base.clone()) else { return };
    let needs = s.kernel.slots.untracked(&IMAGE_GEN).catalog.needs_refresh_on_open(&server);
    if needs {
        refresh(s, tx);
    }
}

/// Refreshes available WeiLai image models and generation history from the backend plugin.
pub fn refresh(s: &mut App, tx: &mut Tx) {
    let Some(server) = s.live_server_ref().map(|srv| srv.base.clone()) else {
        let st = s.kernel.slots.get_mut(&IMAGE_GEN);
        st.catalog = CatalogState::Unavailable {
            server: String::new(),
            message: Some("尚未连接到本地服务，请稍候重试".into()),
        };
        st.bump();
        tx.instant();
        return;
    };
    let dir = active_dir(s);
    {
        let st = s.kernel.slots.get_mut(&IMAGE_GEN);
        if st.catalog.is_loading() && st.catalog.server() == Some(server.as_str()) {
            return;
        }
        if st.catalog.models().is_empty() || st.catalog.server() != Some(server.as_str()) {
            st.catalog = CatalogState::Loading { server: server.clone() };
            st.bump();
        }
    }
    tx.instant();
    s.job(move |srv| {
        let path = rpc_path(LIST_PATH, dir.as_deref());
        let res = srv
            .write("POST", &path, Some(json!({ "input": {} })))
            .map(|v| parse_list_reply(&v))
            .map_err(|e| friendly_error(&e.to_string()));
        Box::new(move |s: &mut App, tx: &mut Tx| {
            let preload_ids = apply_list_reply(s, server, res);
            for id in preload_ids {
                ensure_image_loaded(s, &id, tx);
            }
            tx.instant();
        }) as Apply
    });
}

fn apply_list_reply(s: &mut App, server: String, res: Result<ListReply, String>) -> Vec<String> {
    let st = s.kernel.slots.get_mut(&IMAGE_GEN);
    match res {
        Ok(reply) => {
            st.history = reply.history;
            if reply.storage_dir.is_some() {
                st.storage_dir = reply.storage_dir;
            }
            match reply.status.as_str() {
                "ready" => {
                    let keep = st
                        .selected_model
                        .as_deref()
                        .filter(|key| reply.models.iter().any(|m| m.key == *key))
                        .map(str::to_owned);
                    st.selected_model = keep.or_else(|| reply.models.first().map(|m| m.key.clone()));
                    if let Some(group) = st.model_group.as_deref()
                        && !reply.models.iter().any(|m| {
                            let g = if m.group_name.is_empty() { "默认分组" } else { m.group_name.as_str() };
                            g == group
                        })
                    {
                        st.model_group = None;
                    }
                    st.catalog = CatalogState::Ready { server, models: reply.models };
                }
                "needs_auth" => {
                    st.catalog = CatalogState::NeedsAuth { server, message: reply.message };
                }
                _ => {
                    st.catalog = CatalogState::Unavailable { server, message: reply.message };
                }
            }
            let keep_sel = st
                .selected_id
                .as_deref()
                .filter(|id| st.history.iter().any(|item| item.id == *id))
                .map(str::to_owned);
            st.selected_id = keep_sel.or_else(|| st.history.first().map(|item| item.id.clone()));
            let mut preload = Vec::with_capacity(PRELOAD_GALLERY_COUNT + 1);
            if let Some(sel) = st.selected_id.clone() {
                preload.push(sel);
            }
            for item in st.history.iter().take(PRELOAD_GALLERY_COUNT) {
                if !preload.contains(&item.id) {
                    preload.push(item.id.clone());
                }
            }
            st.bump();
            preload
        }
        Err(msg) => {
            st.catalog = CatalogState::Unavailable { server, message: Some(msg) };
            st.bump();
            Vec::new()
        }
    }
}

/// Submits an image generation request to `generateImage` (240 s timeout).
pub fn generate(s: &mut App, tx: &mut Tx) {
    let (req_id, model_key, prompt, size, n, quality, reference_path, server) = {
        let Some(server) = s.live_server_ref().map(|srv| srv.base.clone()) else {
            let st = s.kernel.slots.get_mut(&IMAGE_GEN);
            st.phase = GenPhase::Failed("当前未连接到本地服务，无法生图".into());
            st.bump();
            tx.instant();
            return;
        };
        let st = s.kernel.slots.get_mut(&IMAGE_GEN);
        if st.phase.is_generating() {
            return;
        }
        let prompt = st.prompt.text.trim().to_owned();
        if prompt.is_empty() {
            st.phase = GenPhase::Failed("请先输入画面提示词再开始生成".into());
            st.bump();
            tx.instant();
            return;
        }
        let Some(model) = st.active_model().cloned() else {
            st.phase = GenPhase::Failed("请先登录 WeiLai.Chat 并确认有可用的生图模型".into());
            st.bump();
            tx.instant();
            return;
        };
        let req_id = st.next_req_id;
        st.next_req_id = st.next_req_id.wrapping_add(1);
        let preview: String = prompt.chars().take(60).collect();
        let size = st.size;
        let quality = st.quality;
        let n = st.count;
        let ref_path = st.reference_path.clone();
        let model_label = if model.group_name.is_empty() {
            model.name.clone()
        } else {
            format!("{} · {}", model.group_name, model.name)
        };
        st.phase = GenPhase::Generating {
            req_id,
            model_label,
            size_label: size.label().to_owned(),
            prompt_preview: preview,
        };
        st.bump();
        (req_id, model.key, prompt, size, n, quality, ref_path, server)
    };
    let dir = active_dir(s);
    tx.instant();
    s.job(move |srv| {
        let path = rpc_path(GENERATE_PATH, dir.as_deref());
        let payload = json!({
            "input": {
                "modelKey": model_key,
                "prompt": prompt,
                "size": size.as_str(),
                "n": n,
                "quality": quality.as_str(),
                "referenceImagePath": reference_path,
            }
        });
        let res = srv
            .write_with_timeout("POST", &path, Some(payload), GENERATE_TIMEOUT)
            .map(|v| parse_generate_reply(&v))
            .map_err(|e| friendly_error(&e.to_string()));
        Box::new(move |s: &mut App, tx: &mut Tx| {
            apply_generate_reply(s, req_id, server, res, tx);
        }) as Apply
    });
}

fn apply_generate_reply(
    s: &mut App,
    req_id: u64,
    server: String,
    res: Result<GenerateReply, String>,
    tx: &mut Tx,
) {
    let mut to_load = Vec::new();
    let mut toast_ok: Option<usize> = None;
    {
        let st = s.kernel.slots.get_mut(&IMAGE_GEN);
        let active_match = matches!(st.phase, GenPhase::Generating { req_id: cur, .. } if cur == req_id);
        if !active_match {
            return;
        }
        match res {
            Ok(reply) if reply.ok && !reply.images.is_empty() => {
                let count = reply.images.len();
                let first_id = reply.images[0].id.clone();
                for img in reply.images.into_iter().rev() {
                    st.history.retain(|old| old.id != img.id);
                    to_load.push(img.id.clone());
                    st.history.insert(0, img);
                }
                st.selected_id = Some(first_id);
                st.phase = GenPhase::Idle;
                st.bump();
                toast_ok = Some(count);
            }
            Ok(reply) if reply.status == "needs_auth" => {
                let msg = reply.message.unwrap_or_else(|| "WeiLai.Chat 登录已失效，请重新登录".into());
                st.catalog = CatalogState::NeedsAuth { server, message: Some(msg.clone()) };
                st.phase = GenPhase::Failed(msg);
                st.bump();
            }
            Ok(reply) => {
                let msg = reply.message.unwrap_or_else(|| "生图失败，未返回图片结果".into());
                st.phase = GenPhase::Failed(msg);
                st.bump();
            }
            Err(msg) => {
                st.phase = GenPhase::Failed(msg);
                st.bump();
            }
        }
    }
    if let Some(count) = toast_ok {
        crate::status_toast::succeed(s, format!("已生成 {count} 张图片"), "");
    }
    for id in to_load {
        ensure_image_loaded(s, &id, tx);
    }
    tx.instant();
}

/// Loads encoded image bytes (preferring local `filePath` on native, falling back to `readImage`
/// RPC) and decodes them into Rune's shared `ImageCache`.
pub fn ensure_image_loaded(s: &mut App, id: &str, tx: &mut Tx) {
    let (file_path, fallback_mime) = {
        let st = s.kernel.slots.get_mut(&IMAGE_GEN);
        let tick = st.next_tick();
        if let Some(entry) = st.images.get_mut(id) {
            match entry {
                CachedImageState::Loading => return,
                CachedImageState::Ready { last_used, .. } => {
                    *last_used = tick;
                    return;
                }
                CachedImageState::Failed(_) => {}
            }
        }
        let Some(item) = st.history.iter().find(|it| it.id == id) else { return };
        let info = (item.file_path.clone(), item.mime.clone());
        st.images.insert(id.to_owned(), CachedImageState::Loading);
        st.bump();
        info
    };
    let id_owned = id.to_owned();
    let dir = active_dir(s);
    tx.instant();
    s.job(move |srv| {
        let loaded = load_image_bytes(srv, dir.as_deref(), &id_owned, &file_path, &fallback_mime);
        Box::new(move |s: &mut App, tx: &mut Tx| {
            let cache = s.composer_ext.attach.store.image_cache();
            let st = s.kernel.slots.get_mut(&IMAGE_GEN);
            let tick = st.next_tick();
            match loaded {
                Ok((raw_bytes, mime)) => {
                    let bytes: Arc<[u8]> = Arc::from(raw_bytes);
                    let image = cache.load(bytes.clone());
                    st.images.insert(
                        id_owned,
                        CachedImageState::Ready { bytes, image, mime, last_used: tick },
                    );
                    st.evict_image_cache();
                }
                Err(err) => {
                    st.images.insert(id_owned, CachedImageState::Failed(err));
                }
            }
            st.bump();
            tx.instant();
        }) as Apply
    });
}

fn load_image_bytes(
    srv: &opencode_kit::client::Server,
    dir: Option<&str>,
    id: &str,
    file_path: &str,
    fallback_mime: &str,
) -> Result<(Vec<u8>, String), String> {
    #[cfg(not(target_arch = "wasm32"))]
    if !file_path.trim().is_empty() {
        if let Ok(meta) = std::fs::metadata(file_path)
            && meta.is_file()
            && meta.len() > 0
            && meta.len() <= super::MAX_LOCAL_IMAGE_BYTES
            && let Ok(bytes) = std::fs::read(file_path)
            && !bytes.is_empty()
        {
            return Ok((bytes, fallback_mime.to_owned()));
        }
    }
    #[cfg(target_arch = "wasm32")]
    let _ = file_path;

    let path = rpc_path(READ_PATH, dir);
    let reply = srv
        .write_with_timeout("POST", &path, Some(json!({ "input": { "id": id } })), READ_TIMEOUT)
        .map_err(|e| friendly_error(&e.to_string()))?;
    let out = reply.get("output").unwrap_or(&reply);
    if out.get("ok").and_then(Value::as_bool) == Some(false) {
        let msg = out.get("message").and_then(Value::as_str).unwrap_or("读取图片失败");
        return Err(friendly_error(msg));
    }
    let b64 = out
        .get("dataBase64")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "图片数据为空".to_owned())?;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(b64.trim())
        .map_err(|_| "图片数据解码失败".to_owned())?;
    let mime = out
        .get("mime")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(fallback_mime)
        .to_owned();
    Ok((bytes, mime))
}

/// Deletes a single generated image record from backend history and local state.
pub fn delete_history_item(s: &mut App, id: String, tx: &mut Tx) {
    {
        let st = s.kernel.slots.get_mut(&IMAGE_GEN);
        if st.history_op.is_busy() {
            return;
        }
        st.history_op = HistoryOp::Deleting(id.clone());
        st.bump();
    }
    let dir = active_dir(s);
    tx.instant();
    s.job(move |srv| {
        let path = rpc_path(DELETE_PATH, dir.as_deref());
        let res = srv
            .write("POST", &path, Some(json!({ "input": { "id": id } })))
            .map(|v| v.get("output").and_then(|o| o.get("ok")).and_then(Value::as_bool).unwrap_or(true))
            .map_err(|e| friendly_error(&e.to_string()));
        Box::new(move |s: &mut App, tx: &mut Tx| {
            let next_to_load = {
                let st = s.kernel.slots.get_mut(&IMAGE_GEN);
                st.history_op = HistoryOp::Idle;
                match res {
                    Ok(true) => {
                        st.history.retain(|it| it.id != id);
                        st.images.remove(&id);
                        if st.selected_id.as_deref() == Some(id.as_str()) {
                            st.selected_id = st.history.first().map(|it| it.id.clone());
                        }
                        st.bump();
                        Ok(st.selected_id.clone())
                    }
                    Ok(false) => {
                        st.bump();
                        Err("删除失败，请稍后重试".to_owned())
                    }
                    Err(e) => {
                        st.bump();
                        Err(e)
                    }
                }
            };
            match next_to_load {
                Ok(next) => {
                    crate::status_toast::succeed(s, "已删除作品", "");
                    if let Some(next_id) = next {
                        ensure_image_loaded(s, &next_id, tx);
                    }
                }
                Err(e) => crate::status_toast::fail(s, "删除失败", e),
            }
            tx.instant();
        }) as Apply
    });
}

/// Clears all image generation history on backend and local cache.
pub fn clear_history(s: &mut App, tx: &mut Tx) {
    {
        let st = s.kernel.slots.get_mut(&IMAGE_GEN);
        if st.history_op.is_busy() || st.history.is_empty() {
            return;
        }
        st.history_op = HistoryOp::Clearing;
        st.bump();
    }
    let dir = active_dir(s);
    tx.instant();
    s.job(move |srv| {
        let path = rpc_path(DELETE_PATH, dir.as_deref());
        let res = srv
            .write("POST", &path, Some(json!({ "input": { "clearAll": true } })))
            .map(|v| v.get("output").and_then(|o| o.get("ok")).and_then(Value::as_bool).unwrap_or(true))
            .map_err(|e| friendly_error(&e.to_string()));
        Box::new(move |s: &mut App, tx: &mut Tx| {
            let err = {
                let st = s.kernel.slots.get_mut(&IMAGE_GEN);
                st.history_op = HistoryOp::Idle;
                match res {
                    Ok(true) => {
                        st.history.clear();
                        st.images.clear();
                        st.images.shrink_to_fit();
                        st.selected_id = None;
                        st.bump();
                        None
                    }
                    Ok(false) => {
                        st.bump();
                        Some("清空历史失败，请稍后重试".to_owned())
                    }
                    Err(e) => {
                        st.bump();
                        Some(e)
                    }
                }
            };
            match err {
                None => crate::status_toast::succeed(s, "已清空生图历史", ""),
                Some(e) => crate::status_toast::fail(s, "清空历史失败", e),
            }
            tx.instant();
        }) as Apply
    });
}
