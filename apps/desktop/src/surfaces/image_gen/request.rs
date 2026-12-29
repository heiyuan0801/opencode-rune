//! One explicit submission at a time. Only a confirmed result consumes a draft.
#[cfg(not(target_arch = "wasm32"))]
use base64::Engine as _;
use rune::{TextEdit, Tx};
use serde_json::{Value, json};
use std::time::Duration;

use super::chat::{self, Pane, Reference};
use super::source::{active_dir, ensure_image_loaded, friendly_error, parse_image, rpc_path, server_key};
use super::{GenPhase, GeneratedImage, IMAGE_GEN, State};
use crate::App;
use crate::jobs::Apply;

const GENERATE_PATH: &str = "/api/rpc/rune.weilai-chat/generateImage";
const CANCEL_PATH: &str = "/api/rpc/rune.weilai-chat/cancelImage";
const TIMEOUT: Duration = Duration::from_secs(250);

struct GenerateReply {
    ok: bool,
    unconfirmed: bool,
    total: Option<usize>,
    version: Option<String>,
    images: Vec<GeneratedImage>,
    message: Option<String>,
}

fn parse_generate_reply(reply: &Value) -> GenerateReply {
    let out = reply.get("output").unwrap_or(reply);
    let ok = out.get("ok").and_then(Value::as_bool).unwrap_or(false);
    let unconfirmed = out.get("unconfirmed").and_then(Value::as_bool).unwrap_or(false);
    let images =
        out.get("images").and_then(Value::as_array).map(|arr| arr.iter().filter_map(parse_image).collect()).unwrap_or_default();
    let message = out.get("message").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned);
    let total = out["archiveTotal"].as_u64().map(|n| n as usize);
    let version = out["archiveVersion"].as_str().map(str::to_owned);
    GenerateReply { ok, unconfirmed, images, message, total, version }
}

struct Flight {
    id: u64,
    turn: String,
    model: String,
    size: String,
    preview: String,
}
enum Event {
    Start(Flight),
    #[cfg(not(target_arch = "wasm32"))]
    Import {
        id: u64,
        turn: String,
    },
    Cancel,
    Finished {
        id: u64,
        reply: Result<GenerateReply, String>,
    },
}

enum Effect {
    None,
    Cancel(String),
    Load(Vec<String>),
}

