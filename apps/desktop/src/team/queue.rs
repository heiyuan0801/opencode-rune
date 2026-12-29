//! Controls use a queue revision. Never call legacy interruptWorker from a new
//! client: that RPC used to delete all pending messages.
use opencode_feature_inbox::send_failed::receipt::{self, Receipt};
use opencode_kernel::{AppOverlays, KernelBuilder, OverlayRegistration, Slot};
use opencode_kit::client::Server;
use opencode_ui::dialog::TITLE;
use opencode_ui::focus::FocusExt;
use opencode_ui::popup::{self, MenuButton as _};
use opencode_ui::widgets::{BODY, DialogKind, DialogSize, Fit, button, dialog_card, dialog_window, sized_modal};
use rune::{Cx, El, Key, Tx, col, row, spacer, text};
use rune_kit::ButtonVariant;
use serde_json::{Value, json};

use super::create_modal::{build_model_menu, model_display};
use super::state::{TeamView, TeamWorkerView, WorkerStatus, parse_mutation_reply};
use super::sync::SyncEvent;
use crate::App;
use crate::jobs::Apply;
use crate::palette::{Pal, kit};

const MODEL: &str = "team-queue-model";
const OVERLAY: &str = "dialog.weilai_team_queue";
static SLOT: Slot<State> = Slot::new();

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Details {
    pub phase: String,
    pub(super) progress: super::activity::Progress,
    note: String,
    task: String,
    pub(super) receipt: String,
    token: String,
}

impl Details {
    pub fn parse(v: &Value) -> Self {
        let field = |key: &str| v[key].as_str().unwrap_or_default().to_owned();
        Self {
            phase: field("queueState"),
            progress: super::activity::Progress::parse(&v["progress"]),
            note: field("pauseNote"),
            task: field("taskId"),
            receipt: field("receipt"),
            token: field("queueToken"),
        }
    }

    pub(super) fn retained_bytes(&self) -> usize {
        self.phase.capacity() + self.note.capacity() + self.task.capacity() + self.receipt.capacity() + self.token.capacity()
            + size_of_val(self.progress.recent.as_ref())
    }

    pub fn help(&self) -> Option<String> {
        if self.token.is_empty() {
            return Some("请升级协作插件以保留队列并使用安全中断".to_owned());
        }
        (!self.note.is_empty()).then(|| self.note.clone())
    }

    fn evidence(&self) -> String {
        let status = match self.receipt.as_str() {
            "claimed" => "已领取，未取得回执",
            "accepted" => "已接收，投递待核对",
            "delivered" => "已投递，执行结果待核对",
            _ => "未确认",
        };
        format!("{status}  ·  {}", self.task)
    }
}

struct Selection {
    server: String,
    worker: TeamWorkerView,
    model: Option<String>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Action {
    Stop,
    Recheck,
    Resume,
    Clear,
    Reviewed,
    Cancelled,
}

impl Action {
    fn method(self) -> &'static str {
        match self {
            Self::Stop => "stop",
            Self::Recheck => "recheck",
            Self::Resume => "resume",
            Self::Clear => "clear",
            Self::Reviewed => "reviewed",
            Self::Cancelled => "cancelled",
        }
    }
}

#[derive(Default)]
enum State {
    #[default]
    Closed,
    Inspect(Box<Selection>),
    Confirm(Box<Selection>, Action),
}

enum Event {
    Open(Box<Selection>),
    Select(String),
    Choose(Action),
    Approve,
    Close,
}
enum Effect {
    None,
    Open,
    Close,
    Run(Box<Selection>, Action),
}

fn step(state: &mut State, event: Event) -> Effect {
    match (std::mem::take(state), event) {
        (_, Event::Open(target)) => {
            *state = State::Inspect(target);
            Effect::Open
        }
        (State::Inspect(mut target), Event::Select(next)) => {
            target.model = (target.worker.model_key != next).then_some(next);
            *state = State::Inspect(target);
            Effect::None
        }
        (State::Inspect(target), Event::Choose(action @ (Action::Clear | Action::Reviewed | Action::Resume))) => {
            *state = State::Confirm(target, action);
            Effect::None
        }
        (State::Inspect(target), Event::Choose(action)) | (State::Confirm(target, action), Event::Approve) => {
            Effect::Run(target, action)
        }
        (State::Closed, _) => Effect::None,
        (_, Event::Close) => Effect::Close,
        (old, _) => {
            *state = old;
            Effect::None
        }
    }
}

pub(super) fn register(builder: &mut KernelBuilder<App>) {
    builder.register_slot(&SLOT);
    builder.register_overlay(
        OverlayRegistration::<App>::new(OVERLAY)
            .with_render(crate::overlays::layer::DIALOG, |s, cx| view(s, &crate::palette::pal(s.dark(cx)), cx))
            .with_key(|s, ev, tx| {
                if ev.key == Key::Escape && !matches!(s.kernel.slots.untracked(&SLOT), State::Closed) {
                    close(s, tx);
                    return true;
                }
                false
            })
            .with_dismiss(close),
    );
}

fn close(s: &mut App, tx: &mut Tx) {
    transition(s, Event::Close, tx);
}

