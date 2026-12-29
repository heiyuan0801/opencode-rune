//! Project-scoped history of native file tools. Restore never changes the chat or Git index.

use opencode_kernel::{Feature, KernelBuilder, OverlayRegistration, Slot};
use opencode_kit::{client::Server, integration::location_query};
use opencode_ui::dialog::{TITLE, dialog_close_button};
use opencode_ui::widgets::{BODY, DialogKind, DialogSize, Fit, button, dialog_card, dialog_window, sized_modal};
use rune::{Cx, El, Key, KeyEvent, TextStyle, Tx, col, el, row, spacer, text};
use rune_kit::ButtonVariant;
use serde::Deserialize;
use serde_json::json;

use crate::{App, jobs::Apply, palette::{Pal, kit}, pickers::PickerHost as _};

pub const OVERLAY_ID: &str = "dialog.weilai_snapshots";
static STATE: Slot<State> = Slot::new();
const SMALL: TextStyle = TextStyle::new(12.0, 440.0).lh(17.0);
const LABEL: TextStyle = TextStyle::new(13.0, 570.0).lh(18.0);
const SCOPE: &str = "记录原生编辑、写入和补丁，每次工具调用生成一条快照。跳过外部命令、隐藏文件、敏感内容和大文件。";
const LIMITS: &str = "仅支持 UTF-8 文本，每个文件最多 512 KB，每次最多 16 个文件、2 MB。每个项目最多保留 50 条，最长 30 天。";

#[derive(Deserialize)]
struct Entry {
    id: String,
    date: String,
    title: String,
    label: String,
}

#[derive(Deserialize)]
struct File {
    path: String,
    action: String,
    conflict: bool,
    lines: Vec<String>,
}

#[derive(Deserialize)]
struct Reply {
    ok: bool,
    message: String,
    #[serde(default)]
    token: String,
    #[serde(default)]
    quick: bool,
    #[serde(default)]
    files: Vec<File>,
    #[serde(default)]
    entries: Vec<Entry>,
}

struct Target {
    scope: String,
    base: String,
    dir: String,
}

fn directory(s: &App) -> &str {
    match &*s.route {
        crate::Route::Session { id, .. } => s.session_untracked(id).map(|se| se.directory.as_str()).unwrap_or_default(),
        _ => s.draft_dir(),
    }
}

impl Target {
    fn matches(&self, s: &App) -> bool {
        self.dir == directory(s)
            && s.live_server_ref().is_some_and(|srv| self.scope == srv.project_scope() && self.base == srv.base)
    }
}

struct Preview {
    id: String,
    token: String,
    quick: bool,
    message: String,
    files: Vec<File>,
}

impl Preview {
    fn single_edit(&self) -> bool {
        self.quick && matches!(self.files.as_slice(), [file] if !file.conflict)
    }
}

enum Page {
    Loading,
    History { entries: Vec<Entry>, notice: String },
    Preview(Box<Preview>),
    Confirm(Box<Preview>),
    Applying,
    Failed(String),
}

struct Dialog {
    target: Option<Target>,
    page: Page,
}

#[derive(Default)]
struct State {
    seq: u64,
    dialog: Option<Box<Dialog>>,
}

enum Request {
    List,
    Preview(String),
    Restore { id: String, token: String },
}

enum Event {
    Open(Option<Target>),
    Refresh,
    Select(String),
    Confirm,
    Cancel,
    Restore,
    Finished(u64, Box<Result<Reply, String>>, Option<String>),
    Close,
    ProjectChanged,
}

enum Effect {
    Opened,
    Closed,
    Fetch(u64, Request),
}