fn step(st: &mut State, event: Event) -> Effect {
    match event {
        Event::Start(f) => {
            st.chat.pane = Pane::Thread;
            st.chat.notice = None;
            st.chat.unconfirmed = None;
            st.chat.attempt = Some(chat::Attempt {
                prompt: f.preview.clone(),
                model: f.model.clone(),
                attached: st.chat.reference != Reference::None,
            });
            st.phase = GenPhase::Generating {
                req_id: f.id,
                turn: f.turn,
                model_label: f.model,
                size_label: f.size,
                prompt_preview: f.preview,
            };
        }
        #[cfg(not(target_arch = "wasm32"))]
        Event::Import { id, turn } => {
            st.chat.attempt = None;
            st.chat.notice = None;
            st.phase = GenPhase::Importing { req_id: id, turn };
        }
        Event::Cancel => {
            let GenPhase::Generating { req_id, turn, .. } = &st.phase else { return Effect::None };
            let turn = turn.clone();
            st.phase = GenPhase::Stopping { req_id: *req_id, turn: turn.clone() };
            return Effect::Cancel(turn);
        }
        Event::Finished { id, reply } => {
            let (turn, imported) = match &st.phase {
                GenPhase::Generating { req_id, turn, .. } | GenPhase::Stopping { req_id, turn } if id == *req_id => {
                    (turn.clone(), false)
                }
                #[cfg(not(target_arch = "wasm32"))]
                GenPhase::Importing { req_id, turn } if id == *req_id => (turn.clone(), true),
                _ => return Effect::None,
            };
            match reply {
                Ok(r) if r.ok && !r.images.is_empty() && r.images.iter().all(|i| i.imported == imported) => {
                    let mut ids = Vec::new();
                    for item in r.images.into_iter().rev() {
                        if !st.history.iter().any(|old| old.id == item.id) {
                            st.chat.archive_total += 1;
                        }
                        st.history.retain(|old| old.id != item.id);
                        ids.push(item.id.clone());
                        st.history.insert(0, item);
                    }
                    st.history.truncate(st.chat.history_limit.clamp(60, 360));
                    st.preferred_preview = None;
                    st.selected_id = Some(st.history[0].id.clone());
                    st.chat.reference =
                        if st.history[0].format_tag() != "GIF" && (imported || !st.history[0].model_key.is_empty()) {
                            Reference::Archive(st.history[0].id.clone())
                        } else {
                            Reference::None
                        };
                    st.chat.unconfirmed = None;
                    st.chat.archive_version = r.version;
                    if let Some(total) = r.total {
                        st.chat.archive_total = total;
                    }
                    st.chat.attempt = None;
                    if imported {
                        st.chat.notice = Some("图片已存入本地对话，尚未发送给模型。".into());
                    } else {
                        st.prompt = TextEdit::new("");
                    }
                    st.phase = GenPhase::Idle;
                    return Effect::Load(ids);
                }
                Ok(r) => {
                    if !imported && r.unconfirmed {
                        st.chat.unconfirmed = Some(chat::Pending { turn, reference: st.chat.reference.clone() });
                    }
                    st.phase = GenPhase::Failed(r.message.unwrap_or_else(|| "未收到图片，请核对当前接口和模型。".into()));
                }
                Err(msg) => {
                    if !imported {
                        st.chat.unconfirmed = Some(chat::Pending { turn, reference: st.chat.reference.clone() });
                    }
                    st.phase = GenPhase::Failed(if imported {
                        "未能确认本地导入结果，请刷新历史。".into()
                    } else {
                        msg
                    });
                }
            }
        }
    }
    Effect::None
}

#[cfg(not(target_arch = "wasm32"))]
fn local_reference(path: &str) -> Result<String, &'static str> {
    use std::io::Read as _;
    const LIMIT: u64 = 20 << 20;
    let msg = "无法打开参考图，请重新选择 PNG、JPEG 或 WebP 文件。";
    let meta = std::fs::symlink_metadata(path).map_err(|_| msg)?;
    if !meta.is_file() || meta.len() == 0 {
        return Err(msg);
    }
    if meta.len() > LIMIT {
        return Err("参考图过大，请选择 20 MB 以内的文件。");
    }
    let mut bytes = Vec::with_capacity(meta.len() as usize);
    std::fs::File::open(path).map_err(|_| msg)?.take(LIMIT + 1).read_to_end(&mut bytes).map_err(|_| msg)?;
    if bytes.len() as u64 != meta.len()
        || !matches!(
            image::guess_format(&bytes),
            Ok(image::ImageFormat::Png | image::ImageFormat::Jpeg | image::ImageFormat::WebP)
        )
    {
        return Err(msg);
    }
    Ok(base64::engine::general_purpose::STANDARD.encode(bytes))
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Permission {
    Normal,
    Retry,
    Transfer,
}

