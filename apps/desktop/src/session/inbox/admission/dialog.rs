use opencode_kernel::{AppOverlays, KernelBuilder, OverlayRegistration};
use opencode_kit::model::ModelRef;
use opencode_ui::dialog::TITLE;
use opencode_ui::widgets::{BODY, DialogKind, DialogSize, Fit, button, dialog_card, dialog_window, sized_modal};
use rune::{Cx, El, Key, Tx, col, row, spacer, text};
use rune_kit::ButtonVariant;

use super::{Action, Event, OVERLAY, SLOT, State};
use crate::App;
use crate::palette::{Pal, kit};

pub(super) fn register(builder: &mut KernelBuilder<App>) {
    builder.register_overlay(
        OverlayRegistration::<App>::new(OVERLAY)
            .with_render(crate::overlays::layer::DIALOG, |s, cx| view(s, &crate::palette::pal(s.dark(cx)), cx))
            .with_key(|s, ev, tx| {
                if ev.key == Key::Escape && matches!(s.kernel.slots.untracked(&SLOT).state, State::Confirm { .. }) {
                    cancel(s, tx);
                    return true;
                }
                false
            })
            .with_dismiss(cancel),
    );
}

fn cancel(s: &mut App, tx: &mut Tx) {
    if !matches!(s.kernel.slots.untracked(&SLOT).state, State::Confirm { .. }) {
        return;
    }
    s.intent_event(Event::Dismiss, tx);
    AppOverlays::on_overlay_closed(s, OVERLAY);
    tx.instant();
}

fn confirm(s: &mut App, tx: &mut Tx) {
    let State::Confirm { intent, .. } = &s.kernel.slots.untracked(&SLOT).state else { return };
    let current = s.intent(intent.action.clone());
    if current.as_ref() != Some(intent.as_ref()) {
        let mut old = intent.as_ref().clone();
        cancel(s, tx);
        if let Some(next) = current {
            old.request.pending.clone_from(&next.request.pending);
            if old == next {
                s.intent_event(Event::Begin(Box::new(next)), tx);
                return;
            }
        }
        super::warn(s, "操作内容已变化，请重新发送");
        return;
    }
    AppOverlays::on_overlay_closed(s, OVERLAY);
    s.intent_event(Event::Confirm, tx);
}

fn label(s: &App, model: &ModelRef) -> String {
    let catalog = &s.composer_ext.pickers.catalog;
    let provider = catalog
        .models
        .find_ref(&model.provider, &model.id)
        .map(|m| m.group.as_str())
        .filter(|group| !group.is_empty())
        .unwrap_or(&model.provider);
    let variant = session_view::pickers::normalized_variant(&model.variant);
    if variant.is_empty() { format!("{provider} · {}", model.id) } else { format!("{provider} · {} · {variant}", model.id) }
}

fn view(s: &App, p: &Pal, cx: &Cx<App>) -> Vec<El> {
    let State::Confirm { intent, proposal } = &s.kernel.slots.get(&SLOT).state else { return Vec::new() };
    let k = &kit(p);
    let from = proposal.previous.as_ref().map_or_else(|| "服务默认模型".to_owned(), |m| label(s, m));
    let to = label(s, &proposal.model);
    let count = proposal.affected.len();
    let submit = match intent.action {
        Action::Compact { .. } => "切换并压缩",
        Action::Retry(_) => "切换并重试",
        _ => "切换并发送",
    };
    let actions = row()
        .w_full()
        .gap(8.0)
        .center_y()
        .pt(6.0)
        .child(spacer())
        .child(button("取消", ButtonVariant::Ghost).on_press(cancel).build(k).key("queue-change-cancel"))
        .child(button(submit, ButtonVariant::Submit).on_press(confirm).build(k).key("queue-change-confirm"));
    let card = dialog_card(p, DialogKind::Form)
        .key("queue-model-change")
        .role("dialog")
        .label("确认切换模型")
        .modal_tx(true, cancel)
        .child(
            col()
                .w_full()
                .px(18.0)
                .py(16.0)
                .gap(10.0)
                .child(text("确认切换模型").font(TITLE).color(p.text))
                .child(
                    text(format!("本会话有 {count} 条消息尚未投递。切换模型可能影响这些消息的执行。"))
                        .font(BODY)
                        .color(p.muted)
                        .wrap(),
                )
                .child(text(format!("当前模型  {from}")).font(BODY).color(p.muted).truncate().help(from))
                .child(text(format!("目标模型  {to}")).font(BODY).color(p.text).truncate().help(to))
                .child(actions),
        );
    sized_modal(OVERLAY, p, DialogSize::Normal, Fit::Content, dialog_window(cx, s.effective_zoom()), card)
}