fn step(state: &mut State, event: Event) -> Vec<Effect> {
    let mut effects = vec![];
    if let Event::Open(target) = event {
        if state.dialog.is_some() { return effects; }
        let page = if target.is_some() {
            state.seq = state.seq.wrapping_add(1);
            effects.push(Effect::Fetch(state.seq, Request::List));
            Page::Loading
        } else {
            Page::Failed("请先连接服务并打开项目。".into())
        };
        state.dialog = Some(Box::new(Dialog { target, page }));
        effects.insert(0, Effect::Opened);
        return effects;
    }
    let Some(dialog) = &mut state.dialog else { return effects };
    let request = match event {
        Event::ProjectChanged | Event::Close => {
            if matches!(event, Event::Close) && matches!(dialog.page, Page::Applying) { return effects; }
            state.dialog = None;
            return vec![Effect::Closed];
        }
        Event::Refresh if dialog.target.is_some() && !matches!(dialog.page, Page::Applying | Page::Loading) => {
            Request::List
        }
        Event::Select(id) if matches!(&dialog.page, Page::History { entries, .. } if entries.iter().any(|entry| entry.id == id)) => {
            Request::Preview(id)
        }
        Event::Confirm if matches!(&dialog.page, Page::Preview(p) if !p.token.is_empty() && !p.files.iter().any(|f| f.conflict)) => {
            let Page::Preview(preview) = std::mem::replace(&mut dialog.page, Page::Loading) else { return effects };
            if !preview.single_edit() {
                dialog.page = Page::Confirm(preview);
                return effects;
            }
            Request::Restore { id: preview.id, token: preview.token }
        }
        Event::Cancel if matches!(dialog.page, Page::Confirm(_)) => {
            if let Page::Confirm(preview) = std::mem::replace(&mut dialog.page, Page::Loading) {
                dialog.page = Page::Preview(preview);
            }
            return effects;
        }
        Event::Restore => {
            let Page::Confirm(preview) = &dialog.page else { return effects };
            Request::Restore { id: preview.id.clone(), token: preview.token.clone() }
        }
        Event::Finished(seq, result, selected) if seq == state.seq => {
            let applying = matches!(dialog.page, Page::Applying);
            match *result {
                Err(message) => dialog.page = Page::Failed(message),
                Ok(reply) if !reply.ok => dialog.page = Page::Failed(reply.message),
                Ok(reply) if applying => {
                    // Reload from the source of truth so the recovery point can be selected immediately.
                    state.seq = state.seq.wrapping_add(1);
                    dialog.page = Page::History { entries: vec![], notice: reply.message };
                    return vec![Effect::Fetch(state.seq, Request::List)];
                }
                Ok(reply) => {
                    dialog.page = if let Some(id) = selected {
                        Page::Preview(Box::new(Preview {
                            id, token: reply.token, quick: reply.quick, message: reply.message, files: reply.files,
                        }))
                    } else {
                        let notice = match &mut dialog.page {
                            Page::History { notice, .. } => std::mem::take(notice),
                            _ => String::new(),
                        };
                        Page::History { entries: reply.entries, notice }
                    };
                }
            }
            return effects;
        }
        _ => return effects,
    };
    state.seq = state.seq.wrapping_add(1);
    dialog.page = if matches!(&request, Request::Restore { .. }) { Page::Applying } else { Page::Loading };
    vec![Effect::Fetch(state.seq, request)]
}

async fn rpc(srv: &Server, dir: &str, request: &Request) -> Result<Reply, String> {
    let (method, input) = match request {
        Request::List => ("list", json!({})),
        Request::Preview(id) => ("preview", json!({ "id": id })),
        Request::Restore { id, token } => ("restore", json!({ "id": id, "token": token })),
    };
    let path = format!("/api/rpc/rune.weilai-snapshots/{method}{}", location_query(Some(dir)));
    let body = json!({ "input": input });
    let mut data = match request {
        Request::List | Request::Preview(_) => super::workspace::read_rpc(srv, &path, body).await,
        Request::Restore { .. } => srv.write("POST", &path, Some(body)).await,
    }.map_err(|_| {
        if matches!(request, Request::Restore { .. }) {
            "未能确认恢复结果，请刷新列表并检查文件后再操作。".to_string()
        } else {
            "无法读取快照。请检查项目助手插件和服务连接后重试。".to_string()
        }
    })?;
    let output = if let Some(value) = data.get_mut("output") { value.take() } else { data };
    serde_json::from_value(output).map_err(|_| "快照插件响应无效，请核对插件版本并刷新。".to_string())
}

