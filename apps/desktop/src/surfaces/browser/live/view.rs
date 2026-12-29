//! User-only controls drawn by the host, directly under the existing browser address bar.
//! The editor uses a fixed copy of the viewport and a second capture for comparisons.
use opencode_kit::model::Attachment;
use opencode_ui::dialog::TITLE;
use opencode_ui::focus::FocusExt;
use opencode_ui::widgets::{DialogKind, DialogSize, Fit, button, dialog_card, dialog_window, sized_modal};
use rune::{Cx, El, SurfaceFit, TextStyle, Tx, col, el, icon, row, spacer, text};
use rune_kit::{ButtonVariant, TextInput};
use rune_theme_opencode::icons as ic;
use session_view::composer::ComposerHost as _;

use super::LIVE;
use super::capture::{self, Intent, Shot};
use super::dialog::{self, Mode, Selection, UI, Ui};
use super::watch::{self, Watch};
use crate::App;
use crate::palette::{Pal, kit};

const LABEL: TextStyle = TextStyle::new(12.0, 500.0).lh(17.0);
const BODY: TextStyle = TextStyle::new(13.0, 440.0).lh(19.0);

pub(crate) fn trigger(p: &Pal, key: String) -> El {
    row()
        .key(key)
        .role("button")
        .label("实时预览")
        .help("实时预览 · 打开项目 HTML 或本地开发地址")
        .size(28.0, 28.0)
        .center()
        .radius(6.0)
        .hover(p.hover)
        .press(p.pressed)
        .focus_default(p)
        .on_press(dialog::launch)
        .child(icon(&ic::MONITOR, 16.0).color(p.icon_muted))
}

fn action(p: &Pal, key: &'static str, title: &'static str, help: &'static str, enabled: bool) -> El {
    let base = row()
        .key(key)
        .role("button")
        .label(title)
        .help(help)
        .h(25.0)
        .px(6.0)
        .radius(5.0)
        .center()
        .child(text(title).font(LABEL).color(if enabled { p.text } else { p.faint }));
    if enabled { base.hover(p.hover).press(p.pressed).focus_default(p) } else { base }
}

pub(crate) fn toolbar(s: &App, p: &Pal, id: u64) -> Option<El> {
    // Third-party panels can embed browser surfaces too. The preview controls belong
    // only to the bundled browser's own chrome.
    if crate::plugin_host::cx::rendering().as_deref() != Some(super::super::PLUGIN) {
        return None;
    }
    let tab = s.workspace_panes.browser.host.tab(id)?;
    if !super::candidate(tab)
        || s.browser_tab_owner(id) != s.active_session_id().map(|sid| (crate::servers::runtime::active(s), sid))
        || !s.session_server_is_local(s.active_session_id())
    {
        return None;
    }
    let bar = row().key("live-preview-bar").w_full().h(34.0).px(8.0).gap(3.0).center_y().fill(p.layer1);
    let Some(session) = s.kernel.slots.get(&LIVE).as_deref().filter(|session| session.tab == id) else {
        return Some(
            bar.child(action(p, "live-preview-start", "启用实时预览", "监听当前项目的前端文件，保存后刷新本页", true).on_press(
                move |app: &mut App, tx: &mut Tx| {
                    if let Err(reason) = super::bind(app, id) {
                        crate::status_toast::fail(app, "无法启用实时预览", reason);
                    }
                    tx.instant();
                },
            ))
            .child(text("保存后刷新 · 圈选修改 · 前后对比").font(LABEL).color(p.faint).truncate().shrink().min_w(0.0)),
        );
    };
    let (status, help, color) = match session.watch {
        Watch::Off => ("已暂停", "点击恢复，代码保存后自动刷新", p.faint),
        Watch::Starting(_) => ("连接中", "正在监听项目目录，点击暂停", p.muted),
        Watch::Ready(_) => ("实时预览", "保存后自动刷新，点击暂停", p.success),
        Watch::Dirty(_) => ("待刷新", "页面交互结束后刷新，点击暂停。也可手动刷新", p.accent),
        Watch::Failed => ("监听失败", "点击重试，仍可在浏览器中手动刷新", p.danger),
    };
    let control = row()
        .key("live-preview-toggle")
        .role("button")
        .label(status)
        .help(help)
        .h(25.0)
        .px(6.0)
        .gap(5.0)
        .radius(5.0)
        .center_y()
        .hover(p.hover)
        .press(p.pressed)
        .focus_default(p)
        .on_press(move |s: &mut App, tx: &mut Tx| watch::toggle(s, id, tx))
        .child(el().size(6.0, 6.0).radius(3.0).fill(color))
        .child(text(status).font(LABEL).color(p.text));
    let idle = session.job.idle();
    let ready = idle && !tab.loading && tab.load_error.is_none() && !tab.inspecting && !s.browser_overlay_active(id);
    let control_for = |key, title, help, intent, enabled| {
        let item = action(p, key, title, help, enabled);
        if !enabled {
            return item;
        }
        item.on_press(move |app: &mut App, tx: &mut Tx| capture::begin(app, id, intent, tx))
    };
    let before = session.before.is_some();
    let mark = control_for("live-preview-mark", "圈选", "截取当前画面，框选区域并写下修改要求", Intent::Mark, ready);
    let save = control_for(
        "live-preview-save",
        if before { "重录" } else { "记录修改前" },
        "用当前画面作为修改前的截图",
        Intent::Before,
        ready,
    );
    let compare = control_for(
        "live-preview-compare",
        "对比",
        if before {
            "截取当前画面，与修改前并排对比"
        } else {
            "先记录修改前的画面，或圈选并加入草稿"
        },
        Intent::After,
        ready && before,
    );
    let stop = row()
        .key("live-preview-stop")
        .role("button")
        .label("退出实时预览")
        .help("停止监听并清除预览截图，保留浏览器标签页")
        .size(24.0, 24.0)
        .center()
        .radius(5.0)
        .hover(p.hover)
        .press(p.pressed)
        .focus_default(p)
        .child(icon(&ic::CLOSE, 13.0).color(p.icon_muted))
        .on_press(move |app: &mut App, tx: &mut Tx| {
            super::close(app, id);
            tx.instant();
        });
    Some(
        bar.child(control)
            .child(spacer())
            .children((!idle).then(|| text("截图中…").font(LABEL).color(p.muted).truncate().shrink().min_w(0.0)))
            .child(mark)
            .child(save)
            .child(compare)
            .child(stop),
    )
}

