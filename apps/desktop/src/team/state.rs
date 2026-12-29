//! Explicit state machine, RPC wire types, and `App` actions for WeiLai multi-worker teams
//! (`POST /api/rpc/rune.weilai-team/*`).

use std::cell::Cell;
use super::sync::{SyncEvent, TeamSync};

use opencode_kernel::{OverlayEntry, OverlayEvent, OverlayKind, Slot};
use opencode_kit::model::ModelRef;
use rune::{TextEdit, Tx};
use serde_json::{Value, json};

use crate::App;
use crate::jobs::Apply;
use crate::pickers::PickerHost as _;

pub const OVERLAY_ID: &str = "dialog.weilai_team_create";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum WorkerStatus {
    #[default]
    Idle,
    Busy,
    Queued,
    Stopping,
    Paused,
    Review,
    Error,
    Archived,
}

impl WorkerStatus {
    pub fn parse(raw: &str, phase: &str) -> Self {
        match phase {
            "manual" | "model" | "failed" => return Self::Paused,
            "unknown" | "legacy" | "stopFailed" => return Self::Review,
            "stopping" => return Self::Stopping,
            _ => {}
        }
        match raw {
            "busy" => Self::Busy,
            "queued" => Self::Queued,
            "error" => Self::Error,
            "archived" => Self::Archived,
            "idle" => Self::Idle,
            _ => Self::Error,
        }
    }

    pub const fn is_archived(self) -> bool {
        matches!(self, Self::Archived)
    }

