//! One session-owned editor at a time, as in packages/gui-plugins/src/browser/overlay-machine.ts.
//! A drag addresses a frozen frame. The preview's existing DOM picker remains independent.
use std::sync::Arc;

use opencode_feature_annotations::quote::QuoteHost as _;
use opencode_kernel::{AppOverlays, KernelBuilder, OverlayEffect, OverlayEvent, OverlayRegistration, Slot};
use opencode_servers::ServerKey;
use rune::{Drag, FileDialogOptions, Key, Phase, TextEdit, Tx};
use session_view::composer::attachments::{self, PasteOutcome};
use session_view::composer::ComposerHost as _;

use super::LIVE;
use super::capture::{self, Shot};
use crate::App;

const OVERLAY: &str = "browser.live-dialog";
pub(super) const INPUT: &str = "live-preview-field";
pub(super) static UI: Slot<Ui> = Slot::new();

#[derive(Default)]
pub(super) struct Ui {
    pub mode: Mode,
    pub input: TextEdit,
    pub error: Option<&'static str>,
    seq: u64,
}

#[derive(Default)]
pub(super) enum Mode {
    #[default]
    Closed,
    Address {
        sid: String,
        server: ServerKey,
    },
    Mark {
        shot: Box<Shot>,
        selection: Selection,
    },
    Compare(Box<Shot>),
}

#[derive(Clone, Copy, Default)]
pub(super) enum Selection {
    #[default]
    Empty,
    Dragging([u32; 4]),
    Chosen([u32; 4]),
    Cropping([u32; 4]),
}

impl Selection {
    pub fn rect(self) -> Option<[u32; 4]> {
        match self {
            Self::Empty => None,
            Self::Dragging(r) | Self::Chosen(r) | Self::Cropping(r) => Some(r),
        }
    }
}