pub(super) fn send(s: &mut App, permission: Permission, tx: &mut Tx) {
    let transfer = permission == Permission::Transfer;
    let Some(server) = server_key(s) else {
        crate::status_toast::fail(s, "服务未连接", "已保留提示词及参考图");
        return;
    };
    let dir = active_dir(s);
    let st = s.kernel.slots.get_mut(&IMAGE_GEN);
    if st.phase.is_generating() || st.history_op.is_busy() || st.prompt.text.trim().is_empty() {
        return;
    }
    if st.catalog.is_loading() || st.chat.pane != Pane::Thread {
        return;
    }
    let Some(model) = st.active_model().cloned().filter(|_| st.catalog.server() == Some(&server)) else {
        st.phase = GenPhase::Failed("请选择可用的生图模型，已保留输入。".into());
        st.chat.pane = Pane::Models;
        st.bump();
        tx.instant();
        return;
    };
    if st.chat.unconfirmed.is_some() && permission == Permission::Normal {
        chat::dispatch(s, chat::Event::View(Pane::Retry), tx);
        return;
    }
    let parent = st.chat.reference.archive();
    if let Some(id) = parent {
        let Some(old) = st.history.iter().find(|item| item.id == id && Some(item.thread.as_str()) == st.thread()) else {
            st.phase = GenPhase::Failed("找不到原图，请重新选择参考图。".into());
            st.bump();
            tx.instant();
            return;
        };
        if !transfer && (old.imported || old.model_key != model.key || old.binding != model.binding) {
            let pane = Pane::Transfer { image: id.to_owned(), model: model.key, binding: model.binding };
            chat::dispatch(s, chat::Event::View(pane), tx);
            return;
        }
    }
    let id = st.next_req_id;
    let turn = opencode_kit::client::message_id();
    let modern = !model.binding.is_empty();
    let prompt = st.prompt.text.trim();
    if prompt.chars().count() > 8000 || (!modern && parent.is_some()) {
        st.phase = GenPhase::Failed(
            if !modern && parent.is_some() {
                "服务端版本不支持沿用原图，请更新插件后重试。"
            } else {
                "提示词不能超过 8000 个字符。"
            }
            .to_owned(),
        );
        st.bump();
        tx.instant();
        return;
    }
    let mut input = json!({
        "modelKey": model.key, "prompt": prompt, "size": st.size.as_str(),
        "n": if model.gemini() { 1 } else { st.count },
        "quality": if model.gemini() { "auto" } else { st.quality.as_str() },
    });
    if modern {
        input["binding"] = json!(model.binding);
        input["turnID"] = json!(turn);
        input["threadID"] = json!(st.thread());
        input["referenceID"] = json!(parent);
        input["allowTransfer"] = json!(transfer);
    }
    #[cfg(not(target_arch = "wasm32"))]
    let reference = st.chat.reference.clone();
    let flight =
        Flight { id, turn, model: model.title(), size: st.size.label().to_owned(), preview: prompt.chars().take(2000).collect() };
    st.next_req_id = id.wrapping_add(1);
    step(st, Event::Start(flight));
    st.bump();
    tx.scroll_to_bottom_instant("image-gen-stage-scroll");
    tx.instant();
    s.job_async(move |srv| async move {
        let path = rpc_path(GENERATE_PATH, dir.as_deref());
        let reply = async {
            #[cfg(not(target_arch = "wasm32"))]
            if let Reference::Local(file) = reference {
                if modern {
                    match local_reference(&file) {
                        Ok(bytes) => input["referenceBase64"] = Value::String(bytes),
                        Err(err) => {
                            return Ok(GenerateReply {
                                ok: false,
                                total: None,
                                version: None,
                                images: vec![],
                                unconfirmed: false,
                                message: Some(err.into()),
                            });
                        }
                    }
                } else if srv.is_local() {
                    input["referenceImagePath"] = Value::String(file);
                } else {
                    return Ok(GenerateReply {
                        ok: false,
                        total: None,
                        version: None,
                        images: vec![],
                        unconfirmed: false,
                        message: Some("请升级远程服务后上传参考图。".into()),
                    });
                }
            }
            srv.write_with_timeout("POST", &path, Some(json!({ "input": input })), TIMEOUT).await
                .map(|v| parse_generate_reply(&v))
                .map_err(|e| friendly_error(&e.to_string()))
        }.await;
        finish(server, id, reply)
    });
}

