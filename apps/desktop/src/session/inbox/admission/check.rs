//! Read-only checks shared by composer submission and the durable outbox. The inbox is
//! inspected before the exact message (packages/app/src/composer/submit.ts, applySelection).
use std::collections::BTreeSet;

use opencode_feature_inbox::send_failed::receipt::{self, Receipt};
use opencode_kit::client::Server;
use opencode_kit::integration::location_query;
use opencode_kit::model::{InboxRead, ModelRef, Transcript};
use opencode_kit::prompt::Admission;
use serde_json::json;
use opencode_pickers::same_model;
use rune_sha::{Sha256, hex_lower};

pub(super) const UNAVAILABLE: &str = "当前模型不可用，请手动切换模型后重试";
pub(super) const UNKNOWN: &str = "尚未确认模型或服务权限，请连接服务后重试";
pub(super) const CHANGED: &str = "服务、项目或账号已变化，请核对原消息后重新发送";
pub(super) const RECEIPT: &str = "无法确认消息回执，已暂停此会话的补发";
pub(super) const QUEUE: &str = "排队消息或模型已变化，请手动重试并确认";

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Request {
    pub server: String,
    pub directory: String,
    pub session: Option<String>,
    pub target: ModelRef,
    pub switch: bool,
    pub pending: BTreeSet<String>,
}

pub(super) struct CheckedReceipt {
    receipt: Receipt,
    read: InboxRead,
    since: u64,
}

pub(super) enum Outcome {
    Accepted(CheckedReceipt),
    Eligible(Box<Admission>),
}

async fn verify_model(server: &Server, directory: &str, model: &ModelRef) -> Result<String, &'static str> {
    if model.provider.is_empty() || model.id.is_empty() {
        return Err(UNAVAILABLE);
    }
    let query = location_query((!directory.is_empty()).then_some(directory));
    let catalog = server.get(&format!("/api/model{query}")).await.map_err(|_| UNKNOWN)?;
    let listed = catalog["data"].as_array().ok_or(UNKNOWN)?;
    let entry = listed.iter().find(|m| m["providerID"] == model.provider && m["id"] == model.id).ok_or(UNAVAILABLE)?;
    if entry["enabled"] == false || entry["name"].as_str().is_some_and(|s| s.ends_with("（目录已过期）")) {
        return Err(UNAVAILABLE);
    }
    let provider = model.provider.as_str();
    if provider.starts_with("custom-openai-") {
        let list = server
            .write("POST", &format!("/api/rpc/rune.custom-openai/list{query}"), Some(json!({"input": {}}))).await
            .map_err(|_| UNKNOWN)?;
        let item =
            list["output"]["providers"].as_array().ok_or(UNKNOWN)?.iter().find(|p| p["id"] == provider).ok_or(UNAVAILABLE)?;
        if item["discovery"] == "loading" {
            return Err(UNKNOWN);
        }
        let contains = |field: &str| item[field].as_array().is_some_and(|ids| ids.iter().any(|id| id == &model.id));
        let protocol = match item.get("protocol") {
            Some(value) => value.as_str().ok_or(UNKNOWN)?,
            None => "compatible",
        };
        if protocol != "compatible"
            || contains("staleModels")
            || item["discovery"] == "unauthorized"
            || item["discovery"] == "changed"
        {
            return Err(UNAVAILABLE);
        }
        if let Some(value) = item.get("revision") {
            if !contains("remoteModels") && !contains("unverifiedModels") {
                return Err(UNAVAILABLE);
            }
            let revision = value.as_str().filter(|v| !v.trim().is_empty()).ok_or(UNKNOWN)?;
            let endpoint = item["baseURL"].as_str().filter(|v| !v.trim().is_empty()).ok_or(UNKNOWN)?;
            // Same tuple as providerModels in weilai-chat.ts. Hand-edited URLs can
            // retain their revision. Never journal the URL or trust revision-only rows.
            let binding = json!([provider, revision, protocol, endpoint]).to_string();
            return Ok(format!("custom:v2:{}", hex_lower(&Sha256::digest(binding.as_bytes()))));
        }
        // Older plugins expose no stable authorization identity. Foreground sends can
        // still use them, but their ambiguous deliveries must never be resumed silently.
        return Ok(String::new());
    }
    if provider == "weilai-chat" || provider.starts_with("weilai-chat-group-") {
        let body = json!({"input": {"provider": provider, "model": model.id}});
        let access = server.write("POST", &format!("/api/rpc/rune.weilai-chat/modelAccess{query}"), Some(body)).await;
        let out = match access {
            Ok(reply) => reply,
            Err(err) if err.to_string().contains("modelAccess") && err.status() == Some(400) => return Ok(String::new()),
            Err(_) => return Err(UNKNOWN),
        };
        let data = &out["output"];
        if data["available"] != true {
            return Err(UNAVAILABLE);
        }
        return data["owner"].as_str().filter(|id| !id.is_empty()).map(|id| format!("weilai:{id}")).ok_or(UNKNOWN);
    }
    Ok(format!("provider:{provider}"))
}

