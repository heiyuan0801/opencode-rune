//! Per-project operating mode and explicitly saved references. The server is
//! authoritative. A change always carries the revision the user actually saw.
use std::time::Duration;

use opencode_kernel::{Feature, KernelBuilder, OverlayRegistration, Slot};
use opencode_kit::{client::Server, integration::location_query, wire_error::WireError};
use opencode_ui::dialog::{TITLE, dialog_close_button};
use opencode_ui::focus::FocusExt;
use opencode_ui::widgets::{BODY, DialogKind, DialogSize, Fit, button, dialog_card, dialog_window, sized_modal};
use rune::{Cx, El, Key, KeyEvent, TextEdit, TextStyle, Tx, col, el, row, spacer, text};
use rune_kit::{ButtonVariant, TextInput};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{App, jobs::Apply, palette::{Pal, kit}, pickers::PickerHost as _};

const OVERLAY: &str = "dialog.weilai_workspace";
const MUTED: TextStyle = TextStyle::new(12.0, 450.0).lh(17.0);
const LABEL: TextStyle = TextStyle::new(13.0, 580.0).lh(18.0);
const CATEGORIES: [(&str, &str); 4] = [("habit", "编程习惯"), ("style", "审美偏好"), ("architecture", "项目架构"), ("decision", "历史决策")];
static WORKSPACE: Slot<State> = Slot::new();

#[derive(Deserialize)]
struct Note {
    id: String,
    text: String,
    category: String,
    pinned: bool,
}

#[derive(Deserialize)]
struct Stats {
    route: String,
    available: usize,
    shown: usize,
    before: usize,
    after: usize,
    memories: usize,
    names: Vec<String>,
}

#[derive(Deserialize)]
struct Project {
    project: String,
    revision: String,
    mode: String,
    enabled: bool,
    memories: Vec<Note>,
    stats: Option<Stats>,
    error: Option<String>,
}

struct Target {
    scope: String,
    base: String,
    directory: String,
    session: Option<String>,
}

fn location(s: &App) -> (&str, Option<&str>) {
    match &*s.route {
        crate::Route::Session { id, .. } => (s.session_untracked(id).map_or("", |se| se.directory.as_str()), Some(id)),
        _ => (s.draft_dir(), None),
    }
}

impl Target {
    fn active(s: &App) -> Option<Self> {
        let (directory, session) = location(s);
        let srv = s.live_server_ref().filter(|_| !directory.is_empty())?;
        Some(Self {
            scope: srv.project_scope().to_owned(), base: srv.base.clone(),
            directory: directory.to_owned(), session: session.map(str::to_owned),
        })
    }

