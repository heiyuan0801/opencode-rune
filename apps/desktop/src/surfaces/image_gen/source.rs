//! RPC orchestration, local/RPC image loading, lightbox, save, clipboard, and prompt reuse
//! for image conversations. All results are scoped to the requesting server and catalog epoch.

use std::sync::Arc;
use std::time::Duration;

use base64::Engine as _;
use opencode_kit::integration::location_query;
use rune::Tx;
use serde_json::{Value, json};

use crate::App;
use crate::jobs::Apply;

use super::{CachedImageState, CatalogState, GenPhase, GeneratedImage, HistoryOp, IMAGE_GEN, ImageModel, chat};

const LIST_PATH: &str = "/api/rpc/rune.weilai-chat/listImageModels";
const READ_PATH: &str = "/api/rpc/rune.weilai-chat/readImage";
const DELETE_PATH: &str = "/api/rpc/rune.weilai-chat/deleteImageHistory";

const READ_TIMEOUT: Duration = Duration::from_secs(60);
const PRELOAD_GALLERY_COUNT: usize = 4;

pub(super) fn active_dir(s: &App) -> Option<String> {
    let dir = match &*s.route {
        crate::Route::Session { id, .. } => s.session_untracked(id).map(|se| se.directory.as_str()).unwrap_or_default(),
        _ => s.draft_dir(),
    };
    (!dir.is_empty()).then(|| dir.to_owned())
}

pub(super) fn rpc_path(base: &str, dir: Option<&str>) -> String {
    format!("{base}{}", location_query(dir))
}

pub(super) fn friendly_error(raw: &str) -> String {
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
    // Wire errors can include the response body, request fields or the workspace path.
    if lower.contains("413") {
        return "请求内容过大，请缩小参考图后重试。".into();
    }
    if lower.contains("401") || lower.contains("403") {
        return "服务拒绝访问，请检查登录状态和连接权限。".into();
    }
    "暂时无法确认操作结果，请刷新历史并检查服务状态。".into()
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
        protocol: v["protocol"].as_str().unwrap_or("weilai").to_owned(),
        binding: v["binding"].as_str().unwrap_or_default().to_owned(),
        key: key.to_owned(),
        provider_id: v.get("providerID").and_then(Value::as_str).unwrap_or_default().to_owned(),
        group_name: v.get("groupName").and_then(Value::as_str).unwrap_or_default().to_owned(),
        model_id,
        name,
        dedicated: v.get("dedicated").and_then(Value::as_bool).unwrap_or(false),
    })
}

pub(super) fn parse_image(v: &Value) -> Option<GeneratedImage> {
    let id = v.get("id")?.as_str()?.trim();
    if id.is_empty() {
        return None;
    }
    Some(GeneratedImage {
        imported: v["origin"].as_str() == Some("local"),
        thread: v["threadID"].as_str().unwrap_or(id).to_owned(),
        turn: v["turnID"].as_str().unwrap_or(id).to_owned(),
        parent: v["parentID"].as_str().map(str::to_owned),
        model_key: v["modelKey"].as_str().unwrap_or_default().to_owned(),
        binding: v["binding"].as_str().unwrap_or_default().to_owned(),
        quality: v["quality"].as_str().unwrap_or("auto").to_owned(),
        response: v["responseText"].as_str().map(str::to_owned),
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
    can_import: bool,
    total: usize,
    version: Option<String>,
    status: String,
    models: Vec<ImageModel>,
    history: Vec<GeneratedImage>,
    storage_dir: Option<String>,
    message: Option<String>,
}

fn parse_list_reply(reply: &Value) -> ListReply {
    let out = reply.get("output").unwrap_or(reply);
    let status = out.get("status").and_then(Value::as_str).unwrap_or("unavailable").to_owned();
    let models =
        out.get("models").and_then(Value::as_array).map(|arr| arr.iter().filter_map(parse_model).collect()).unwrap_or_default();
    let history: Vec<GeneratedImage> =
        out.get("history").and_then(Value::as_array).map(|arr| arr.iter().filter_map(parse_image).collect()).unwrap_or_default();
    let storage_dir = out.get("storageDir").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned);
    let message = out.get("message").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned);
    let total = out["archiveTotal"].as_u64().map(|n| n as usize).unwrap_or(history.len());
    let version = out["archiveVersion"].as_str().map(str::to_owned);
    ListReply { can_import: out["canImport"] == true, status, models, history, storage_dir, message, total, version }
}