fn dispatch(s: &mut App, event: Event, tx: &mut Tx) {
    let state = s.kernel.slots.untracked(&STATE);
    if matches!(&event, Event::Finished(seq, ..) if *seq != state.seq || state.dialog.is_none()) { return; }
    let changed = state.dialog.as_ref().and_then(|dialog| dialog.target.as_ref()).is_some_and(|target| !target.matches(s));
    let switched = matches!(event, Event::Finished(..))
        && crate::servers::runtime::desired(s) != *crate::servers::runtime::active(s);
    let event = if changed || switched { Event::ProjectChanged } else { event };
    let reset_scroll = matches!(&event, Event::Finished(..) | Event::Open(_) | Event::Confirm | Event::Cancel);
    let effects = step(s.kernel.slots.get_mut(&STATE), event);
    if reset_scroll { tx.scroll_to("snapshots-scroll", 0.0, 0.0); }
    tx.instant();
    for effect in effects {
        match effect {
            Effect::Opened => {
                s.close_picker(false);
                s.composer.focused = false;
                let return_focus = tx.focused().map(str::to_owned);
                opencode_kernel::AppOverlays::on_overlay_opened(s, OVERLAY_ID, return_focus);
            }
            Effect::Closed => {
                opencode_kernel::AppOverlays::on_overlay_closed(s, OVERLAY_ID);
                if crate::auto_focus_composer(tx) {
                    s.composer.focused = s.has_composer() && !s.settings_open();
                }
            }
            Effect::Fetch(seq, request) => {
                let Some(target) = s.kernel.slots.untracked(&STATE).dialog.as_ref().and_then(|dialog| dialog.target.as_ref()) else { continue };
                let dir = target.dir.clone();
                s.job_async(move |srv| async move {
                    let result = Box::new(rpc(&srv, &dir, &request).await);
                    let selected = match request { Request::Preview(id) => Some(id), _ => None };
                    Box::new(move |s: &mut App, tx: &mut Tx| dispatch(s, Event::Finished(seq, result, selected), tx)) as Apply
                });
            }
        }
    }
}

pub fn open(s: &mut App, tx: &mut Tx) {
    let dir = directory(s);
    let target = s.live_server_ref().filter(|_| !dir.is_empty()).map(|srv| Target {
        scope: srv.project_scope().to_owned(), base: srv.base.clone(), dir: dir.to_owned(),
    });
    dispatch(s, Event::Open(target), tx);
}

fn close(s: &mut App, tx: &mut Tx) {
    dispatch(s, Event::Close, tx);
}

fn key(s: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    let Some(dialog) = &s.kernel.slots.get(&STATE).dialog else { return false };
    if ev.key != Key::Escape { return false; }
    let event = match &dialog.page {
        Page::Confirm(_) => Event::Cancel,
        Page::Preview(_) => Event::Refresh,
        _ => Event::Close,
    };
    dispatch(s, event, tx);
    true
}

fn history_item(p: &Pal, item: &Entry) -> El {
    let id = item.id.clone();
    let info = col().grow(1.0).shrink().min_w(0.0).gap(3.0)
        .child(row().w_full().flex_wrap().gap(8.0).center_y()
            .child(text(item.title.clone()).font(LABEL).color(p.accent))
            .child(text(item.date.clone()).font(SMALL).color(p.muted)))
        .child(text(item.label.clone()).font(BODY).color(p.text).truncate());
    let preview = button("预览", ButtonVariant::Ghost)
        .on_press(move |s: &mut App, tx: &mut Tx| dispatch(s, Event::Select(id.clone()), tx))
        .build(&kit(p)).key(format!("snapshot-preview-{}", item.id));
    row().key(format!("snapshot-entry-{}", item.id)).w_full().center_y().gap(10.0)
        .px(14.0).py(10.0).radius(8.0).fill(p.layer1).border(1.0, p.border_muted)
        .child(info).child(preview)
}