enum Event {
    Open(Mode),
    Drag(Selection),
    Submit,
    Error(&'static str),
    Close,
}

enum Effect {
    None,
    Show,
    Navigate(String, String, ServerKey),
    Crop(u64, Arc<[u8]>, [u32; 4]),
    Hide,
}

fn step(ui: &mut Ui, event: Event) -> Effect {
    match event {
        Event::Open(mode) => {
            ui.input = TextEdit::new("");
            ui.input.focused = !matches!(mode, Mode::Compare(_));
            ui.mode = mode;
            ui.seq = ui.seq.wrapping_add(1);
            ui.error = None;
            Effect::Show
        }
        Event::Drag(next) => {
            if let Mode::Mark { selection, .. } = &mut ui.mode
                && !matches!(selection, Selection::Cropping(_))
            {
                *selection = next;
                ui.error = None;
            }
            Effect::None
        }
        Event::Submit => match &mut ui.mode {
            Mode::Address { sid, server } => Effect::Navigate(sid.clone(), ui.input.text.clone(), server.clone()),
            Mode::Mark { shot, selection } => {
                let Selection::Chosen(rect) = *selection else { return Effect::None };
                if ui.input.text.trim().is_empty() {
                    ui.error = Some("请说明希望 AI 如何修改这个区域");
                    return Effect::None;
                }
                *selection = Selection::Cropping(rect);
                ui.seq = ui.seq.wrapping_add(1);
                Effect::Crop(ui.seq, shot.frame.clone(), rect)
            }
            _ => Effect::None,
        },
        Event::Error(message) => {
            ui.error = Some(message);
            if let Mode::Mark { selection, .. } = &mut ui.mode
                && let Selection::Cropping(rect) = *selection
            {
                *selection = Selection::Chosen(rect);
            }
            Effect::None
        }
        Event::Close => {
            ui.input = TextEdit::default();
            ui.mode = Mode::Closed;
            ui.error = None;
            Effect::Hide
        }
    }
}

pub(super) fn register(builder: &mut KernelBuilder<App>) {
    builder.register_slot(&UI);
    builder.register_overlay(
        OverlayRegistration::<App>::new(OVERLAY)
            .with_render(crate::overlays::layer::ACTION_DIALOG, super::view::modal)
            .with_key_in(crate::overlays::key_band::MODAL, |s, ev, tx| {
                if ev.key == Key::Escape && s.kernel.overlays.top().is_some_and(|entry| entry.id == OVERLAY) {
                    dismiss(s, tx);
                    return true;
                }
                false
            })
            .with_dismiss(dismiss),
    );
}

pub(super) fn idle(s: &App) -> bool {
    matches!(s.kernel.slots.untracked(&UI).mode, Mode::Closed)
}

/// A native file picker or a crop may finish after an external navigation or a server
/// checkout. Do not present the old project's image or instructions over another session.
pub(super) fn reconcile(app: &mut App) -> bool {
    let (sid, server) = match &app.kernel.slots.untracked(&UI).mode {
        Mode::Closed => return false,
        Mode::Address { sid, server } => (sid, server),
        Mode::Mark { .. } | Mode::Compare(_) => {
            let Some(owner) = app.kernel.slots.untracked(&LIVE) else { return false };
            (&owner.sid, &owner.server)
        }
    };
    if app.active_session_id() == Some(sid.as_str()) && crate::servers::runtime::active(app) == server {
        return false;
    }
    let _ = step(app.kernel.slots.get_mut(&UI), Event::Close);
    app.on_overlay_closed(OVERLAY);
    true
}

fn dispatch(app: &mut App, event: Event, tx: &mut Tx) {
    let effect = step(app.kernel.slots.get_mut(&UI), event);
    match effect {
        Effect::None => {}
        Effect::Show => {
            let return_focus = tx.focused().map(str::to_owned);
            app.composer.focused = false;
            crate::plugin_host::blur_fields(app);
            app.on_overlay_opened(OVERLAY, return_focus);
            tx.focus(
                if matches!(app.kernel.slots.untracked(&UI).mode, Mode::Compare(_)) { "live-preview-done" } else { INPUT },
                false,
            );
        }
        Effect::Hide => {
            for fx in app.kernel.step_overlay(OverlayEvent::Close(OVERLAY)) {
                if let OverlayEffect::Dismissed { restore_focus: Some(key), .. } = fx {
                    tx.return_focus(key, tx.focus_visible());
                }
            }
        }
        Effect::Navigate(sid, target, server) => {
            if crate::servers::runtime::active(app) != &server {
                dismiss(app, tx);
                return;
            }
            match super::open(app, &sid, &target, tx) {
                Ok(()) => dismiss(app, tx),
                Err(msg) => dispatch(app, Event::Error(msg), tx),
            }
        }
        Effect::Crop(token, data, rect) => {
            if !app.composer_accepts_images() {
                put_in_draft(app, token, None, tx);
            } else if !capture::crop_async(app, token, data, rect) {
                dispatch(app, Event::Error("当前无法处理截图，请稍后重试"), tx);
            }
        }
    }
    tx.instant();
}

pub(super) fn launch(app: &mut App, tx: &mut Tx) {
    let Some(sid) = app.active_session_id().map(str::to_owned) else { return };
    if app.browser_file_roots(Some(&sid)).is_empty() {
        crate::status_toast::say(app, "请先打开本地项目", "实时预览需要本地会话和独立项目目录");
        return;
    }
    let server = crate::servers::runtime::active(app).clone();
    dispatch(app, Event::Open(Mode::Address { sid, server }), tx);
}

pub(super) fn pick_file(app: &mut App, tx: &mut Tx) {
    let ui = app.kernel.slots.untracked(&UI);
    let Mode::Address { sid, .. } = &ui.mode else { return };
    let seq = ui.seq;
    let directory = app.browser_file_roots(Some(sid)).first().map(std::path::PathBuf::from);
    let options = FileDialogOptions { title: "选择项目中的 HTML 文件".into(), directory, ..Default::default() }
        .filter("HTML", &["html", "htm"]);
    tx.open_file(options, move |app: &mut App, result, tx: &mut Tx| {
        let ui = app.kernel.slots.get_mut(&UI);
        if ui.seq != seq || !matches!(ui.mode, Mode::Address { .. }) {
            return;
        }
        match result {
            Ok(Some(path)) => {
                let Some(path) = path.to_str() else {
                    dispatch(app, Event::Error("无法识别该文件路径"), tx);
                    return;
                };
                ui.input = TextEdit::new(path);
                dispatch(app, Event::Submit, tx);
            }
            Ok(None) => {}
            Err(_) => dispatch(app, Event::Error("文件选择器不可用，请输入项目内的文件路径"), tx),
        }
    });
}

pub(super) fn annotate(app: &mut App, shot: Box<Shot>, tx: &mut Tx) {
    dispatch(app, Event::Open(Mode::Mark { shot, selection: Selection::Empty }), tx);
}

pub(super) fn compare(app: &mut App, shot: Box<Shot>, tx: &mut Tx) {
    dispatch(app, Event::Open(Mode::Compare(shot)), tx);
}

pub(super) fn submit(app: &mut App, tx: &mut Tx) {
    dispatch(app, Event::Submit, tx);
}

pub(super) fn dismiss(app: &mut App, tx: &mut Tx) {
    dispatch(app, Event::Close, tx);
}

pub(super) fn release(app: &mut App) {
    if matches!(app.kernel.slots.untracked(&UI).mode, Mode::Mark { .. } | Mode::Compare(_)) {
        let _ = step(app.kernel.slots.get_mut(&UI), Event::Close);
        app.on_overlay_closed(OVERLAY);
    }
}

pub(super) fn drag(app: &mut App, d: &mut Drag, tx: &mut Tx) {
    let Mode::Mark { shot, .. } = &app.kernel.slots.untracked(&UI).mode else { return };
    if d.w <= 0.0 || d.h <= 0.0 {
        return;
    }
    let [w, h] = shot.size;
    let span = |a: f32, b: f32, length: f32, pixels: u32| {
        let map = |n: f32| (n / length).clamp(0.0, 1.0) * pixels as f32;
        let min = map(a.min(b)).floor() as u32;
        let max = map(a.max(b)).ceil() as u32;
        (min, max.saturating_sub(min))
    };
    let (x, width) = span(d.start_x, d.x, d.w, w);
    let (y, height) = span(d.start_y, d.y, d.h, h);
    let rect = [x, y, width, height];
    let next = match d.phase {
        Phase::Down | Phase::Move => Selection::Dragging(rect),
        Phase::Up if d.cancelled() || width < 3 || height < 3 => Selection::Empty,
        Phase::Up => Selection::Chosen(rect),
    };
    dispatch(app, Event::Drag(next), tx);
    if matches!(next, Selection::Chosen(_)) {
        tx.focus(INPUT, false)
    }
}

pub(super) fn attach(app: &mut App, seq: u64, crop: Option<Arc<[u8]>>, tx: &mut Tx) {
    if app.kernel.slots.untracked(&UI).seq != seq { return; }
    if crop.is_none() {
        dispatch(app, Event::Error("无法裁剪该区域，请缩小选区后重试"), tx);
        return;
    }
    put_in_draft(app, seq, crop, tx);
}

fn put_in_draft(app: &mut App, seq: u64, crop: Option<Arc<[u8]>>, tx: &mut Tx) {
    let ui = app.kernel.slots.untracked(&UI);
    if ui.seq != seq || !matches!(ui.mode, Mode::Mark { selection: Selection::Cropping(_), .. }) {
        return;
    }
    let Some(s) = app.kernel.slots.untracked(&LIVE) else { return };
    let tab = s.tab;
    if !super::active(app, tab) || !app.kernel.overlays.top().is_some_and(|e| e.id == OVERLAY) {
        dispatch(app, Event::Error("请回到原会话并确认当前预览仍可见"), tx);
        return;
    }
    if app.quote_session() != Some(s.sid.as_str()) {
        dispatch(app, Event::Error("仅支持在主会话的普通对话模式中加入标注"), tx);
        return;
    }
    // The paste adapter rejects all modals. Close this one before the normal capability /
    // size checks and restore the exact selection and instructions if the adapter rejects it.
    let current = app.kernel.slots.get_mut(&UI);
    let mode = std::mem::take(&mut current.mode);
    let input = std::mem::take(&mut current.input);
    app.on_overlay_closed(OVERLAY);
    let Mode::Mark { shot, selection: Selection::Cropping(rect) } = mode else { return };
    // Pasting usually replaces the editor selection. An annotation must keep the entire draft.
    let cursor = (app.composer.anchor, app.composer.focus);
    let end = app.composer.text.len();
    app.composer.anchor = end;
    app.composer.focus = end;
    let with_image = crop.is_some();
    if let Some(bytes) = crop
        && attachments::try_attach_pasted_image(app, "image/jpeg", "jpg", bytes) != PasteOutcome::Attached
    {
        app.composer.anchor = cursor.0;
        app.composer.focus = cursor.1;
        app.on_overlay_opened(OVERLAY, None);
        let current = app.kernel.slots.get_mut(&UI);
        current.mode = Mode::Mark { shot, selection: Selection::Chosen(rect) };
        current.input = input;
        dispatch(app, Event::Error("请确认当前模型支持图片，且会话可以接收附件"), tx);
        tx.focus(INPUT, false);
        return;
    }
    let [x, y, w, h] = rect;
    let [width, height] = shot.size;
    let title = format!("预览选区 · {w} × {h}");
    let mut note = super::super::comment_describe::page_note(tab, &shot.page, &title, input.text.trim());
    let context = if with_image { "附图是" } else { "无附图，请在页面中定位" };
    note.subject = format!(
        "{}，视口截图为 {width} × {height} 像素。{context}从左上角 ({x}, {y}) 开始的 {w} × {h} 像素选区。请按标注修改当前项目。",
        note.subject
    );
    app.quotes_mut().push(note);
    if let Some(s) = app.kernel.slots.get_mut(&LIVE) {
        s.before.get_or_insert(shot);
    }
    let _ = step(app.kernel.slots.get_mut(&UI), Event::Close);
    app.kernel.slots.get_mut(&crate::panels::SIDE).focus.blur();
    app.composer.focused = true;
    tx.focus("prompt", false);
    tx.instant();
}

pub(super) fn estimated_bytes(app: &App) -> usize {
    app.kernel.slots.try_untracked(&UI).map_or(0, |ui| {
        ui.input.text.capacity()
            + match &ui.mode {
                Mode::Mark { shot, .. } | Mode::Compare(shot) => shot.bytes(),
                Mode::Address { sid, .. } => sid.capacity(),
                Mode::Closed => 0,
            }
    })
}