fn input(p: &Pal, ui: &Ui, label: &'static str, placeholder: &'static str) -> El {
    TextInput::new(&ui.input)
        .large()
        .disabled(matches!(ui.mode, Mode::Mark { selection: Selection::Cropping(_), .. }))
        .width(None)
        .label(label)
        .placeholder(placeholder)
        .on_edit(|s: &mut App| &mut s.kernel.slots.get_mut(&UI).input)
        .on_submit(dialog::submit)
        .build(&kit(p))
        .key(dialog::INPUT)
        .autofocus()
}

fn card(p: &Pal, title: &'static str) -> El {
    dialog_card(p, DialogKind::Form)
        .key("live-preview-card")
        .label(title)
        .modal_tx(true, dialog::dismiss)
        .padding(16.0)
        .gap(12.0)
        .clip_soft(0.0)
        .child(text(title).font(TITLE).color(p.text))
}

fn error(p: &Pal, ui: &Ui) -> Option<El> {
    ui.error.map(|msg| text(msg).font(LABEL).color(p.danger).wrap().w_full())
}

fn footer(p: &Pal, name: &'static str, enabled: bool, extra: Option<El>) -> El {
    let k = &kit(p);
    let cancel = button("取消", ButtonVariant::Ghost).on_press(dialog::dismiss).build(k).key("live-preview-cancel");
    let confirm =
        button(name, ButtonVariant::Contrast).disabled(!enabled).on_press(dialog::submit).build(k).key("live-preview-confirm");
    row().w_full().gap(8.0).center_y().children(extra).child(spacer()).child(cancel).child(confirm)
}

fn address(p: &Pal, ui: &Ui) -> El {
    let picker = button("选择 HTML", ButtonVariant::Neutral).on_press(dialog::pick_file).build(&kit(p)).key("live-preview-file");
    card(p, "实时预览")
        .child(
            text("打开当前项目中的 HTML 文件，或输入已启动的本地开发服务地址。页面将在对话右侧打开。")
                .font(BODY)
                .color(p.muted)
                .w_full()
                .wrap(),
        )
        .child(input(p, ui, "文件路径或开发地址", "例如 index.html 或 http://localhost:5173"))
        .children(error(p, ui))
        .child(text("开启后将监听当前项目，保存前端文件时自动刷新。可随时暂停。").font(LABEL).color(p.faint).wrap().w_full())
        .child(footer(p, "打开预览", !ui.input.text.trim().is_empty(), Some(picker)))
}