fn file_preview(p: &Pal, file: &File, index: usize, confirming: bool) -> El {
    let tone = if file.conflict { p.danger } else { p.accent };
    let action = if file.conflict { "有冲突".to_string() } else { file.action.clone() };
    let header = row().w_full().gap(10.0).center_y()
        .child(text(action).font(LABEL).color(tone))
        .child(text(file.path.clone()).font(LABEL).color(p.text).grow(1.0).min_w(0.0).shrink().wrap());
    let mut card = col().key(format!("snapshot-file-{index}")).w_full().px(12.0).py(10.0)
        .radius(8.0).gap(3.0).fill(p.layer1).border(1.0, if file.conflict { p.danger } else { p.border_muted })
        .child(header);
    if !confirming {
        for line in &file.lines {
            let tone = if line.starts_with('−') { p.danger } else if line.starts_with('+') { p.success } else { p.muted };
            card = card.child(text(line.clone()).font(SMALL).color(tone).wrap());
        }
    }
    card
}

fn content(p: &Pal, page: &Page) -> El {
    let body = col().key("snapshots-body").w_full().px(20.0).pt(4.0).pb(16.0).gap(10.0);
    match page {
        Page::Loading => body.child(text("正在读取快照…").font(BODY).color(p.muted)),
        Page::Applying => body.child(text("正在核对文件并保存回滚记录…").font(BODY).color(p.muted)),
        Page::Failed(message) => body.child(text(message.clone()).font(BODY).color(p.danger).wrap()),
        Page::History { entries, notice } => {
            let mut body = body;
            if !notice.is_empty() {
                body = body.child(text(notice.clone()).font(BODY).color(p.success).wrap());
            }
            body = body.child(text(SCOPE).font(BODY).color(p.muted).wrap())
                .child(text(LIMITS).font(SMALL).color(p.faint).wrap());
            if entries.is_empty() && notice.is_empty() {
                body = body.child(text("当前项目还没有可恢复的快照。").font(LABEL).color(p.text).wrap());
            }
            for entry in entries {
                body = body.child(history_item(p, entry));
            }
            body
        }
        Page::Preview(preview) | Page::Confirm(preview) => {
            let confirming = matches!(page, Page::Confirm(_));
            let warning = if preview.files.is_empty() {
                "仅清理中断记录，不会写入项目文件。".to_string()
            } else {
                format!("确认执行下列 {} 项文件操作？请先保存编辑器中的修改。", preview.files.len())
            };
            let mut body = if confirming {
                body.child(text(warning).font(LABEL).color(p.warning).wrap())
            } else {
                body.child(text(preview.message.clone()).font(BODY)
                    .color(if preview.files.iter().any(|file| file.conflict) { p.danger } else { p.muted }).wrap())
            };
            for (index, file) in preview.files.iter().enumerate() {
                body = body.child(file_preview(p, file, index, confirming));
            }
            body
        }
    }
}