fn transition(s: &mut App, event: Event, tx: &mut Tx) {
    match step(s.kernel.slots.get_mut(&SLOT), event) {
        Effect::Open => AppOverlays::on_overlay_opened(s, OVERLAY, tx.focused().map(str::to_owned)),
        Effect::Close => AppOverlays::on_overlay_closed(s, OVERLAY),
        Effect::Run(target, action) => {
            AppOverlays::on_overlay_closed(s, OVERLAY);
            execute(s, *target, action);
        }
        Effect::None => {}
    }
    tx.instant();
}

pub(super) fn open(s: &mut App, id: &str, stop: bool, tx: &mut Tx) {
    let Some(server) = s.team_server() else { return };
    let Some(worker) = s.active_teams().iter().flat_map(|t| &t.workers).find(|w| w.id == id).cloned() else { return };
    if worker.queue.token.is_empty() {
        crate::status_toast::say(s, "当前插件不支持保留队列", "请升级协作插件后再操作，未发送中断请求");
    } else if stop {
        execute(s, Selection { server, worker, model: None }, Action::Stop);
    } else {
        transition(s, Event::Open(Box::new(Selection { server, worker, model: None })), tx);
    }
    tx.instant();
}

async fn control(srv: &Server, worker: &TeamWorkerView, action: Action, model: Option<&str>) -> Result<Option<TeamView>, String> {
    let mut input = json!({ "workerId": worker.id, "action": action.method(), "token": worker.queue.token });
    if action == Action::Resume
        && let Some(key) = model
    {
        let items = srv.inbox_items(&worker.session_id).await.map_err(|_| "无法核对待投递消息，请稍后再试".to_owned())?;
        if !items.is_empty() {
            return Err("此会话仍有待投递消息，请处理后再切换模型".to_owned());
        }
        input["modelKey"] = key.into();
    }
    srv.write("POST", "/api/rpc/rune.weilai-team/controlWorker", Some(json!({ "input": input }))).await
        .map_err(|_| "无法确认队列操作结果，请刷新并检查协作插件版本".to_owned())
        .and_then(|reply| parse_mutation_reply(&reply))
}

// SessionDomain in packages/plugin/src/promise/session.ts lacks inbox APIs.
// The client can withdraw *only* the same accepted prompt. A missing message
// alone is never a cancellation receipt, nor permission to replay a claim.
async fn evidence(srv: &Server, worker: &TeamWorkerView) -> Result<Receipt, String> {
    let sid = &worker.session_id;
    let id = &worker.queue.task;
    let safe = |s: &str| s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
    if !sid.starts_with("ses_") || !id.starts_with("msg_") || !safe(sid) || !safe(id) {
        return Err("会话或任务编号不完整".to_owned());
    }
    receipt::read(srv, sid, id).await.map_err(|_| "无法核对本轮消息，已保留队列".to_owned())
}

async fn run(srv: &Server, worker: &TeamWorkerView, action: Action, model: Option<&str>) -> Result<Option<TeamView>, String> {
    if action == Action::Reviewed && !worker.queue.task.is_empty() && matches!(evidence(srv, worker).await?, Receipt::Admitted(_)) {
        return Err("当前任务仍在收件箱，请先中断并撤回".to_owned());
    }
    let team = control(srv, worker, action, model).await?;
    if !matches!(action, Action::Stop | Action::Recheck) {
        return Ok(team);
    }
    let Some(current) = team.as_ref().and_then(|t| t.workers.iter().find(|w| w.id == worker.id)) else { return Ok(team) };
    if current.queue.task.is_empty() || current.queue.task != worker.queue.task {
        return Ok(team);
    }
    match evidence(srv, current).await? {
        Receipt::Admitted(_) if action == Action::Stop => {
            srv.cancel_inbox(&current.session_id, &current.queue.task).await.map_err(|_| "撤回结果待核对，请刷新队列".to_owned())?;
            if matches!(evidence(srv, current).await?, Receipt::Missing) {
                // The inbox.cancelled event may have settled first. Refresh on a version conflict.
                return control(srv, current, Action::Cancelled, None).await;
            }
            Err("任务投递状态已改变，请核对本轮结果".to_owned())
        }
        Receipt::Admitted(_) => Err("当前任务仍待投递，可中断并撤回。后续任务已保留".to_owned()),
        Receipt::Delivered(_) if action == Action::Recheck => Err("服务已收到本轮消息，请在会话中核对执行结果".to_owned()),
        Receipt::Missing if action == Action::Recheck => Err("未找到本轮消息，无法确认是否执行，不会自动重发".to_owned()),
        _ => Ok(team),
    }
}