fn mark(p: &Pal, ui: &Ui, shot: &Shot, selection: Selection, window: [f32; 2], vision: bool) -> El {
    let [width, height] = shot.size.map(|v| v as f32);
    let max_w = (DialogSize::XLarge.width(window[0]) - 36.0).max(10.0);
    let max_h = (DialogSize::XLarge.height(window[1]) - 224.0).max(40.0);
    let scale = (max_w / width).min(max_h / height);
    let (w, h) = (width * scale, height * scale);
    let mut image = el()
        .key("live-preview-canvas")
        .size(w, h)
        .unmirrored()
        .clip_soft(0.0)
        .pixels_fit(shot.preview.image.pixels(), SurfaceFit::Fit)
        .on_drag(dialog::drag);
    if let Some(rect) = selection.rect() {
        let [x, y, width, height] = rect.map(|v| v as f32 * scale);
        image = image.child(el().absolute(x, y).size(width, height).fill(p.accent.alpha(0.14)).border(2.0, p.accent));
    }
    let progress = matches!(selection, Selection::Cropping(_));
    let chosen = matches!(selection, Selection::Chosen(_));
    let size = selection.rect().map(|[_, _, w, h]| text(format!("{w} × {h} px")).font(LABEL).color(p.muted));
    let hint = if vision {
        "在截图上拖动框选，可重新拖动调整。只有选区和修改要求会加入对话草稿。"
    } else {
        "当前模型不支持图片。拖动框选后，只将页面、区域坐标和修改要求加入草稿，请写明元素名称。"
    };
    let add = if progress { "正在裁剪…" } else if vision { "加入草稿" } else { "加入文字标注" };
    card(p, "圈选修改")
        .child(
            text(hint)
                .font(BODY)
                .color(p.muted)
                .wrap()
                .w_full(),
        )
        .child(col().w_full().grow(1.0).min_h(0.0).center().radius(6.0).fill(p.bg_base).child(image))
        .child(input(p, ui, "修改要求", "例如 将这个按钮移到右侧，与标题对齐"))
        .children(error(p, ui))
        .child(footer(p, add, chosen && !ui.input.text.trim().is_empty(), size))
}

fn enlarge(app: &mut App, index: usize, tx: &mut Tx) {
    let Some(before) = app.kernel.slots.untracked(&LIVE).as_ref().and_then(|s| s.before.as_ref()) else { return };
    let Mode::Compare(after) = &app.kernel.slots.untracked(&UI).mode else { return };
    let files = [("修改前", before), ("修改后", after)].map(|(name, frame)| Attachment {
        mime: "image/jpeg".into(),
        name: format!("{name}.jpg"),
        bytes: frame.frame.clone(),
        media: None,
    });
    dialog::dismiss(app, tx);
    let _ = session_view::images::view_image(app, "live-preview-pair", &files, index, tx);
}

fn pair(p: &Pal, before: &Shot, after: &Shot) -> El {
    let item = |shot: &Shot, title: &'static str, index: usize| {
        let [w, h] = shot.size;
        let line = row()
            .w_full()
            .gap(8.0)
            .center_y()
            .child(text(title).font(BODY).color(p.text))
            .child(text(format!("{w} × {h} px")).font(LABEL).color(p.muted))
            .child(text(shot.page.clone()).font(LABEL).color(p.faint).truncate().shrink().min_w(0.0));
        let picture = el()
            .key(if index == 0 { "live-preview-before" } else { "live-preview-after" })
            .role("button")
            .label(title)
            .help("放大查看，可切换两次截图")
            .grow(1.0)
            .min_h(0.0)
            .w_full()
            .fill(p.bg_base)
            .clip_rounded(6.0)
            .pixels_fit(shot.preview.image.pixels(), SurfaceFit::Fit)
            .on_press(move |s: &mut App, tx: &mut Tx| enlarge(s, index, tx));
        col().grow(1.0).min_w(0.0).w(0.0).h_full().gap(8.0).child(line).child(picture)
    };
    let message = if before.page != after.page {
        "页面路径已变更，请核对两次截图的页面。"
    } else if before.size != after.size {
        "两次视口尺寸不同，图片按原比例显示。"
    } else if before.frame == after.frame {
        "两次截图内容相同。可在刷新页面后再次对比。"
    } else {
        "点击画面可放大查看。"
    };
    let body = row().w_full().grow(1.0).min_h(0.0).gap(14.0).child(item(before, "修改前", 0)).child(item(after, "修改后", 1));
    let done =
        button("完成", ButtonVariant::Contrast).on_press(dialog::dismiss).build(&kit(p)).key("live-preview-done").autofocus();
    card(p, "修改前后对比").child(body).child(
        row()
            .w_full()
            .center_y()
            .gap(8.0)
            .child(text(message).font(BODY).color(p.muted).wrap().shrink().min_w(0.0))
            .child(spacer())
            .child(done),
    )
}

pub(super) fn modal(s: &App, cx: &mut Cx<App>) -> Vec<El> {
    let ui = s.kernel.slots.get(&UI);
    if matches!(ui.mode, Mode::Closed) {
        return Vec::new();
    }
    let p = &crate::palette::pal(s.dark(cx));
    let win = dialog_window(cx, s.effective_zoom());
    let (size, fit, card) = match &ui.mode {
        Mode::Closed => return Vec::new(),
        Mode::Address { .. } => (DialogSize::Normal, Fit::Content, address(p, ui)),
        Mode::Mark { shot, selection } => (DialogSize::XLarge, Fit::Fixed, mark(p, ui, shot, *selection, win, s.composer_accepts_images())),
        Mode::Compare(after) => {
            let Some(before) = s.kernel.slots.get(&LIVE).as_ref().and_then(|s| s.before.as_ref()) else { return Vec::new() };
            (DialogSize::Fullscreen, Fit::Fixed, pair(p, before, after))
        }
    };
    sized_modal("live-preview-dialog", p, size, fit, win, card)
}
