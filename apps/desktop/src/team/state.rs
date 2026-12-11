//! Explicit state machine, RPC wire types, and `App` actions for WeiLai multi-worker teams
//! (`POST /api/rpc/rune.weilai-team/*`).

use std::cell::Cell;
use std::time::Duration;

use opencode_kernel::{OverlayEntry, OverlayEvent, OverlayKind, Slot};
use rune::{TextEdit, Tx};
use serde_json::{Value, json};

use crate::App;
use crate::jobs::Apply;
use crate::pickers::PickerHost as _;

pub const OVERLAY_ID: &str = "dialog.weilai_team_create";
const POLL_INTERVAL_S: f64 = 3.0;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum WorkerStatus {
    #[default]
    Idle,
    Busy,
    Queued,
    Error,
    Archived,
}

impl WorkerStatus {
    pub fn parse(raw: &str) -> Self {
        match raw {
            "busy" => Self::Busy,
            "queued" => Self::Queued,
            "error" => Self::Error,
            "archived" => Self::Archived,
            _ => Self::Idle,
        }
    }

    pub const fn is_archived(self) -> bool {
        matches!(self, Self::Archived)
    }

    pub const fn is_running(self) -> bool {
        matches!(self, Self::Busy | Self::Queued)
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Idle => "空闲",
            Self::Busy => "运行中",
            Self::Queued => "排队中",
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
    pub last_summary: String,
    pub last_report_id: Option<String>,
    pub updated_at: i64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TeamView {
    pub id: String,
    pub lead_session_id: String,
    pub lead_title: String,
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
        let mut label = TextEdit::new(&format!("worker-{next_index}"));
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

#[derive(Clone, Debug, Default)]
pub enum TeamSync {
    #[default]
    Idle,
    Loading { server: String },
    Ready { server: String, teams: Vec<TeamView> },
    Refreshing { server: String, teams: Vec<TeamView> },
    Unavailable { server: String },
}

impl TeamSync {
    pub fn server(&self) -> Option<&str> {
        match self {
            Self::Idle => None,
            Self::Loading { server }
            | Self::Ready { server, .. }
            | Self::Refreshing { server, .. }
            | Self::Unavailable { server } => Some(server.as_str()),
        }
    }

    pub fn teams(&self) -> &[TeamView] {
        match self {
            Self::Ready { teams, .. } | Self::Refreshing { teams, .. } => teams,
            Self::Idle | Self::Loading { .. } | Self::Unavailable { .. } => &[],
        }
    }
}

pub struct TeamStore {
    pub sync: TeamSync,
    pub modal: CreateModalState,
    pub last_poll_s: Cell<f64>,
    pub load_queued_for: std::cell::RefCell<Option<String>>,
}

impl Default for TeamStore {
    fn default() -> Self {
        Self {
            sync: TeamSync::Idle,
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

pub enum SyncEvent {
    EnsureLoaded { server: String },
    Refresh { server: String },
    Loaded { server: String, teams: Vec<TeamView> },
    Failed { server: String },
    UpsertTeam { server: String, team: TeamView },
    RemoveTeam { server: String, team_id: String },
}

pub enum SyncEffect {
    None,
    FetchTeams,
}

fn upsert_team_in(teams: &mut Vec<TeamView>, team: TeamView) {
    if !team.is_active() {
        teams.retain(|t| t.id != team.id);
        return;
    }
    if let Some(slot) = teams.iter_mut().find(|t| t.id == team.id) {
        *slot = team;
    } else {
        teams.insert(0, team);
    }
}

pub fn step_sync(sync: &mut TeamSync, ev: SyncEvent) -> (bool, SyncEffect) {
    match ev {
        SyncEvent::EnsureLoaded { server } => {
            if sync.server() == Some(server.as_str()) {
                return (false, SyncEffect::None);
            }
            *sync = TeamSync::Loading { server };
            (true, SyncEffect::FetchTeams)
        }
        SyncEvent::Refresh { server } => match std::mem::take(sync) {
            TeamSync::Loading { server: cur } if cur == server => {
                *sync = TeamSync::Loading { server: cur };
                (false, SyncEffect::None)
            }
            TeamSync::Refreshing { server: cur, teams } if cur == server => {
                *sync = TeamSync::Refreshing { server: cur, teams };
                (false, SyncEffect::None)
            }
            TeamSync::Ready { server: cur, teams } if cur == server => {
                *sync = TeamSync::Refreshing { server: cur, teams };
                (false, SyncEffect::FetchTeams)
            }
            _ => {
                *sync = TeamSync::Loading { server };
                (true, SyncEffect::FetchTeams)
            }
        },
        SyncEvent::Loaded { server, teams } => {
            let active: Vec<TeamView> = teams.into_iter().filter(TeamView::is_active).collect();
            match std::mem::take(sync) {
                TeamSync::Loading { server: cur } if cur == server => {
                    *sync = TeamSync::Ready { server, teams: active };
                    (true, SyncEffect::None)
                }
                TeamSync::Refreshing { server: cur, teams: prev } if cur == server => {
                    let changed = prev != active;
                    *sync = TeamSync::Ready { server, teams: active };
                    (changed, SyncEffect::None)
                }
                TeamSync::Ready { server: cur, teams: prev } if cur == server => {
                    let changed = prev != active;
                    *sync = TeamSync::Ready { server, teams: active };
                    (changed, SyncEffect::None)
                }
                other => {
                    *sync = other;
                    (false, SyncEffect::None)
                }
            }
        }
        SyncEvent::Failed { server } => match std::mem::take(sync) {
            TeamSync::Loading { server: cur } if cur == server => {
                *sync = TeamSync::Unavailable { server };
                (true, SyncEffect::None)
            }
            TeamSync::Refreshing { server: cur, teams } if cur == server => {
                *sync = TeamSync::Ready { server: cur, teams };
                (false, SyncEffect::None)
            }
            other => {
                *sync = other;
                (false, SyncEffect::None)
            }
        },
        SyncEvent::UpsertTeam { server, team } => {
            let mut teams = match std::mem::take(sync) {
                TeamSync::Ready { server: cur, teams } | TeamSync::Refreshing { server: cur, teams } if cur == server => teams,
                _ => Vec::new(),
            };
            upsert_team_in(&mut teams, team);
            *sync = TeamSync::Ready { server, teams };
            (true, SyncEffect::None)
        }
        SyncEvent::RemoveTeam { server, team_id } => match std::mem::take(sync) {
            TeamSync::Ready { server: cur, mut teams } | TeamSync::Refreshing { server: cur, mut teams } if cur == server => {
                let before = teams.len();
                teams.retain(|t| t.id != team_id);
                let changed = teams.len() != before;
                *sync = TeamSync::Ready { server: cur, teams };
                (changed, SyncEffect::None)
            }
            other => {
                *sync = other;
                (false, SyncEffect::None)
            }
        },
    }
}

pub fn parse_worker(v: &Value) -> Option<TeamWorkerView> {
    let id = v.get("id")?.as_str()?.trim();
    if id.is_empty() {
        return None;
    }
    let session_id = v.get("sessionId").and_then(Value::as_str).unwrap_or_default().to_owned();
    let label = v.get("label").and_then(Value::as_str).unwrap_or(id).to_owned();
    Some(TeamWorkerView {
        id: id.to_owned(),
        session_id,
        label,
        role: v.get("role").and_then(Value::as_str).unwrap_or_default().to_owned(),
        model_key: v.get("modelKey").and_then(Value::as_str).unwrap_or_default().to_owned(),
        variant: v.get("variant").and_then(Value::as_str).unwrap_or_default().to_owned(),
        status: WorkerStatus::parse(v.get("status").and_then(Value::as_str).unwrap_or("idle")),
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

fn parse_mutation_reply(v: &Value) -> Result<Option<TeamView>, String> {
    let out = v.get("output").ok_or_else(|| "服务端未返回团队响应".to_owned())?;
    let ok = out.get("ok").and_then(Value::as_bool).unwrap_or(false);
    if !ok {
        let msg = out.get("error").and_then(Value::as_str).unwrap_or("团队操作失败").to_owned();
        return Err(msg);
    }
    Ok(out.get("team").and_then(parse_team))
}

pub(crate) fn poll(s: &mut App, now: f64, tx: &mut Tx) -> bool {
    if !s.live() || crate::headless() {
        return false;
    }
    let store = s.kernel.slots.untracked(&TEAM_SLOT);
    let has_running = store.sync.teams().iter().any(|t| t.is_active() && t.has_running_worker());
    let active_executing = s.active_session_id().is_some_and(|id| s.session_executing(id));
    if !has_running && !active_executing {
        return false;
    }
    let should_refresh = matches!(store.sync, TeamSync::Ready { .. }) && (now - store.last_poll_s.get() >= POLL_INTERVAL_S);
    if should_refresh {
        store.last_poll_s.set(now);
        s.refresh_teams();
    }
    tx.wake_after(Duration::from_secs(3));
    false
}

impl App {
    fn dispatch_team_sync(&mut self, ev: SyncEvent) -> (bool, SyncEffect) {
        let mut sync = self.kernel.slots.untracked(&TEAM_SLOT).sync.clone();
        let (changed, effect) = step_sync(&mut sync, ev);
        if changed {
            self.kernel.slots.get_mut(&TEAM_SLOT).sync = sync;
        } else {
            // Keep internal Refreshing/Ready state transition without bumping Tracked when identical.
            // Only mutate Tracked if state variant actually needs updating via untracked swap not available;
            // writing through get_mut only when changed avoids needless sidebar/session rebuilds.
            let cur = &self.kernel.slots.untracked(&TEAM_SLOT).sync;
            if std::mem::discriminant(cur) != std::mem::discriminant(&sync) {
                self.kernel.slots.get_mut(&TEAM_SLOT).sync = sync;
            }
        }
        (changed, effect)
    }

    fn run_team_effect(&self, server: String, effect: SyncEffect) {
        if let SyncEffect::FetchTeams = effect {
            self.job(move |srv| {
                let res = srv
                    .write("POST", "/api/rpc/rune.weilai-team/listTeams", Some(json!({ "input": { "includeEnded": false } })))
                    .ok()
                    .and_then(|v| parse_teams_reply(&v));
                Box::new(move |s: &mut App, tx: &mut Tx| {
                    let ev = match res {
                        Some(teams) => SyncEvent::Loaded { server, teams },
                        None => SyncEvent::Failed { server },
                    };
                    let (changed, _) = s.dispatch_team_sync(ev);
                    if changed {
                        tx.instant();
                    }
                }) as Apply
            });
        }
    }

    pub(crate) fn ensure_teams_loaded(&self) {
        let Some(srv) = self.live_server_ref() else { return };
        let store = self.kernel.slots.untracked(&TEAM_SLOT);
        if store.sync.server() == Some(srv.base.as_str()) {
            return;
        }
        let mut queued = store.load_queued_for.borrow_mut();
        if queued.as_deref() == Some(srv.base.as_str()) {
            return;
        }
        *queued = Some(srv.base.clone());
        drop(queued);
        self.later(Box::new(|s: &mut App, _: &mut Tx| {
            let Some(server) = s.live_server_ref().map(|x| x.base.clone()) else { return };
            let (_, effect) = s.dispatch_team_sync(SyncEvent::EnsureLoaded { server: server.clone() });
            s.run_team_effect(server, effect);
        }));
    }

    pub(crate) fn refresh_teams(&mut self) {
        let Some(server) = self.live_server_ref().map(|s| s.base.clone()) else { return };
        let (_, effect) = self.dispatch_team_sync(SyncEvent::Refresh { server: server.clone() });
        self.run_team_effect(server, effect);
    }

    pub(crate) fn active_teams(&self) -> Vec<TeamView> {
        self.ensure_teams_loaded();
        self.kernel
            .slots
            .get(&TEAM_SLOT)
            .sync
            .teams()
            .iter()
            .filter(|t| t.is_active())
            .cloned()
            .collect()
    }

    pub(crate) fn team_for_session(&self, session_id: &str) -> Option<TeamView> {
        self.ensure_teams_loaded();
        self.kernel
            .slots
            .get(&TEAM_SLOT)
            .sync
            .teams()
            .iter()
            .find(|t| t.is_active() && t.contains_session(session_id))
            .cloned()
    }

    pub(crate) fn open_session_by_id(&mut self, session_id: &str, tx: &mut Tx) {
        if session_id.is_empty() {
            return;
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
        let Some(server) = self.live_server_ref().map(|s| s.base.clone()) else { return };
        tx.instant();
        self.job(move |srv| {
            let res = srv
                .write("POST", "/api/rpc/rune.weilai-team/startTeam", Some(json!({ "input": { "leadSessionId": lead_sid } })))
                .map_err(|e| e.to_string())
                .and_then(|v| parse_mutation_reply(&v));
            Box::new(move |s: &mut App, tx: &mut Tx| match res {
                Ok(Some(team)) => {
                    let lead = team.lead_session_id.clone();
                    let _ = s.dispatch_team_sync(SyncEvent::UpsertTeam { server, team });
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
        let Some(server) = self.live_server_ref().map(|s| s.base.clone()) else { return };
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
        self.job(move |srv| {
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
                .write("POST", "/api/rpc/rune.weilai-team/createWorker", Some(body))
                .map_err(|e| e.to_string())
                .and_then(|v| parse_mutation_reply(&v));
            Box::new(move |s: &mut App, tx: &mut Tx| match res {
                Ok(team) => {
                    s.kernel.slots.get_mut(&TEAM_SLOT).modal = CreateModalState::Closed;
                    let _ = s.kernel.step_overlay(OverlayEvent::Close(OVERLAY_ID));
                    if let Some(team) = team {
                        let _ = s.dispatch_team_sync(SyncEvent::UpsertTeam { server, team });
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
            }) as Apply
        });
    }

    #[allow(dead_code)]
    pub(crate) fn send_to_worker(&mut self, worker_id: String, message: String, delivery: &'static str, tx: &mut Tx) {
        let Some(server) = self.live_server_ref().map(|s| s.base.clone()) else { return };
        tx.instant();
        self.job(move |srv| {
            let res = srv
                .write(
                    "POST",
                    "/api/rpc/rune.weilai-team/sendToWorker",
                    Some(json!({ "input": { "workerId": worker_id, "message": message, "delivery": delivery } })),
                )
                .map_err(|e| e.to_string())
                .and_then(|v| parse_mutation_reply(&v));
            Box::new(move |s: &mut App, tx: &mut Tx| match res {
                Ok(Some(team)) => {
                    let _ = s.dispatch_team_sync(SyncEvent::UpsertTeam { server, team });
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
            }) as Apply
        });
    }

    pub(crate) fn interrupt_worker(&mut self, worker_id: String, message: Option<String>, tx: &mut Tx) {
        let Some(server) = self.live_server_ref().map(|s| s.base.clone()) else { return };
        tx.instant();
        self.job(move |srv| {
            let res = srv
                .write(
                    "POST",
                    "/api/rpc/rune.weilai-team/interruptWorker",
                    Some(json!({ "input": { "workerId": worker_id, "message": message } })),
                )
                .map_err(|e| e.to_string())
                .and_then(|v| parse_mutation_reply(&v));
            Box::new(move |s: &mut App, tx: &mut Tx| match res {
                Ok(team) => {
                    if let Some(team) = team {
                        let _ = s.dispatch_team_sync(SyncEvent::UpsertTeam { server, team });
                    } else {
                        s.refresh_teams();
                    }
                    crate::status_toast::say(s, "已发送中断信号", "Worker 当前任务已请求停止");
                    tx.instant();
                }
                Err(msg) => {
                    crate::status_toast::fail(s, "中断 Worker 失败", msg);
                    tx.instant();
                }
            }) as Apply
        });
    }

    pub(crate) fn archive_worker(&mut self, worker_id: String, fallback_lead_sid: Option<String>, tx: &mut Tx) {
        let Some(server) = self.live_server_ref().map(|s| s.base.clone()) else { return };
        tx.instant();
        self.job(move |srv| {
            let res = srv
                .write("POST", "/api/rpc/rune.weilai-team/archiveWorker", Some(json!({ "input": { "workerId": worker_id } })))
                .map_err(|e| e.to_string())
                .and_then(|v| parse_mutation_reply(&v));
            Box::new(move |s: &mut App, tx: &mut Tx| match res {
                Ok(team) => {
                    if let Some(team) = team {
                        let _ = s.dispatch_team_sync(SyncEvent::UpsertTeam { server, team });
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
            }) as Apply
        });
    }

    pub(crate) fn end_team(&mut self, team_id: String, tx: &mut Tx) {
        let Some(server) = self.live_server_ref().map(|s| s.base.clone()) else { return };
        let id_for_remove = team_id.clone();
        tx.instant();
        self.job(move |srv| {
            let res = srv
                .write("POST", "/api/rpc/rune.weilai-team/endTeam", Some(json!({ "input": { "teamId": team_id } })))
                .map_err(|e| e.to_string())
                .and_then(|v| parse_mutation_reply(&v));
            Box::new(move |s: &mut App, tx: &mut Tx| match res {
                Ok(_) => {
                    let _ = s.dispatch_team_sync(SyncEvent::RemoveTeam { server, team_id: id_for_remove });
                    crate::status_toast::say(s, "团队协作已结束", "历史会话记录已保留");
                    tx.instant();
                }
                Err(msg) => {
                    crate::status_toast::fail(s, "结束团队失败", msg);
                    tx.instant();
                }
            }) as Apply
        });
    }
}
