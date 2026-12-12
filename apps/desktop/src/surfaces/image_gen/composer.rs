//! A single bottom composer, shared by initial generations and follow-up edits.
use opencode_ui::focus::FocusExt;
use opencode_ui::palette::{Pal, kit};
use opencode_ui::widgets::button;
use rune::{El, SurfaceFit, TextStyle, Tx, col, el, icon, row, spacer, text};
use rune_kit::{ButtonVariant, TextArea};
use rune_theme_opencode::icons as ic;

use super::chat::{self, Event, Pane, Reference};
use super::{CachedImageState, GenPhase, ICON, IMAGE_GEN, ImageModel, State, actions, request};
use crate::App;

const SMALL: TextStyle = TextStyle::new(12.0, 480.0).lh(16.0);
const LABEL: TextStyle = TextStyle::new(12.5, 530.0).lh(17.0);

fn reference(p: &Pal, st: &State, label: String) -> El {
    let mut bar = row().key("image-reference").w_full().center_y().gap(8.0).px(8.0).py(5.0).radius(9.0).fill(p.layer2);
    if let Some(id) = st.chat.reference.archive()
        && let Some(CachedImageState::Ready { preview, .. }) = st.images.get(id)
    {
        bar = bar.child(el().w(32.0).h(32.0).radius(5.0).clip_rounded(5.0).pixels_fit(preview.image.pixels(), SurfaceFit::Fit));
    } else {
        bar = bar.child(icon(&ICON, 15.0).color(p.icon_muted));
    }
    bar = bar.child(text(label).font(SMALL).color(p.text).grow(1.0).shrink().min_w(0.0).truncate());
    #[cfg(not(target_arch = "wasm32"))]
    if st.chat.reference.is_local() && st.chat.can_import {
        bar = bar.child(
            button("存入对话", ButtonVariant::Ghost)
                .disabled(st.phase.is_generating() || st.catalog.is_loading() || st.chat.unconfirmed.is_some())
                .on_press(request::import)
                .build(&kit(p))
                .key("image-import-local"),
        );
    }
    bar.child(
        button("移除", ButtonVariant::Ghost)
            .disabled(st.phase.is_generating())
            .on_press(actions::clear_reference_image)
            .build(&kit(p))
            .key("image-gen-remove-ref"),
    )
}

fn model_button(p: &Pal, st: &State, compact: bool, busy: bool) -> El {
    let name = match st.active_model() {
        Some(model) if compact => model.name.clone(),
        Some(model) => model.title(),
        None if st.catalog.is_loading() => "加载模型…".into(),
        None if st.selected_model.is_some() => "请重新选择模型".into(),
        None => "选择生图模型".into(),
    };
    let mut trigger = row()
        .key("image-gen-choose-model")
        .role("button")
        .label(name.clone())
        .min_w(0.0)
        .shrink()
        .max_w(if compact { 176.0 } else { 344.0 })
        .radius(7.0)
        .px(8.0)
        .h(30.0)
        .gap(6.0)
        .center_y()
        .focus_inset(p)
        .child(text(name).font(LABEL).color(p.text).min_w(0.0).shrink().truncate())
        .child(icon(&ic::CHEVRON_DOWN, 12.0).color(p.icon_muted));
    if !busy {
        trigger = trigger
            .hover(p.hover)
            .press(p.pressed)
            .on_press(|s: &mut App, tx: &mut Tx| chat::dispatch(s, Event::View(Pane::Models), tx));
    }
    trigger
}