fn actions(p: &Pal, dialog: &Dialog) -> El {
    let k = &kit(p);
    let mut bar = row().key("snapshots-actions").w_full().px(20.0).py(14.0).gap(8.0).center_y();
    let refresh = |label: &'static str| button(label, ButtonVariant::Ghost)
        .on_press(|s: &mut App, tx: &mut Tx| dispatch(s, Event::Refresh, tx))
        .build(k).key("snapshots-refresh");
    match &dialog.page {
        Page::Preview(preview) => {
            bar = bar.child(refresh("返回列表")).child(spacer());
            if !preview.token.is_empty() {
                let label = if preview.single_edit() { "一键恢复" } else if preview.files.is_empty() { "清理记录" } else { "恢复此版本" };
                bar = bar.child(button(label, ButtonVariant::Submit)
                    .on_press(|s: &mut App, tx: &mut Tx| dispatch(s, Event::Confirm, tx))
                    .build(k).key("snapshots-confirm"));
            } else if !preview.files.is_empty() {
                bar = bar.child(text("暂不可恢复").font(SMALL).color(p.danger));
            }
        }
        Page::Confirm(preview) => {
            let label = if preview.files.is_empty() { "确认清理" } else { "确认恢复" };
            bar = bar.child(spacer())
                .child(button("取消", ButtonVariant::Ghost)
                    .on_press(|s: &mut App, tx: &mut Tx| dispatch(s, Event::Cancel, tx))
                    .build(k).key("snapshots-cancel"))
                .child(button(label, ButtonVariant::Danger)
                    .on_press(|s: &mut App, tx: &mut Tx| dispatch(s, Event::Restore, tx))
                    .build(k).key("snapshots-restore"));
        }
        Page::Applying => {
            bar = bar.child(spacer())
                .child(button("恢复中…", ButtonVariant::Ghost).disabled(true).build(k).key("snapshots-busy").busy(true));
        }
        _ => {
            if dialog.target.is_some() && !matches!(dialog.page, Page::Loading) {
                bar = bar.child(refresh("刷新"));
            }
            bar = bar.child(spacer())
                .child(button("关闭", ButtonVariant::Ghost).on_press(close).build(k).key("snapshots-done"));
        }
    }
    bar
}

fn view(s: &App, p: &Pal, cx: &Cx<App>) -> Vec<El> {
    let Some(dialog) = &s.kernel.slots.get(&STATE).dialog else { return vec![] };
    let title = match &dialog.page {
        Page::Preview(_) => "预览恢复内容",
        Page::Confirm(_) => "确认文件操作",
        _ => "版本快照",
    };
    let mut heading = col().grow(1.0).shrink().min_w(0.0).gap(3.0)
        .child(text(title).font(TITLE).color(p.text));
    if let Some(target) = &dialog.target {
        heading = heading.child(text(target.dir.clone()).font(SMALL).color(p.muted).truncate());
    }
    let mut header = row().key("snapshots-header").w_full().px(20.0).pt(18.0).pb(12.0).gap(12.0)
        .center_y().child(heading);
    if !matches!(dialog.page, Page::Applying) {
        header = header.child(dialog_close_button(p, "snapshots-close").on_press(close));
    }
    let card = dialog_card(p, DialogKind::Form).key("snapshots-card").role("dialog").label(title).clip_soft(0.0)
        .modal_tx(true, close)
        .child(header)
        .child(opencode_ui::scroller::scroller("snapshots-scroll")
            .build::<App>(p, col().w_full().min_h(0.0).shrink(), content(p, &dialog.page)))
        .child(el().w_full().h(1.0).fill(p.border_muted))
        .child(actions(p, dialog));
    sized_modal("snapshots-dialog", p, DialogSize::Large, Fit::Content, dialog_window(cx, s.effective_zoom()), card)
}

pub struct WeiLaiSnapshotsFeature;

impl Feature<App> for WeiLaiSnapshotsFeature {
    fn id(&self) -> &'static str { "feature.weilai_snapshots" }

    fn register(&self, builder: &mut KernelBuilder<App>) {
        builder.register_slot(&STATE);
        builder.schedule(crate::tick::stage::REACT_STATUS, "weilai_snapshots.project", |s, _, tx| {
            let target = s.kernel.slots.untracked(&STATE).dialog.as_ref().and_then(|dialog| dialog.target.as_ref());
            if target.is_none_or(|target| target.matches(s)) { return false; }
            dispatch(s, Event::ProjectChanged, tx);
            true
        });
        builder.register_overlay(
            OverlayRegistration::<App>::new(OVERLAY_ID)
                .with_render(crate::overlays::layer::DIALOG, |s, cx| {
                    let p = &crate::palette::pal(s.dark(cx));
                    view(s, p, cx)
                })
                .above(crate::dialogs::weilai_auth::OVERLAY_ID)
                .with_key(key)
                .with_dismiss(close),
        );
    }
}