fn execute(s: &mut App, target: Selection, action: Action) {
    let Selection { server, worker, model } = target;
    if s.team_server().as_deref() != Some(&server) {
        crate::status_toast::say(s, "服务已切换", "未操作原队列");
        return;
    }
    s.job_async(move |srv| async move {
        let result = run(&srv, &worker, action, model.as_deref()).await;
        Box::new(move |s: &mut App, tx: &mut Tx| {
            if s.team_server().as_deref() != Some(&server) {
                return;
            }
            if action == Action::Resume {
                s.fetch_info(&worker.session_id);
            }
            match result {
                Ok(Some(team)) => s.dispatch_team_sync(SyncEvent::UpsertTeam { server, team }),
                Ok(None) => s.refresh_teams(),
                Err(msg) => {
                    crate::status_toast::say(s, "请核对队列状态", msg);
                    s.refresh_teams();
                }
            }
            tx.instant();
        }) as Apply
    });
}

fn view(s: &App, p: &Pal, cx: &Cx<App>) -> Vec<El> {
    let (target, confirm) = match s.kernel.slots.get(&SLOT) {
        State::Closed => return Vec::new(),
        State::Inspect(target) => (target, None),
        State::Confirm(target, action) => (target, Some(*action)),
    };
    let w = &target.worker;
    let k = &kit(p);
    let q = &w.queue;
    let choose = |label: &'static str, key: &'static str, action: Action| {
        button(label, ButtonVariant::Ghost)
            .on_press(move |s: &mut App, tx: &mut Tx| transition(s, Event::Choose(action), tx))
            .build(k)
            .key(key)
    };
    let mut contents = col()
        .w_full()
        .px(18.0)
        .py(16.0)
        .gap(10.0)
        .child(text(format!("{} · 任务队列", w.label)).font(TITLE).color(p.text).truncate())
        .child(text(format!("{}    待发 {} 条", w.status.label(), w.queued_count)).font(BODY).color(p.muted));
    if !q.note.is_empty() {
        contents = contents.child(text(q.note.clone()).font(BODY).color(p.text).wrap());
    }
    if !q.task.is_empty() {
        contents = contents.child(text(q.evidence()).font(BODY).color(p.muted).truncate().help(q.evidence()));
    }
    let selected = target.model.as_deref().unwrap_or(&w.model_key);
    let (provider, name) = model_display(s, Some(selected));
    let model = match provider {
        Some(group) => format!("{group} / {name}"),
        None => name,
    };
    let caption = if target.model.is_some() { "切换到" } else { "会话模型" };
    contents = contents.child(text(format!("{caption}  {model}")).font(BODY).color(p.muted).truncate().help(selected.to_owned()));
    if confirm.is_none() && w.status == WorkerStatus::Paused {
        let current = selected.to_owned();
        contents = contents.child(
            row()
                .key(MODEL)
                .role("button")
                .label("选择继续执行的模型")
                .h(28.0)
                .px(8.0)
                .center_y()
                .radius(5.0)
                .focus_inset(p)
                .fill(p.layer1)
                .hover(p.hover)
                .press(p.pressed)
                .menu_button(MODEL, move |s: &mut App, tx: &mut Tx| {
                    let menu = build_model_menu(s, Some(&current), false);
                    popup::open_drawn(s, menu, MODEL, tx, |s: &mut App, picked, tx| {
                        if let Some(key) = picked {
                            transition(s, Event::Select(key.to_owned()), tx);
                        }
                    });
                })
                .child(text("更换模型").font(BODY).color(p.accent)),
        );
    }
    let mut actions = row()
        .w_full()
        .gap(6.0)
        .center_y()
        .pt(6.0)
        .child(button("取消", ButtonVariant::Ghost).on_press(close).build(k).key("team-queue-close"))
        .child(spacer());
    if let Some(action) = confirm {
        let (body, label) = match action {
            Action::Clear => ("仅清空此智能体尚未派发的任务。当前任务、报告和其他队列均保留。此操作无法撤销。", "确认清空"),
            Action::Reviewed => ("确认已核对会话记录。本轮不会重发，后续任务将保持暂停，直到你手动继续。", "确认已核对"),
            _ => ("继续后，待发任务将按顺序使用上方模型和当前账号。", "确认继续"),
        };
        contents = contents.child(text(body).font(BODY).color(p.text).wrap());
        actions = actions.child(
            button(label, ButtonVariant::Submit)
                .on_press(|s: &mut App, tx: &mut Tx| transition(s, Event::Approve, tx))
                .build(k)
                .key("team-queue-approve"),
        );
    } else {
        if w.queued_count > 0 && q.phase != "legacy" {
            actions = actions.child(choose("清空待发", "team-queue-clear", Action::Clear));
        }
        if w.status == WorkerStatus::Review || w.status == WorkerStatus::Stopping {
            if !q.task.is_empty() {
                actions = actions.child(choose("重新核对", "team-queue-read", Action::Recheck));
            }
            if w.status == WorkerStatus::Review {
                actions = actions.child(choose("已核对", "team-queue-review", Action::Reviewed));
            }
        } else if w.status == WorkerStatus::Paused {
            actions = actions.child(choose("继续", "team-queue-resume", Action::Resume));
        }
    }
    let card = dialog_card(p, DialogKind::Form)
        .key("team-queue")
        .role("dialog")
        .label("智能体任务队列")
        .modal_tx(true, close)
        .child(contents.child(actions));
    sized_modal(OVERLAY, p, DialogSize::Normal, Fit::Content, dialog_window(cx, s.effective_zoom()), card)
}
