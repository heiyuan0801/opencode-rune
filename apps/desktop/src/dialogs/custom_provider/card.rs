use opencode_ui::widgets::{badge, button};
use rune::{El, TextStyle, Tx, col, row, text};
use rune_kit::ButtonVariant;

use super::{App, CustomProviderItem, Event, ITEM_TITLE, Pal, Phase, Protocol, dispatch, kit};

const CAPTION_STYLE: TextStyle = TextStyle::new(11.5, 440.0).lh(15.0);

pub(super) fn provider_card(p: &Pal, item: &CustomProviderItem, editing: bool, narrow: bool, phase: &Phase) -> El {
    let k = &kit(p);
    let busy = phase.busy();
    let refreshing = matches!(phase, Phase::Refreshing(id) if id == &item.id);
    let removing = matches!(phase, Phase::Removing(id) if id == &item.id);
    let id_edit = item.id.clone();
    let id_refresh = item.id.clone();
    let id_remove = item.id.clone();

    let mut title_row = row()
        .w_full()
        .flex_wrap()
        .gap(6.0)
        .center_y()
        .child(text(item.name.clone()).font(ITEM_TITLE).color(p.text).shrink().min_w(0.0).truncate())
        .child(badge(p, format!("{} 个模型", item.model_count)));
    if item.protocol != Protocol::Compatible {
        title_row = title_row.child(badge(p, item.protocol.label()));
    }
    if editing {
        title_row = title_row.child(badge(p, "编辑中"));
    }

    let subtitle = if item.has_key && !item.masked_key.is_empty() {
        format!("{} · Key {}", item.base_url, item.masked_key)
    } else {
        format!("{} · 无 API Key", item.base_url)
    };
    let info = if narrow { col().w_full() } else { col().grow(1.0).shrink() };
    let mut info_col =
        info.min_w(0.0).gap(2.0).child(title_row).child(text(subtitle).font(CAPTION_STYLE).color(p.muted).truncate());
    if let Some(label) = &item.source {
        info_col = info_col.child(text(label.clone()).font(CAPTION_STYLE).color(p.muted).wrap());
    }
    if let Some(warning) = &item.warning {
        info_col = info_col.child(text(warning.clone()).font(CAPTION_STYLE).color(p.warning).wrap());
    }
    if let Some(err) = &item.error {
        info_col = info_col.child(text(err.clone()).font(CAPTION_STYLE).color(p.danger).wrap());
    }

    let edit_btn = button("编辑", ButtonVariant::Ghost)
        .disabled(busy)
        .on_press(move |s: &mut App, tx: &mut Tx| dispatch(s, Event::EditProvider(id_edit.clone()), tx))
        .build(k)
        .key(format!("custom-provider-edit-{}", item.id));
    let refresh_btn = button(if refreshing { "刷新中…" } else { "刷新" }, ButtonVariant::Ghost)
        .disabled(busy)
        .on_press(move |s: &mut App, tx: &mut Tx| dispatch(s, Event::RefreshProvider(id_refresh.clone()), tx))
        .build(k)
        .key(format!("custom-provider-refresh-{}", item.id))
        .busy(refreshing);
    let remove_btn = button(if removing { "删除中…" } else { "删除" }, ButtonVariant::GhostMuted)
        .disabled(busy)
        .on_press(move |s: &mut App, tx: &mut Tx| dispatch(s, Event::RemoveProvider(id_remove.clone()), tx))
        .build(k)
        .key(format!("custom-provider-remove-{}", item.id))
        .busy(removing);

    let container = if narrow { col() } else { row().center_y() };
    container
        .key(format!("custom-provider-item-{}", item.id))
        .w_full()
        .px(12.0)
        .py(10.0)
        .gap(8.0)
        .radius(8.0)
        .fill(p.layer1)
        .border(1.0, if editing { p.accent } else { p.border })
        .child(info_col)
        .child(row().gap(6.0).center_y().flex_wrap().child(edit_btn).child(refresh_btn).child(remove_btn))
}