fn finish(server: String, id: u64, reply: Result<GenerateReply, String>) -> Apply {
    Box::new(move |s: &mut App, tx: &mut Tx| {
        if !super::source::owns(s, &server) {
            return;
        }
        let st = s.kernel.slots.get_mut(&IMAGE_GEN);
        let effect = step(st, Event::Finished { id, reply });
        st.bump();
        let visible =
            *s.route == crate::Route::ImageGen && crate::servers::runtime::desired(s) == *crate::servers::runtime::active(s);
        if let Effect::Load(ids) = effect {
            for id in ids {
                ensure_image_loaded(s, &id, tx);
            }
            if visible {
                tx.focus("input", false);
            }
        }
        if visible {
            tx.scroll_to_bottom_instant("image-gen-stage-scroll");
        }
        tx.instant();
    })
}

#[cfg(not(target_arch = "wasm32"))]
pub(super) fn import(s: &mut App, tx: &mut Tx) {
    let Some(server) = server_key(s) else { return };
    if !s.live_server_ref().is_some_and(|srv| srv.is_local()) {
        return;
    }
    let dir = active_dir(s);
    let st = s.kernel.slots.get_mut(&IMAGE_GEN);
    if st.phase.is_generating()
        || st.history_op.is_busy()
        || st.catalog.is_loading()
        || st.catalog.server() != Some(&server)
        || !st.chat.can_import
        || st.chat.unconfirmed.is_some()
    {
        return;
    }
    let Reference::Local(file) = st.chat.reference.clone() else { return };
    let Some(label) = st.chat.reference.label(st) else { return };
    let id = st.next_req_id;
    let turn = opencode_kit::client::message_id();
    let thread = st.thread().map(str::to_owned);
    st.next_req_id = id.wrapping_add(1);
    step(st, Event::Import { id, turn: turn.clone() });
    st.bump();
    tx.instant();
    s.job_async(move |srv| async move {
        let path = rpc_path("/api/rpc/rune.weilai-chat/importImage", dir.as_deref());
        let result = match local_reference(&file) {
            Ok(bytes) if srv.is_local() => {
                let body = json!({ "input": { "turnID": turn, "threadID": thread, "label": label, "referenceBase64": bytes } });
                srv.write_with_timeout("POST", &path, Some(body), Duration::from_secs(40)).await
                    .map(|r| parse_generate_reply(&r))
                    .map_err(|e| friendly_error(&e.to_string()))
            }
            Err(reason) => Ok(GenerateReply {
                ok: false,
                total: None,
                version: None,
                images: vec![],
                unconfirmed: false,
                message: Some(reason.to_owned()),
            }),
            _ => Err("本地服务已变更".to_owned()),
        };
        finish(server, id, result)
    });
}

pub(super) fn cancel(s: &mut App, tx: &mut Tx) {
    let Some(server) = server_key(s) else { return };
    let dir = active_dir(s);
    let st = s.kernel.slots.get_mut(&IMAGE_GEN);
    if st.catalog.server() != Some(&server) {
        return;
    }
    let Effect::Cancel(turn) = step(st, Event::Cancel) else { return };
    st.bump();
    tx.instant();
    s.job_async(move |srv| async move {
        let path = rpc_path(CANCEL_PATH, dir.as_deref());
        let result = srv.write_with_timeout("POST", &path, Some(json!({ "input": { "turnID": turn } })), Duration::from_secs(10)).await;
        Box::new(move |s: &mut App, tx: &mut Tx| {
            if !super::source::owns(s, &server) {
                return;
            }
            let st = s.kernel.slots.get_mut(&IMAGE_GEN);
            let GenPhase::Stopping { turn: active, .. } = &st.phase else { return };
            if *active != turn {
                return;
            }
            st.chat.unconfirmed = Some(chat::Pending { turn, reference: st.chat.reference.clone() });
            let stopped = result.is_ok_and(|v| v["output"]["ok"] == true);
            st.phase = GenPhase::Failed(
                if stopped {
                    "已停止等待，供应商仍可能已受理。请先刷新历史。"
                } else {
                    "未能确认中断结果，请刷新历史后再操作。"
                }
                .into(),
            );
            st.bump();
            tx.instant();
        }) as Apply
    });
}