pub(super) async fn review(
    server: &Server,
    req: &Request,
    pending_read: Option<(&str, InboxRead)>,
    creating: bool,
    queued: bool,
) -> Result<Outcome, &'static str> {
    if server.project_scope() != req.server {
        return Err(CHANGED);
    }
    let mut pending = req.pending.clone();
    let mut previous = None;
    let mut previous_agent = String::new();
    let mut existing = req.session.as_deref();
    let receipt_id = pending_read.as_ref().map(|(id, _)| *id);
    if let (Some(session), Some((id, read))) = (existing, pending_read) {
        let since = read.stamp();
        match receipt::read(server, session, id).await {
            Ok(Receipt::Missing) if !creating => {}
            Ok(Receipt::Missing) => return Err("目标会话已创建，请核对会话后重试"),
            Ok(receipt) => return Ok(Outcome::Accepted(CheckedReceipt { receipt, read, since })),
            Err(e) if creating && receipt::missing(&e, "SessionNotFoundError") => existing = None,
            Err(_) => return Err(RECEIPT),
        }
    }
    let mut directory = req.directory.clone();
    if let Some(session) = existing {
        let info = server.fetch_session(session).await.map_err(|_| UNKNOWN)?;
        if info.id.as_str() != session {
            return Err(CHANGED);
        }
        if !info.directory.is_empty() {
            if !directory.is_empty() && info.directory.as_str() != directory {
                return Err(CHANGED);
            }
            directory = info.directory.as_str().to_owned();
        }
        previous = info.model.as_deref().cloned();
        previous_agent.push_str(info.agent.as_str());
        if !queued && !req.switch && receipt_id.is_some() && previous.as_ref().is_some_and(|m| !same_model(m, &req.target)) {
            return Err(QUEUE);
        }
        if req.switch && !previous.as_ref().is_some_and(|m| same_model(m, &req.target)) {
            for item in server.inbox_items(session).await.map_err(|_| RECEIPT)? {
                if item["type"] != "user" || item["delivery"] != "queue" {
                    continue;
                }
                let id = item["id"].as_str().filter(|id| !id.is_empty()).ok_or(RECEIPT)?;
                if Some(id) != receipt_id {
                    pending.insert(id.to_owned());
                }
            }
        } else {
            pending.clear();
        }
    } else {
        pending.clear();
    }
    let owner = verify_model(server, &directory, &req.target).await?;
    let unbound_once = owner.is_empty();
    Ok(Outcome::Eligible(Box::new(Admission {
        server: req.server.clone(),
        directory,
        model: req.target.clone(),
        owner,
        unbound_once,
        previous,
        previous_agent,
        affected: pending.into_iter().collect(),
    })))
}

pub(super) fn consume_receipt(s: &mut crate::App, id: &str, session: &str, checked: CheckedReceipt) {
    let CheckedReceipt { receipt, read, since } = checked;
    if !s.inboxes.get(session).is_some_and(|inbox| inbox.owns_background_read(&read)) {
        return;
    }
    if s.unsent
        .get(id)
        .is_none_or(|row| row.session != session || row.phase == opencode_feature_inbox::send_failed::Phase::Accepted)
    {
        return;
    }
    match receipt {
        Receipt::Admitted(items) => {
            s.inbox_listed(session, &items, since);
        }
        Receipt::Delivered(msg) => {
            // A parked session may have no page to refresh. Apply the exact server
            // message to its own transcript before retiring the local echo.
            s.transcripts
                .entry(session.to_owned())
                .or_insert_with(|| Transcript::new(session.to_owned(), vec![]))
                .merge(vec![*msg]);
            if let Some(inbox) = s.inboxes.get_mut(session) {
                inbox.remove(id);
            }
            opencode_feature_inbox::send_failed::accept_send(s, session, id);
            if crate::servers::runtime::desired(s) == *crate::servers::runtime::active(s)
                && s.active_session_id() == Some(session)
            {
                s.resync_view();
            }
        }
        Receipt::Missing => {}
    }
    if let Some(inbox) = s.inboxes.get_mut(session) {
        inbox.end_background_read(read);
    }
}