pub(super) fn server_key(s: &App) -> Option<String> {
    s.live_server_ref().map(|srv| format!("{}\0{}", srv.project_scope(), srv.base))
}

pub(super) fn owns(s: &mut App, server: &str) -> bool {
    if s.kernel.slots.untracked(&IMAGE_GEN).catalog.server() != Some(server) {
        return false;
    }
    let Some((scope, base)) = server.split_once('\0') else { return false };
    let Some(srv) = s.live_server_ref().filter(|srv| srv.project_scope() == scope) else { return false };
    if srv.base == base {
        return true;
    }
    // A sidecar probe can move the same half to another port without a refit.
    super::recovery::interrupt(s.kernel.slots.get_mut(&IMAGE_GEN));
    false
}

/// Keep the gallery, downloads and pending requests on the server that owns them.
/// Do not schedule a request every frame on a failed or disconnected service.
pub(super) fn observe(s: &mut App, _: f64, tx: &mut Tx) -> bool {
    if *s.route != crate::Route::ImageGen || crate::servers::runtime::desired(s) != *crate::servers::runtime::active(s) {
        return false;
    }
    let scope = s.kernel.slots.untracked(&IMAGE_GEN).catalog.server();
    let same = match s.live_server_ref() {
        Some(srv) => scope.and_then(|key| key.split_once('\0')) == Some((srv.project_scope(), srv.base.as_str())),
        None => scope == Some(""),
    };
    if same || super::recovery::waiting_for_server(s) {
        return false;
    }
    refresh(s, tx);
    true
}

fn reset_if_changed(st: &mut super::State, server: &str) {
    if st.catalog.server().is_none_or(|current| current == server) {
        return;
    }
    let (next, revision, epoch) = (st.next_req_id, st.revision, st.chat.catalog_epoch);
    *st = super::State::default();
    st.next_req_id = next;
    st.revision = revision;
    st.chat.catalog_epoch = epoch.wrapping_add(1);
}

/// Ensures the catalog & history are loaded when entering `Route::ImageGen`.
pub fn ensure_loaded(s: &mut App, tx: &mut Tx) {
    let target = crate::servers::runtime::desired(s);
    if s.checkout.active_untracked() != &target {
        super::recovery::reload_when_active(s, target);
        return;
    }
    let Some(server) = server_key(s) else { return };
    let needs = s.kernel.slots.untracked(&IMAGE_GEN).catalog.needs_refresh_on_open(&server);
    if needs {
        refresh(s, tx);
    }
}

/// Refreshes available image models and generation history from the backend plugin.
pub fn refresh(s: &mut App, tx: &mut Tx) {
    if super::recovery::waiting_for_server(s) {
        return;
    }
    let Some(server) = server_key(s) else {
        let st = s.kernel.slots.get_mut(&IMAGE_GEN);
        reset_if_changed(st, "");
        st.catalog = CatalogState::Unavailable {
            server: String::new(), message: Some("尚未连接到本地服务，请稍候重试".into())
        };
        st.bump();
        tx.instant();
        return;
    };
    let dir = active_dir(s);
    let (epoch, limit) = {
        let st = s.kernel.slots.get_mut(&IMAGE_GEN);
        reset_if_changed(st, &server);
        if st.phase.is_generating() || st.history_op.is_busy() {
            return;
        }
        st.chat.catalog_epoch = st.chat.catalog_epoch.wrapping_add(1);
        st.catalog = CatalogState::Loading { server: server.clone() };
        st.bump();
        (st.chat.catalog_epoch, st.chat.history_limit)
    };
    tx.instant();
    s.job_async(move |srv| async move {
        let path = rpc_path(LIST_PATH, dir.as_deref());
        let input = if limit > 60 { json!({"limit": limit}) } else { json!({}) };
        let res = load_catalog(&srv, &path, input).await;
        Box::new(move |s: &mut App, tx: &mut Tx| {
            if !owns(s, &server) || s.kernel.slots.untracked(&IMAGE_GEN).chat.catalog_epoch != epoch {
                return;
            }
            let preload_ids = apply_list_reply(s, server, res);
            for id in preload_ids {
                ensure_image_loaded(s, &id, tx);
            }
            tx.instant();
        }) as Apply
    });
}