    pub const fn is_running(self) -> bool {
        matches!(self, Self::Busy | Self::Queued | Self::Stopping)
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Idle => "空闲",
            Self::Busy => "运行中",
            Self::Queued => "排队中",
            Self::Stopping => "停止中",
            Self::Paused => "已暂停",
            Self::Review => "待核对",
            Self::Error => "异常",
            Self::Archived => "已归档",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TeamWorkerView {
    pub id: String,
    pub session_id: String,
    pub label: String,
    pub role: String,
    pub model_key: String,
    pub variant: String,
    pub status: WorkerStatus,
    pub worktree: Option<String>,
    pub queued_count: u32,
    pub(super) queue: Box<super::queue::Details>,
    pub last_summary: String,
    pub last_report_id: Option<String>,
    pub updated_at: i64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TeamView {
    pub id: String,
    pub lead_session_id: String,
    pub lead_title: String,
    pub lead_model: Option<Box<ModelRef>>,
    pub status: String,
    pub created_at: i64,
    pub updated_at: i64,
    pub workers: Vec<TeamWorkerView>,
}

impl TeamView {
    pub fn is_active(&self) -> bool {
        self.status == "active"
    }

    pub fn visible_workers(&self) -> impl Iterator<Item = &TeamWorkerView> {
        self.workers.iter().filter(|w| !w.status.is_archived())
    }

    pub fn visible_worker_count(&self) -> usize {
        self.visible_workers().count()
    }

    pub fn has_running_worker(&self) -> bool {
        self.visible_workers().any(|w| w.status.is_running())
    }

    pub fn contains_session(&self, sid: &str) -> bool {
        self.lead_session_id == sid || self.workers.iter().any(|w| w.session_id == sid)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum SubmitPhase {
    #[default]
    Editing,
    Submitting,
    Failed(String),
}

impl SubmitPhase {
    pub fn busy(&self) -> bool {
        matches!(self, Self::Submitting)
    }
}

#[derive(Clone, Debug)]
pub struct CreateWorkerDraft {
    pub lead_session_id: String,
    pub label: TextEdit,
    pub role: TextEdit,
    pub model_key: Option<String>,
    pub variant: Option<String>,
    pub use_worktree: bool,
    pub initial_task: TextEdit,
    pub phase: SubmitPhase,
}

impl CreateWorkerDraft {
    pub fn new(lead_session_id: String, next_index: usize) -> Self {
        let mut label = TextEdit::new(format!("worker-{next_index}"));
        label.focused = true;
        Self {
            lead_session_id,
            label,
            role: TextEdit::new(""),
            model_key: None,
            variant: None,
            use_worktree: false,
            initial_task: TextEdit::new(""),
            phase: SubmitPhase::Editing,
        }
    }
}

#[derive(Default)]
pub enum CreateModalState {
    #[default]
    Closed,
    Open(Box<CreateWorkerDraft>),
}

impl CreateModalState {
    pub fn is_open(&self) -> bool {
        matches!(self, Self::Open(_))
    }

    pub fn draft(&self) -> Option<&CreateWorkerDraft> {
        match self {
            Self::Open(d) => Some(d),
            Self::Closed => None,
        }
    }

    pub fn draft_mut(&mut self) -> Option<&mut CreateWorkerDraft> {
        match self {
            Self::Open(d) => Some(d),
            Self::Closed => None,
        }
    }
}

pub struct TeamStore {
    pub(super) sync: TeamSync,
    pub(super) bar_fit: super::bar::BarFit,
    pub modal: CreateModalState,
    pub last_poll_s: Cell<f64>,
    pub load_queued_for: std::cell::RefCell<Option<String>>,
}

impl Default for TeamStore {
    fn default() -> Self {
        Self {
            sync: TeamSync::Idle,
            bar_fit: super::bar::BarFit::default(),
            modal: CreateModalState::Closed,
            last_poll_s: Cell::new(0.0),
            load_queued_for: std::cell::RefCell::new(None),
        }
    }
}

pub(crate) static TEAM_SLOT: Slot<TeamStore> = Slot::new();

pub(crate) fn slot_version(s: &App) -> u64 {
    s.kernel.slots.version(&TEAM_SLOT)
}

pub fn parse_worker(v: &Value) -> Option<TeamWorkerView> {
    let id = v.get("id")?.as_str()?.trim();
    if id.is_empty() {
        return None;
    }
    let session_id = v.get("sessionId").and_then(Value::as_str).unwrap_or_default().to_owned();
    let label = v.get("label").and_then(Value::as_str).unwrap_or(id).to_owned();
    let queue = super::queue::Details::parse(v);
    Some(TeamWorkerView {
        id: id.to_owned(),
        session_id,
        label,
        role: v.get("role").and_then(Value::as_str).unwrap_or_default().to_owned(),
        model_key: v.get("modelKey").and_then(Value::as_str).unwrap_or_default().to_owned(),
        variant: v.get("variant").and_then(Value::as_str).unwrap_or_default().to_owned(),
        status: WorkerStatus::parse(v["status"].as_str().unwrap_or_default(), &queue.phase),
        queue: Box::new(queue),
        worktree: v.get("worktree").and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_owned),
        queued_count: v.get("queuedCount").and_then(Value::as_u64).unwrap_or(0) as u32,
        last_summary: v.get("lastSummary").and_then(Value::as_str).unwrap_or_default().to_owned(),
        last_report_id: v.get("lastReportId").and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_owned),
        updated_at: v.get("updatedAt").and_then(Value::as_i64).unwrap_or(0),
    })
}

pub fn parse_team(v: &Value) -> Option<TeamView> {
    let id = v.get("id")?.as_str()?.trim();
    if id.is_empty() {
        return None;
    }
    let workers = v
        .get("workers")
        .and_then(Value::as_array)
        .map(|arr| arr.iter().filter_map(parse_worker).collect())
        .unwrap_or_default();
    Some(TeamView {
        id: id.to_owned(),
        lead_session_id: v.get("leadSessionId").and_then(Value::as_str).unwrap_or_default().to_owned(),
        lead_title: v.get("leadTitle").and_then(Value::as_str).unwrap_or_default().to_owned(),
        lead_model: v["leadModelKey"].as_str().and_then(|key| key.split_once(':')).map(|(provider, id)| {
            Box::new(ModelRef {
                provider: provider.to_owned(),
                id: id.to_owned(),
                variant: v["leadVariant"].as_str().unwrap_or_default().to_owned(),
            })
        }),
        status: v.get("status").and_then(Value::as_str).unwrap_or("active").to_owned(),
        created_at: v.get("createdAt").and_then(Value::as_i64).unwrap_or(0),
        updated_at: v.get("updatedAt").and_then(Value::as_i64).unwrap_or(0),
        workers,
    })
}

pub fn parse_teams_reply(v: &Value) -> Option<Vec<TeamView>> {
    let arr = v.get("output")?.get("teams")?.as_array()?;
    Some(arr.iter().filter_map(parse_team).collect())
}

pub(super) fn parse_mutation_reply(v: &Value) -> Result<Option<TeamView>, String> {
    let out = v.get("output").ok_or_else(|| "服务端未返回团队响应".to_owned())?;
    let ok = out.get("ok").and_then(Value::as_bool).unwrap_or(false);
    if !ok {
        let msg = out.get("error").and_then(Value::as_str).unwrap_or("团队操作失败").to_owned();
        return Err(msg);
    }
    Ok(out.get("team").and_then(parse_team))
}

impl App {
    pub(crate) fn open_session_by_id(&mut self, session_id: &str, tx: &mut Tx) {
        if session_id.is_empty() {
            return;
        }
        // A worker can be opened before its parent was listed. Loading only
        // its page would show the draft fallback rather than the session model
        // and the child status bar (session/composer/subagent-bar.tsx).
        if self.session_untracked(session_id).is_none() {
            self.fetch_info(session_id);
        }
        self.open(session_id, tx);
        tx.instant();
    }

    /// Prefills `/orchestration ` in the composer and focuses it so the user can describe
    /// the task for Orca-style automatic decomposition and multi-worker dispatch.
    pub(crate) fn prefill_orchestration(&mut self, tx: &mut Tx) {
        let cur = self.composer.text.trim_start().to_owned();
        if cur.is_empty() {
            self.composer.insert("/orchestration ");
        } else if !cur.starts_with("/orchestration") {
            let combined = format!("/orchestration {cur}");
            self.composer.clear();
            self.composer.insert(&combined);
        }
        self.composer.focused = true;
        tx.instant();
    }

    #[allow(dead_code)]
    pub(crate) fn start_team_for_active(&mut self, open_modal_after: bool, tx: &mut Tx) {
        let Some(lead_sid) = self.active_session_id().map(str::to_owned) else { return };
        let Some(server) = self.team_server() else { return };
        tx.instant();
        self.job_async(move |srv| async move {
            let res = srv
                .write("POST", "/api/rpc/rune.weilai-team/startTeam", Some(json!({ "input": { "leadSessionId": lead_sid } }))).await
                .map_err(|e| e.to_string())
                .and_then(|v| parse_mutation_reply(&v));
            Box::new(move |s: &mut App, tx: &mut Tx| {
                if s.team_server().as_deref() != Some(&server) { return; }
                match res {
                    Ok(Some(team)) => {
                        let lead = team.lead_session_id.clone();
                        s.dispatch_team_sync(SyncEvent::UpsertTeam { server, team });
                        if open_modal_after {
                            s.open_create_worker_modal(lead, tx);
                        }
                        tx.instant();
                    }
                    Ok(None) => {
                        s.refresh_teams();
                        if open_modal_after {
                            s.open_create_worker_modal(lead_sid, tx);
                        }
                        tx.instant();
                    }
                    Err(msg) => {
                        crate::status_toast::fail(s, "开启团队协作失败", msg);
                        tx.instant();
                    }
                }
            }) as Apply
        });
    }

    pub(crate) fn open_create_worker_modal(&mut self, lead_session_id: String, tx: &mut Tx) {
        let next_idx = self
            .kernel
            .slots
            .untracked(&TEAM_SLOT)
            .sync
            .teams()
            .iter()
            .find(|t| t.lead_session_id == lead_session_id)
            .map_or(1, |t| t.workers.len() + 1);
        self.close_picker(false);
        self.composer.focused = false;
        self.kernel.slots.get_mut(&TEAM_SLOT).modal = CreateModalState::Open(Box::new(CreateWorkerDraft::new(lead_session_id, next_idx)));
        let _ = self.kernel.step_overlay(OverlayEvent::Push(OverlayEntry::new(OVERLAY_ID, OverlayKind::Dialog)));
        tx.instant();
    }

    pub(crate) fn close_create_worker_modal(&mut self, tx: &mut Tx) {
        let busy = self.kernel.slots.untracked(&TEAM_SLOT).modal.draft().is_some_and(|d| d.phase.busy());
        if busy {
            return;
        }
        if !self.kernel.slots.untracked(&TEAM_SLOT).modal.is_open() {
            return;
        }
        self.kernel.slots.get_mut(&TEAM_SLOT).modal = CreateModalState::Closed;
        let _ = self.kernel.step_overlay(OverlayEvent::Close(OVERLAY_ID));
        tx.instant();
    }

    pub(crate) fn submit_create_worker(&mut self, tx: &mut Tx) {
        let Some(server) = self.team_server() else { return };
        let payload = {
            let store = self.kernel.slots.get_mut(&TEAM_SLOT);
            let Some(draft) = store.modal.draft_mut() else { return };
            if draft.phase.busy() {
                return;
            }
            let label = draft.label.text.trim().to_owned();
            if label.is_empty() {
                draft.phase = SubmitPhase::Failed("请填写 Worker 标识（如 frontend / backend）".into());
                tx.instant();
                return;
            }
            let role = draft.role.text.trim().to_owned();
            let initial_task = draft.initial_task.text.trim().to_owned();
            let req = (
                draft.lead_session_id.clone(),
                label,
                role,
                draft.model_key.clone(),
                draft.variant.clone(),
                (!initial_task.is_empty()).then_some(initial_task),
                draft.use_worktree,
            );
            draft.phase = SubmitPhase::Submitting;
            req
        };
        tx.instant();
        let (lead_sid, label, role, model_key, variant, initial_task, use_worktree) = payload;
        let label_toast = label.clone();
        self.job_async(move |srv| async move {
            let body = json!({
                "input": {
                    "leadSessionId": lead_sid,
                    "label": label,
                    "role": role,
                    "modelKey": model_key,
                    "variant": variant,
                    "initialTask": initial_task,
                    "useWorktree": use_worktree,
                }
            });
            let res = srv
                .write("POST", "/api/rpc/rune.weilai-team/createWorker", Some(body)).await
                .map_err(|e| e.to_string())
                .and_then(|v| parse_mutation_reply(&v));
            Box::new(move |s: &mut App, tx: &mut Tx| {
                if s.team_server().as_deref() != Some(&server) { return; }
                match res {
                    Ok(team) => {
                        s.kernel.slots.get_mut(&TEAM_SLOT).modal = CreateModalState::Closed;
                        let _ = s.kernel.step_overlay(OverlayEvent::Close(OVERLAY_ID));
                        if let Some(team) = team {
                            s.dispatch_team_sync(SyncEvent::UpsertTeam { server, team });
                        } else {
                            s.refresh_teams();
                        }
                        crate::status_toast::succeed(s, "已创建 Worker", format!("已加入团队：{label_toast}"));
                        tx.instant();
                    }
                    Err(msg) => {
                        if let Some(d) = s.kernel.slots.get_mut(&TEAM_SLOT).modal.draft_mut() {
                            d.phase = SubmitPhase::Failed(msg);
                        }
                        tx.instant();
                    }
                }
            }) as Apply
        });
    }

    #[allow(dead_code)]
    pub(crate) fn send_to_worker(&mut self, worker_id: String, message: String, delivery: &'static str, tx: &mut Tx) {
        let Some(server) = self.team_server() else { return };
        tx.instant();
        self.job_async(move |srv| async move {
            let res = srv
                .write(
                    "POST",
                    "/api/rpc/rune.weilai-team/sendToWorker",
                    Some(json!({ "input": { "workerId": worker_id, "message": message, "delivery": delivery } })),
                ).await
                .map_err(|e| e.to_string())
                .and_then(|v| parse_mutation_reply(&v));
            Box::new(move |s: &mut App, tx: &mut Tx| {
                if s.team_server().as_deref() != Some(&server) { return; }
                match res {
                    Ok(Some(team)) => {
                        s.dispatch_team_sync(SyncEvent::UpsertTeam { server, team });
                        tx.instant();
                    }
                    Ok(None) => {
                        s.refresh_teams();
                        tx.instant();
                    }
                    Err(msg) => {
                        crate::status_toast::fail(s, "发送消息失败", msg);
                        tx.instant();
                    }
                }
            }) as Apply
        });
    }

    pub(crate) fn archive_worker(&mut self, worker_id: String, fallback_lead_sid: Option<String>, tx: &mut Tx) {
        let Some(server) = self.team_server() else { return };
        tx.instant();
        self.job_async(move |srv| async move {
            let res = srv
                .write("POST", "/api/rpc/rune.weilai-team/archiveWorker", Some(json!({ "input": { "workerId": worker_id } }))).await
                .map_err(|e| e.to_string())
                .and_then(|v| parse_mutation_reply(&v));
            Box::new(move |s: &mut App, tx: &mut Tx| {
                if s.team_server().as_deref() != Some(&server) { return; }
                match res {
                    Ok(team) => {
                        if let Some(team) = team {
                            s.dispatch_team_sync(SyncEvent::UpsertTeam { server, team });
                        } else {
                            s.refresh_teams();
                        }
                        if let Some(lead) = fallback_lead_sid {
                            s.open_session_by_id(&lead, tx);
                        }
                        crate::status_toast::say(s, "已归档 Worker", "可随时在团队中创建新 Worker");
                        tx.instant();
                    }
                    Err(msg) => {
                        crate::status_toast::fail(s, "归档 Worker 失败", msg);
                        tx.instant();
                    }
                }
            }) as Apply
        });
    }

    pub(crate) fn end_team(&mut self, team_id: String, tx: &mut Tx) {
        let Some(server) = self.team_server() else { return };
        let id_for_remove = team_id.clone();
        tx.instant();
        self.job_async(move |srv| async move {
            let res = srv
                .write("POST", "/api/rpc/rune.weilai-team/endTeam", Some(json!({ "input": { "teamId": team_id } }))).await
                .map_err(|e| e.to_string())
                .and_then(|v| parse_mutation_reply(&v));
            Box::new(move |s: &mut App, tx: &mut Tx| {
                if s.team_server().as_deref() != Some(&server) { return; }
                match res {
                    Ok(_) => {
                        s.dispatch_team_sync(SyncEvent::RemoveTeam { server, team_id: id_for_remove });
                        crate::status_toast::say(s, "团队协作已结束", "历史会话记录已保留");
                        tx.instant();
                    }
                    Err(msg) => {
                        crate::status_toast::fail(s, "结束团队失败", msg);
                        tx.instant();
                    }
                }
            }) as Apply
        });
    }
}