pub(super) fn dock(p: &Pal, st: &State, width: f32, short: bool) -> El {
    let k = kit(p);
    let running = st.phase.is_generating();
    let busy = running || st.history_op.is_busy();
    let has_ref = !matches!(st.chat.reference, Reference::None);
    let compact = width < 535.0;
    let placeholder =
        if has_ref { "想怎么修改这张图？" } else { "描述想生成的画面，或添加一张参考图…" };
    let area = TextArea::new(&st.prompt)
        .width(None)
        .rows(if short { 1 } else { 2 })
        .max_height(if short { 58.0 } else { 126.0 })
        .return_inserts_newline(false)
        .scroll_bar(true)
        .placeholder(placeholder)
        .disabled(busy)
        .on_edit(|s: &mut App| {
            let state = s.kernel.slots.get_mut(&IMAGE_GEN);
            state.bump();
            &mut state.prompt
        })
        .on_submit(|s: &mut App, tx: &mut Tx| request::send(s, request::Permission::Normal, tx))
        .build(&k)
        .key("image-gen-prompt");

    let mut tools = row().key("image-tools").w_full().gap(4.0).center_y();
    #[cfg(not(target_arch = "wasm32"))]
    {
        tools = tools.child(
            button(if compact { "图片" } else { "参考图" }, ButtonVariant::Ghost)
                .disabled(busy)
                .on_press(actions::pick_reference_image)
                .build(&k)
                .key("image-gen-pick-ref"),
        );
    }
    let params = if compact {
        "参数".to_owned()
    } else if st.active_model().is_some_and(ImageModel::gemini) {
        format!("{} · 1 张", st.size.label())
    } else {
        format!("{} · {} 张 · {}", st.size.label(), st.count, st.quality.label())
    };
    tools = tools.child(
        button(params, ButtonVariant::Ghost)
            .disabled(busy)
            .on_press(|s: &mut App, tx: &mut Tx| chat::dispatch(s, Event::View(Pane::Options), tx))
            .build(&k)
            .key("image-gen-params-trigger"),
    );
    if !compact {
        tools = tools.child(model_button(p, st, false, busy));
    }
    tools = tools.child(spacer());
    let submit = match st.phase {
        #[cfg(not(target_arch = "wasm32"))]
        GenPhase::Importing { .. } => button("正在导入", ButtonVariant::Neutral).disabled(true).build(&k).key("image-importing"),
        GenPhase::Generating { .. } | GenPhase::Stopping { .. } => {
            let stopping = matches!(st.phase, GenPhase::Stopping { .. });
            button(if stopping { "停止中" } else { "停止等待" }, ButtonVariant::Neutral)
                .disabled(stopping)
                .on_press(request::cancel)
                .build(&k)
                .key("image-gen-stop")
        }
        _ => {
            let label = if st.chat.unconfirmed.is_some() {
                "核对"
            } else if matches!(st.phase, GenPhase::Failed(_)) {
                "重试"
            } else {
                "发送"
            };
            button(label, ButtonVariant::Submit)
                .disabled(busy || st.prompt.text.trim().is_empty() || st.catalog.is_loading())
                .on_press(|s: &mut App, tx: &mut Tx| request::send(s, request::Permission::Normal, tx))
                .build(&k)
                .key("image-gen-submit")
        }
    };
    tools = tools.child(submit);
    let mut card = col()
        .key("image-gen-composer")
        .w_full()
        .min_w(0.0)
        .gap(6.0)
        .padding(9.0)
        .radius(15.0)
        .fill(p.layer1)
        .border(1.0, p.border_muted);
    if let Some(label) = st.chat.reference.label(st) {
        card = card.child(reference(p, st, label));
    }
    if compact {
        card = card.child(model_button(p, st, false, busy));
    }
    let mut dock = col().key("image-gen-composer-dock").w_full().max_w(788.0).gap(6.0).child(card.child(area).child(tools));
    if !short && !compact {
        let hint = if st.chat.reference.is_local() && st.chat.can_import {
            "存入对话只保存到本地，发送时才会提交给模型"
        } else if st.active_model().is_some_and(ImageModel::gemini) {
            "Gemini · 只发送当前提示词和选中的图片"
        } else if has_ref {
            "将发送当前提示词和参考图，移除图片可独立生成"
        } else {
            "生成后可沿用原图继续修改"
        };
        dock = dock.child(
            row()
                .w_full()
                .center_y()
                .px(6.0)
                .gap(8.0)
                .child(text(hint).font(SMALL).color(p.muted).truncate().shrink())
                .child(spacer())
                .child(text("Enter 发送    Shift + Enter 换行").font(SMALL).color(p.faint)),
        );
    }
    dock
}