// OpenCode registers workspace plugins asynchronously on the first request.
// Only retry this read-only catalog query, never a generation or mutation.
async fn load_catalog(srv: &opencode_kit::client::Server, path: &str, input: Value) -> Result<ListReply, String> {
    let mut delays = [150, 350, 700, 1200].into_iter();
    loop {
        let body = json!({ "input": &input });
        match srv.write_with_timeout("POST", path, Some(body), Duration::from_secs(45)).await {
            Ok(reply) => return Ok(parse_list_reply(&reply)),
            Err(e) if e.status() == Some(400) && e.kind.to_string().to_ascii_lowercase().contains("rpc is unavailable") => {
                let Some(ms) = delays.next() else { return Err("生图插件尚未就绪，请稍后刷新。".into()) };
                opencode_kit::async_task::sleep_async(Duration::from_millis(ms)).await;
            }
            Err(e) => return Err(friendly_error(&e.to_string())),
        }
    }
}

fn apply_list_reply(s: &mut App, server: String, res: Result<ListReply, String>) -> Vec<String> {
    let local = s.live_server_ref().is_some_and(|v| v.is_local());
    let st = s.kernel.slots.get_mut(&IMAGE_GEN);
    match res {
        Ok(reply) => {
            st.chat.can_import = local && reply.can_import && reply.version.is_some();
            st.history = reply.history;
            st.storage_dir = reply.storage_dir;
            st.chat.archive_total = reply.total;
            st.chat.archive_version = reply.version;
            st.chat.notice = None;
            st.images.retain(|id, _| st.history.iter().any(|i| &i.id == id));
            if let Some(pending) = &st.chat.unconfirmed
                && let Some(item) = st.history.iter().find(|i| i.turn == pending.turn)
            {
                if st.prompt.text.trim() == item.prompt
                    && st.selected_model.as_ref() == Some(&item.model_key)
                    && st.chat.binding == item.binding
                    && st.chat.reference == pending.reference
                    && st.chat.reference.archive() == item.parent.as_deref()
                {
                    st.preferred_preview = None;
                    st.selected_id = Some(item.id.clone());
                    st.prompt = rune::TextEdit::new("");
                    st.chat.reference = if item.format_tag() != "GIF" {
                        chat::Reference::Archive(item.id.clone())
                    } else {
                        chat::Reference::None
                    };
                }
                st.chat.unconfirmed = None;
                st.chat.attempt = None;
                st.phase = GenPhase::Idle;
                st.chat.notice = Some("已找回上一轮生成结果，无需重发。".to_owned());
            }
            match reply.status.as_str() {
                "ready" => {
                    if st.selected_model.is_none()
                        && let Some(model) = reply.models.first()
                    {
                        chat::choose_model(st, model);
                    }
                    if st.chat.notice.is_none() {
                        st.chat.notice = reply.message;
                    }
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
            let keep_sel = st.selected_id.as_deref().filter(|id| st.history.iter().any(|item| item.id == *id)).map(str::to_owned);
            st.selected_id = keep_sel;
            if st.preferred_preview.as_ref().is_some_and(|id| !st.images.contains_key(id)) {
                st.preferred_preview = None;
            }
            let mut preload = Vec::with_capacity(PRELOAD_GALLERY_COUNT + 1);
            if let Some(sel) = st.selected_id.clone() {
                preload.push(sel);
            }
            if let Some(thread) = st.thread() {
                for item in st.history.iter().filter(|i| i.thread == thread).take(PRELOAD_GALLERY_COUNT) {
                    if !preload.contains(&item.id) {
                        preload.push(item.id.clone());
                    }
                }
            } else if local && !cfg!(target_arch = "wasm32") {
                // The welcome screen shows one cover per recent conversation.
                // Don't fetch a remote gallery or predecode large originals just to show a list.
                let mut seen = std::collections::HashSet::new();
                for item in st.history.iter().filter(|i| seen.insert(&i.thread)).take(PRELOAD_GALLERY_COUNT) {
                    if !item.file_path.is_empty() && (1..=2 << 20).contains(&item.bytes_size) && item.format_tag() != "GIF" {
                        preload.push(item.id.clone());
                    }
                }
            }
            st.bump();
            preload
        }
        Err(msg) => {
            st.chat.can_import = false;
            st.catalog = CatalogState::Unavailable { server, message: Some(msg) };
            st.bump();
            Vec::new()
        }
    }
}

/// Give explicit loads priority over automatic gallery preloads, even when a
/// previous request for the same image is already in flight.
pub(super) fn load_requested(s: &mut App, id: &str, tx: &mut Tx) {
    s.kernel.slots.get_mut(&IMAGE_GEN).preferred_preview = Some(id.to_owned());
    ensure_image_loaded(s, id, tx);
}

/// Loads encoded image bytes (preferring local `filePath` on native, falling back to `readImage`
/// RPC) and decodes them into Rune's shared `ImageCache`.
pub fn ensure_image_loaded(s: &mut App, id: &str, tx: &mut Tx) {
    let Some(server) = server_key(s) else { return };
    if !owns(s, &server) {
        return;
    }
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
    s.job_async(move |srv| async move {
        let loaded = load_image_bytes(&srv, dir.as_deref(), &id_owned, &file_path, &fallback_mime).await;
        Box::new(move |s: &mut App, tx: &mut Tx| {
            if !owns(s, &server) || !s.kernel.slots.untracked(&IMAGE_GEN).history.iter().any(|item| item.id == id_owned) {
                return;
            }
            let cache = s.composer_ext.attach.store.image_cache();
            let st = s.kernel.slots.get_mut(&IMAGE_GEN);
            let tick = st.next_tick();
            match loaded {
                Ok((raw_bytes, mime)) => {
                    let bytes: Arc<[u8]> = Arc::from(raw_bytes);
                    // Web copies from the decoded handle. Native lightbox, save and copy use the original bytes.
                    let max_px = if cfg!(target_arch = "wasm32") { 8192 } else { 1280 };
                    let preview = Box::new(session_view::images::PreparedImage::preview(&cache, bytes.clone(), &mime, max_px));
                    st.images.insert(id_owned, CachedImageState::Ready { bytes, preview, mime, last_used: tick });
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

async fn load_image_bytes(
    srv: &opencode_kit::client::Server,
    dir: Option<&str>,
    id: &str,
    file_path: &str,
    fallback_mime: &str,
) -> Result<(Vec<u8>, String), String> {
    #[cfg(not(target_arch = "wasm32"))]
    if srv.is_local() && !file_path.trim().is_empty()
        && let Ok(meta) = std::fs::symlink_metadata(file_path)
        && meta.is_file()
        && (1..=super::MAX_IMAGE_FILE_BYTES).contains(&meta.len())
        && let Ok(bytes) = std::fs::read(file_path)
        && bytes.len() as u64 == meta.len()
    {
        return Ok((bytes, fallback_mime.to_owned()));
    }
    #[cfg(target_arch = "wasm32")]
    let _ = file_path;

    let path = rpc_path(READ_PATH, dir);
    let reply = srv
        .write_with_timeout("POST", &path, Some(json!({ "input": { "id": id } })), READ_TIMEOUT).await
        .map_err(|e| friendly_error(&e.to_string()))?;
    let out = reply.get("output").unwrap_or(&reply);
    if out.get("ok").and_then(Value::as_bool) == Some(false) {
        let msg = out.get("message").and_then(Value::as_str).unwrap_or("读取图片失败");
        return Err(msg.chars().take(160).collect());
    }
    let b64 = out.get("dataBase64").and_then(Value::as_str).filter(|s| !s.is_empty()).ok_or_else(|| "图片数据为空".to_owned())?;
    if b64.len() as u64 > super::MAX_IMAGE_FILE_BYTES.div_ceil(3) * 4 {
        return Err("远程图片过大，无法预览".to_owned());
    }
    let bytes = base64::engine::general_purpose::STANDARD.decode(b64.trim()).map_err(|_| "图片数据解码失败".to_owned())?;
    let mime = out.get("mime").and_then(Value::as_str).filter(|s| !s.is_empty()).unwrap_or(fallback_mime).to_owned();
    Ok((bytes, mime))
}

/// Deletes a single generated image record from backend history and local state.
pub fn delete_history_item(s: &mut App, id: String, tx: &mut Tx) {
    let Some(server) = server_key(s) else { return };
    let epoch = s.kernel.slots.untracked(&IMAGE_GEN).chat.catalog_epoch;
    {
        let st = s.kernel.slots.get_mut(&IMAGE_GEN);
        if st.catalog.server() != Some(&server) || st.phase.is_generating() || st.catalog.is_loading() || st.history_op.is_busy()
        {
            return;
        }
        st.history_op = HistoryOp::Deleting(id.clone());
        st.bump();
    }
    let dir = active_dir(s);
    tx.instant();
    s.job_async(move |srv| async move {
        let path = rpc_path(DELETE_PATH, dir.as_deref());
        let res = srv
            .write("POST", &path, Some(json!({ "input": { "id": id } }))).await
            .map(|v| v.get("output").and_then(|o| o.get("ok")).and_then(Value::as_bool).unwrap_or(false))
            .map_err(|e| friendly_error(&e.to_string()));
        Box::new(move |s: &mut App, tx: &mut Tx| {
            if !owns(s, &server) || s.kernel.slots.untracked(&IMAGE_GEN).chat.catalog_epoch != epoch {
                return;
            }
            let next_to_load = {
                let st = s.kernel.slots.get_mut(&IMAGE_GEN);
                st.history_op = HistoryOp::Idle;
                match res {
                    Ok(true) => {
                        let thread = st.thread().map(str::to_owned);
                        st.history.retain(|it| it.id != id);
                        st.chat.archive_total = st.chat.archive_total.saturating_sub(1);
                        if st.chat.reference.archive() == Some(id.as_str()) {
                            st.chat.reference = chat::Reference::None;
                        }
                        st.images.remove(&id);
                        if st.preferred_preview.as_ref() == Some(&id) {
                            st.preferred_preview = None;
                        }
                        if st.selected_id.as_deref() == Some(id.as_str()) {
                            st.selected_id =
                                st.history.iter().find(|it| Some(&it.thread) == thread.as_ref()).map(|it| it.id.clone());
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
                    refresh(s, tx);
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
    let Some(server) = server_key(s) else { return };
    let epoch = s.kernel.slots.untracked(&IMAGE_GEN).chat.catalog_epoch;
    {
        let st = s.kernel.slots.get_mut(&IMAGE_GEN);
        if st.catalog.server() != Some(&server)
            || st.phase.is_generating()
            || st.catalog.is_loading()
            || st.history_op.is_busy()
            || st.history.is_empty()
        {
            return;
        }
        st.history_op = HistoryOp::Clearing;
        st.bump();
    }
    let dir = active_dir(s);
    let version = s.kernel.slots.untracked(&IMAGE_GEN).chat.archive_version.clone();
    tx.instant();
    s.job_async(move |srv| async move {
        let path = rpc_path(DELETE_PATH, dir.as_deref());
        let mut input = json!({ "clearAll": true });
        if let Some(version) = version {
            input["archiveVersion"] = version.into();
        }
        let res = srv
            .write("POST", &path, Some(json!({ "input": input }))).await
            .map(|v| v.get("output").and_then(|o| o.get("ok")).and_then(Value::as_bool).unwrap_or(false))
            .map_err(|e| friendly_error(&e.to_string()));
        Box::new(move |s: &mut App, tx: &mut Tx| {
            if !owns(s, &server) || s.kernel.slots.untracked(&IMAGE_GEN).chat.catalog_epoch != epoch {
                return;
            }
            let err = {
                let st = s.kernel.slots.get_mut(&IMAGE_GEN);
                st.history_op = HistoryOp::Idle;
                match res {
                    Ok(true) => {
                        st.history.clear();
                        st.chat.archive_total = 0;
                        st.chat.archive_version = None;
                        if st.chat.reference.archive().is_some() {
                            st.chat.reference = chat::Reference::None;
                        }
                        st.images.clear();
                        st.images.shrink_to_fit();
                        st.selected_id = None;
                        st.preferred_preview = None;
                        st.bump();
                        None
                    }
                    Ok(false) => {
                        st.bump();
                        Some("图库可能已变化，请刷新后重新确认。".to_owned())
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