    fn matches(&self, s: &App) -> bool {
        location(s) == (&self.directory, self.session.as_deref())
            && s.live_server_ref().is_some_and(|srv| self.scope == srv.project_scope() && self.base == srv.base)
            && crate::servers::runtime::desired(s) == *crate::servers::runtime::active(s)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase { Ready, Reading, Changing, Saving }

struct Form {
    target: Option<Target>,
    project: Option<Project>,
    phase: Phase,
    category: usize,
    draft: TextEdit,
    editing: Option<String>,
    deleting: Option<String>,
    error: Option<String>,
}

impl Form {
    fn new(target: Option<Target>) -> Self {
        Self {
            target, project: None, phase: Phase::Ready, category: 0, draft: TextEdit::new(""),
            editing: None, deleting: None, error: None,
        }
    }

    fn clear(&mut self) {
        self.editing = None;
        self.deleting = None;
        self.draft = TextEdit::new("");
        self.error = None;
    }
}

#[derive(Default)]
struct State {
    seq: u64,
    form: Option<Box<Form>>,
}

#[derive(Clone)]
enum Action {
    Reload,
    Mode(&'static str),
    Enable,
    Select(usize),
    Save,
    Cancel,
    Edit(String),
    Pin(String),
    Delete(String),
    Confirm(String),
}

enum Event {
    Open(Option<Target>, Option<String>),
    Act(Action),
    Completed(u64, Box<Result<Project, String>>),
    Close,
}

enum Effect {
    Opened,
    Closed,
    Send { seq: u64, change: bool, input: Value },
}

fn request(form: &mut Form, action: Action) -> Option<Value> {
    if form.phase != Phase::Ready { return None; }
    form.error = None;
    if let Action::Reload = action {
        form.phase = Phase::Reading;
        return Some(json!({}));
    }
    let data = form.project.as_ref()?;
    let mut value = match action {
        Action::Reload => return None,
        Action::Select(index) => {
            form.category = index;
            form.deleting = None;
            return None;
        }
        Action::Edit(id) => {
            let note = data.memories.iter().find(|m| m.id == id)?;
            form.category = category(&note.category);
            form.editing = Some(id);
            form.deleting = None;
            form.draft = TextEdit::new(&note.text);
            form.draft.focused = true;
            return None;
        }
        Action::Cancel => {
            if form.deleting.take().is_none() { form.clear(); }
            return None;
        }
        Action::Delete(id) => {
            form.deleting = Some(id);
            return None;
        }
        Action::Confirm(id) if form.deleting.as_deref() == Some(&id) => json!({"action":"delete", "id":id}),
        Action::Confirm(_) => return None,
        Action::Pin(id) => json!({"action":"pin", "id":id}),
        Action::Mode(mode) => json!({"action":"mode", "mode":mode}),
        Action::Enable => json!({"action":"enable", "enabled":!data.enabled}),
        Action::Save => {
            let text = form.draft.text.trim();
            if text.is_empty() || text.chars().count() > 300 {
                form.error = Some("每条记忆请填写 1 到 300 个字".to_owned());
                return None;
            }
            let mut v = json!({"action":"save", "category":CATEGORIES[form.category].0, "text":text});
            if let Some(id) = &form.editing { v["id"] = json!(id); }
            form.phase = Phase::Saving;
            v
        }
    };
    if form.phase != Phase::Saving { form.phase = Phase::Changing; }
    value["revision"] = json!(data.revision);
    Some(value)
}

fn step(state: &mut State, event: Event) -> Vec<Effect> {
    let action = match event {
        Event::Open(target, selection) => {
            let mut form = Box::new(Form::new(target));
            if let Some(text) = selection {
                form.category = category("decision");
                form.draft = TextEdit::new(&text);
            }
            if form.target.is_none() {
                form.error = Some("请先连接服务并打开项目目录。".into());
                state.form = Some(form);
                return vec![Effect::Opened];
            }
            state.form = Some(form);
            let mut effects = step(state, Event::Act(Action::Reload));
            effects.insert(0, Effect::Opened);
            return effects;
        }
        Event::Close => {
            state.form = None;
            return vec![Effect::Closed];
        }
        Event::Completed(seq, result) => {
            let Some(form) = state.form.as_mut().filter(|_| seq == state.seq) else { return Vec::new() };
            match *result {
                Err(error) => form.error = Some(error),
                Ok(mut project) => {
                    if project.error.is_none() && form.phase == Phase::Saving { form.clear(); }
                    if form.editing.as_ref().is_some_and(|id| !project.memories.iter().any(|m| &m.id == id)) {
                        form.editing = None;
                    }
                    form.deleting = None;
                    form.error = project.error.take();
                    form.project = Some(project);
                }
            }
            form.phase = Phase::Ready;
            return Vec::new();
        }
        Event::Act(a) => a,
    };
    let Some(form) = state.form.as_mut() else { return Vec::new() };
    let change = !matches!(action, Action::Reload);
    let Some(mut input) = request(form, action) else { return Vec::new() };
    if let Some(session) = form.target.as_ref().and_then(|target| target.session.as_ref()) {
        input["sessionID"] = json!(session);
    }
    state.seq = state.seq.wrapping_add(1);
    vec![Effect::Send { seq: state.seq, change, input }]
}

// RPC registration trails the first activation of a new location. Only replay
// reads during that short window. A timed out change may have committed.
pub(super) async fn read_rpc(srv: &Server, path: &str, body: Value) -> Result<Value, WireError> {
    for wait in [80, 160, 320, 640] {
        match srv.write("POST", path, Some(body.clone())).await {
            Err(e) if matches!(e.status(), Some(400 | 503)) => opencode_kit::async_task::sleep_async(Duration::from_millis(wait)).await,
            done => return done,
        }
    }
    srv.write("POST", path, Some(body)).await
}

async fn rpc(srv: &Server, dir: &str, change: bool, input: Value) -> Result<Project, String> {
    let method = if change { "change" } else { "read" };
    let path = format!("/api/rpc/rune.weilai-workspace/{method}{}", location_query(Some(dir)));
    let body = json!({ "input": input });
    let response = if change { srv.write("POST", &path, Some(body)).await } else { read_rpc(srv, &path, body).await };
    let mut data = response.map_err(|_| {
        if change { "无法确认保存结果，请刷新后核对。输入内容已保留。" }
        else { "无法读取项目设置，请确认已启用「项目助手」插件并重启服务。" }.to_owned()
    })?;
    let output = if let Some(value) = data.get_mut("output") { value.take() } else { data };
    serde_json::from_value(output).map_err(|_| "项目设置格式无效，请更新服务端插件。".to_owned())
}

fn dispatch(s: &mut App, event: Event, tx: &mut Tx) {
    let state = s.kernel.slots.untracked(&WORKSPACE);
    if matches!(&event, Event::Completed(seq, _) if *seq != state.seq || state.form.is_none()) { return; }
    let switched = state.form.as_ref().and_then(|f| f.target.as_ref()).is_some_and(|t| !t.matches(s));
    let event = if switched && !matches!(&event, Event::Open(..)) { Event::Close } else { event };
    let effects = step(s.kernel.slots.get_mut(&WORKSPACE), event);
    tx.instant();
    for effect in effects {
        match effect {
            Effect::Opened => {
                s.close_picker(false);
                s.composer.focused = false;
                opencode_kernel::AppOverlays::on_overlay_opened(s, OVERLAY, tx.focused().map(str::to_owned));
            }
            Effect::Closed => {
                opencode_kernel::AppOverlays::on_overlay_closed(s, OVERLAY);
                if crate::auto_focus_composer(tx) { s.composer.focused = s.has_composer() && !s.settings_open(); }
            }
            Effect::Send { seq, input, change } => {
                let Some(target) = s.kernel.slots.untracked(&WORKSPACE).form.as_ref().and_then(|f| f.target.as_ref()) else { continue };
                let dir = target.directory.clone();
                s.job_async(move |srv| async move {
                    let result = Box::new(rpc(&srv, &dir, change, input).await);
                    Box::new(move |s: &mut App, tx: &mut Tx| dispatch(s, Event::Completed(seq, result), tx)) as Apply
                });
            }
        }
    }
}

pub fn open(s: &mut App, tx: &mut Tx) {
    dispatch(s, Event::Open(Target::active(s), None), tx);
}

/// A selection or message is a draft. Only an explicit save can make it a
/// project preference, and opening this editor never consumes the chat draft.
pub(crate) fn from_message(s: &mut App, session: &str, selected: &str, tx: &mut Tx) {
    let Some(target) = Target::active(s).filter(|t| t.session.as_deref() == Some(session) && t.matches(s)) else { return };
    let text = selected.trim();
    if text.is_empty() { return; }
    if text.chars().nth(300).is_some() {
        crate::status_toast::say(s, "这段内容超过了 300 字", "请选择要记住的部分，再点「存为项目记忆」。");
        return;
    }
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    crate::quote::typed(s, tx);
    dispatch(s, Event::Open(Some(target), Some(text)), tx);
}

fn close(s: &mut App, tx: &mut Tx) {
    dispatch(s, Event::Close, tx);
}

fn key(s: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    let Some(form) = s.kernel.slots.get(&WORKSPACE).form.as_ref() else { return false };
    if ev.key != Key::Escape { return false; }
    if form.deleting.is_some() || form.editing.is_some() { dispatch(s, Event::Act(Action::Cancel), tx); }
    else { close(s, tx); }
    true
}

fn category(value: &str) -> usize {
    CATEGORIES.iter().position(|(key, _)| value == *key).unwrap_or_default()
}

fn control(p: &Pal, key: &'static str, label: &'static str, variant: ButtonVariant, busy: bool, action: Action) -> El {
    button(label, variant).disabled(busy)
        .on_press(move |s: &mut App, tx: &mut Tx| {
            let edit = matches!(action, Action::Edit(_));
            dispatch(s, Event::Act(action.clone()), tx);
            if edit { tx.scroll_to("project-scroll", 0.0, 0.0); }
        })
        .build(&kit(p)).key(key)
}

fn tab(p: &Pal, key: &'static str, label: &'static str, active: bool, busy: bool, action: Action) -> El {
    let node = row().key(key).role("tab").label(label).grow(1.0).h(30.0).center().radius(6.0).focus_inset(p)
        .child(text(label).font(LABEL).color(if active { p.text } else { p.muted }));
    if active { return node.fill(p.bg_base).border(1.0, p.border).border_layout(); }
    if busy { return node; }
    node.hover(p.hover).press(p.pressed)
        .on_press(move |s: &mut App, tx: &mut Tx| dispatch(s, Event::Act(action.clone()), tx))
}

fn modes(p: &Pal, data: &Project, busy: bool) -> El {
    let hint = match data.mode.as_str() {
        "light" => "优先直接完成，最多推荐 3 个技能。你点名的技能始终保留。",
        "full" => "保留全部可用技能说明，适合深度规划、审查和跨模块协作。",
        _ => "简单任务走轻量模式。复杂任务增加相关技能，先规划再复核。",
    };
    let mut tabs = row().w_full().gap(3.0).padding(3.0).radius(8.0).fill(p.layer2);
    for (value, label) in [("auto", "自动"), ("light", "轻量"), ("full", "完整")] {
        tabs = tabs.child(tab(p, value, label, data.mode == value, busy, Action::Mode(value)));
    }
    let mut area = col().w_full().gap(8.0)
        .child(text("运行模式").font(LABEL).color(p.text))
        .child(tabs)
        .child(text(hint).font(MUTED).color(p.muted).wrap());
    if let Some(stats) = &data.stats {
        let route = match stats.route.as_str() {
            "light" => "轻量", "deep" => "深入", "full" => "完整", _ => "按需",
        };
        let mut summary = format!("上次请求 · {route}  ·  技能 {} / {}  ·  带入 {} 条记忆", stats.shown, stats.available, stats.memories);
        if stats.before > stats.after { summary.push_str(&format!("  ·  少 {} 字符", stats.before - stats.after)); }
        let mut report = col().key("last-request").w_full().radius(8.0).px(12.0).py(9.0).gap(4.0).fill(p.layer2)
            .child(text(summary).font(MUTED).color(p.text).wrap());
        if !stats.names.is_empty() && stats.shown < stats.available {
            report = report.child(text(stats.names.join("  ·  ")).font(MUTED).color(p.muted).wrap());
        }
        area = area.child(report);
    }
    area
}

fn editor(p: &Pal, form: &Form, data: &Project, busy: bool) -> El {
    let edit = form.editing.is_some();
    let count = data.memories.len();
    let toggle = if data.enabled { "暂停带入" } else { "启用记忆" };
    let heading = row().w_full().center_y().gap(8.0)
        .child(text("项目记忆").font(LABEL).color(p.text))
        .child(text(format!("{count} / 32")).font(MUTED).color(p.muted))
        .child(spacer())
        .child(control(p, "memory-toggle", toggle, ButtonVariant::Ghost, busy, Action::Enable));
    let hint = if data.enabled {
        "仅保存你在这里添加的内容。每次最多向当前模型提供 8 条，优先使用置顶项。"
    } else {
        "已暂停向模型提供项目记忆。你仍可编辑和删除已有记录。"
    };
    let mut tabs = row().w_full().radius(8.0).padding(3.0).gap(3.0).fill(p.layer2);
    for (i, (key, label)) in CATEGORIES.iter().enumerate() {
        tabs = tabs.child(tab(p, key, label, i == form.category, busy, Action::Select(i)));
    }
    let placeholder = [
        "例如，优先使用现有依赖，修改后做本地构建",
        "例如，偏好暖灰背景、深色文字和小圆角",
        "例如，前端用 Vue，服务端用 Rust，接口放在 api 目录",
        "例如，为兼容旧版本，保留原有文件格式",
    ][form.category];
    let input = TextInput::new(&form.draft).large().spellcheck(false).disabled(busy)
        .label("项目记忆内容").placeholder(placeholder).width(None)
        .on_edit_opt(|s: &mut App| s.kernel.slots.get_mut(&WORKSPACE).form.as_mut().map(|f| &mut f.draft))
        .on_submit(|s: &mut App, tx: &mut Tx| dispatch(s, Event::Act(Action::Save), tx))
        .build(&kit(p)).key("memory-text");
    let mut tools = row().w_full().gap(6.0).center_y()
        .child(text("每条限 300 字，请勿填写密码或密钥。").font(MUTED).color(p.muted).wrap())
        .child(spacer());
    if edit {
        tools = tools.child(control(p, "memory-cancel", "取消编辑", ButtonVariant::Ghost, busy, Action::Cancel));
    }
    let save = control(p, "memory-save", if edit { "保存修改" } else { "添加记忆" }, ButtonVariant::Submit, busy, Action::Save);
    col().w_full().gap(8.0)
        .child(heading)
        .child(text(hint).font(MUTED).color(if data.enabled { p.muted } else { p.text }).wrap())
        .child(tabs).child(input).child(tools.child(save.busy(form.phase == Phase::Saving)))
}

fn note(p: &Pal, item: &Note, form: &Form, busy: bool) -> El {
    let deleting = form.deleting.as_ref() == Some(&item.id);
    let mut actions = row().w_full().center_y().gap(4.0)
        .child(text(CATEGORIES[category(&item.category)].1).font(MUTED).color(p.muted))
        .child(spacer());
    if deleting {
        actions = actions
            .child(text("删除这条记忆？").font(MUTED).color(p.danger))
            .child(control(p, "cancel", "取消", ButtonVariant::Ghost, busy, Action::Cancel))
            .child(control(p, "confirm", "确认删除", ButtonVariant::Danger, busy, Action::Confirm(item.id.clone())));
    } else {
        actions = actions
            .child(control(p, "pin", if item.pinned { "取消置顶" } else { "置顶" }, ButtonVariant::Ghost, busy, Action::Pin(item.id.clone())))
            .child(control(p, "edit", "编辑", ButtonVariant::Ghost, busy, Action::Edit(item.id.clone())))
            .child(control(p, "delete", "删除", ButtonVariant::Ghost, busy, Action::Delete(item.id.clone())));
    }
    col().key(format!("memory-{}", item.id)).w_full().gap(3.0).px(12.0).pb(10.0).pt(4.0).radius(8.0)
        .border(1.0, p.border_muted).border_layout().child(actions)
        .child(text(item.text.clone()).font(BODY).color(p.text).wrap())
}

fn view(s: &App, p: &Pal, cx: &Cx<App>) -> Vec<El> {
    let Some(form) = s.kernel.slots.get(&WORKSPACE).form.as_ref() else { return vec![] };
    let busy = form.phase != Phase::Ready;
    let dir = form.project.as_ref().map(|p| p.project.as_str())
        .or_else(|| form.target.as_ref().map(|target| target.directory.as_str())).unwrap_or_default();
    let title = "运行模式与项目记忆";
    let header = row().w_full().px(20.0).pt(18.0).pb(14.0).center_y().gap(10.0)
        .child(col().grow(1.0).shrink().min_w(0.0).gap(4.0)
            .child(text(title).font(TITLE).color(p.text))
            .child(text(dir.to_owned()).font(MUTED).color(p.muted).truncate_fade()))
        .child(dialog_close_button(p, "project-close").on_press(close));
    let mut body = col().key("workspace-body").w_full().px(20.0).py(6.0).gap(12.0);
    if let Some(data) = &form.project {
        body = body.child(modes(p, data, busy)).child(rune::hairline(p.border_muted))
            .child(editor(p, form, data, busy));
        for item in data.memories.iter().filter(|m| m.pinned).chain(data.memories.iter().filter(|m| !m.pinned)) {
            body = body.child(note(p, item, form, busy));
        }
    } else if busy {
        body = body.child(text("正在读取项目设置…").font(BODY).color(p.muted));
    }
    let mut footer = row().w_full().px(20.0).py(14.0).gap(8.0).center_y();
    if let Some(error) = &form.error {
        footer = footer.child(text(error.clone()).role("alert").font(MUTED).color(p.danger).wrap().shrink());
    } else if form.target.is_some() {
        let hint = if busy { "正在同步…" } else { "保存在当前服务，仅对本项目生效。" };
        footer = footer.child(text(hint).font(MUTED).color(p.muted).wrap().shrink());
    }
    footer = footer.child(spacer());
    if form.target.is_some() {
        footer = footer.child(control(p, "reload", "刷新", ButtonVariant::Ghost, busy, Action::Reload));
    }
    footer = footer.child(button("完成", ButtonVariant::Ghost).on_press(close).build(&kit(p)).key("project-done"));
    let card = dialog_card(p, DialogKind::Form).key("workspace-card").role("dialog").label(title).clip_soft(0.0)
        .modal_tx(true, close)
        .child(header)
        .child(opencode_ui::scroller::scroller("project-scroll").build::<App>(p, col().w_full().min_h(0.0).shrink(), body))
        .child(el().w_full().h(1.0).fill(p.border_muted))
        .child(footer);
    sized_modal("workspace-dialog", p, DialogSize::Large, Fit::Content, dialog_window(cx, s.effective_zoom()), card)
}

pub struct WeiLaiWorkspaceFeature;

impl Feature<App> for WeiLaiWorkspaceFeature {
    fn id(&self) -> &'static str { "feature.weilai_workspace" }

    fn register(&self, b: &mut KernelBuilder<App>) {
        b.register_slot(&WORKSPACE);
        b.schedule(crate::tick::stage::REACT_STATUS, "workspace.project", |s, _, tx| {
            let target = s.kernel.slots.untracked(&WORKSPACE).form.as_ref().and_then(|f| f.target.as_ref());
            if target.is_none_or(|t| t.matches(s)) { return false; }
            close(s, tx);
            true
        });
        b.register_overlay(
            OverlayRegistration::<App>::new(OVERLAY)
                .with_render(crate::overlays::layer::DIALOG, |s, cx| view(s, &crate::palette::pal(s.dark(cx)), cx))
                .above(crate::weilai_auth::OVERLAY_ID)
                .with_key(key)
                .with_dismiss(close),
        );
    }
}
