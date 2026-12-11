//! Left Studio control rail for the 「在线生图」 screen: header, collapsible searchable model
//! selector with group filter chips, multiline prompt + inspiration chips, size/count/quality
//! presets, native reference image picker, and primary generation CTA.

use opencode_ui::focus::FocusExt;
use opencode_ui::palette::{Pal, kit};
use opencode_ui::widgets::button;
use rune::{El, TextStyle, Tx, col, el, icon, row, spacer, text};
use rune_kit::{ButtonVariant, Loader, TextArea, TextInput};
use rune_theme_opencode::icons as ic;

use crate::App;

use super::{CatalogState, GenPhase, ICON, IMAGE_GEN, ImageModel, QualityPreset, SizePreset, State, actions, source};

const TITLE_STYLE: TextStyle = TextStyle::new(15.0, 620.0).lh(20.0);
const SUBTITLE_STYLE: TextStyle = TextStyle::new(12.0, 440.0).lh(16.0);
const SECTION_LABEL: TextStyle = TextStyle::new(12.0, 560.0).lh(16.0);
const ACTIVE_MODEL_STYLE: TextStyle = TextStyle::new(13.5, 600.0).lh(18.0);
const GROUP_LABEL: TextStyle = TextStyle::new(11.0, 560.0).lh(15.0);
const BODY_STYLE: TextStyle = TextStyle::new(12.5, 460.0).lh(17.0);
const CAPTION_STYLE: TextStyle = TextStyle::new(11.0, 440.0).lh(15.0);
const CHIP_STYLE: TextStyle = TextStyle::new(12.0, 500.0).lh(16.0);
const BADGE_STYLE: TextStyle = TextStyle::new(10.5, 580.0).lh(14.0);

const PRESET_PROMPTS: [(&str, &str); 3] = [
    (
        "赛博霓虹",
        "赛博朋克雨夜东京街头，湿润路面反射粉紫与青蓝霓虹灯光，电影级景深与体积光，精致高细节插画",
    ),
    (
        "扁平插画",
        "温暖现代的扁平矢量插画，极简几何构图，柔和奶油色与钴蓝撞色，阳光洒在咖啡馆窗边的绿植与书本",
    ),
    (
        "像素动图 GIF",
        "像素艺术动图 GIF，16-bit 复古掌机风格，篝火旁休息的可爱小猫与缓缓飘起的火星，循环动画，干净透明感构图",
    ),
];

pub(super) fn panel(p: &Pal, st: &State) -> El {
    let k = kit(p);
    let generating = st.phase.is_generating();
    let loading_models = st.catalog.is_loading();
    let models = st.catalog.models();
    let active_model = st.active_model();

    let mut content = col()
        .key("image-gen-controls-inner")
        .w_full()
        .gap(16.0)
        .child(header(p, loading_models, generating))
        .child(model_section(p, st, models, active_model, loading_models, generating))
        .child(prompt_section(p, st, generating))
        .child(params_section(p, st, generating));

    #[cfg(not(target_arch = "wasm32"))]
    {
        content = content.child(reference_section(p, st, generating));
    }

    let can_generate = !generating
        && !st.prompt.text.trim().is_empty()
        && active_model.is_some();

    let cta_label = if generating { "正在生成…" } else { "开始生成" };
    let cta = button(cta_label, ButtonVariant::Submit)
        .disabled(!can_generate)
        .on_press(|s: &mut App, tx: &mut Tx| source::generate(s, tx))
        .build(&k)
        .key("image-gen-submit")
        .w_full()
        .busy(generating);

    content = content.child(cta);

    if let GenPhase::Failed(err) = &st.phase {
        content = content.child(error_box(p, err));
    }

    content
}

fn header(p: &Pal, loading: bool, generating: bool) -> El {
    let k = kit(p);
    let badge = el()
        .key("image-gen-icon-badge")
        .size(32.0, 32.0)
        .radius(8.0)
        .fill(p.layer2)
        .border(1.0, p.border_muted)
        .center()
        .child(icon(&ICON, 16.0).color(p.accent));

    let titles = col()
        .grow(1.0)
        .min_w(0.0)
        .gap(2.0)
        .child(text("在线生图").font(TITLE_STYLE).color(p.text))
        .child(
            text("使用 WeiLai.Chat 生图模型在线创作")
                .font(SUBTITLE_STYLE)
                .color(p.muted)
                .truncate(),
        );

    let refresh_btn = button(if loading { "刷新中…" } else { "刷新" }, ButtonVariant::Ghost)
        .disabled(loading || generating)
        .on_press(|s: &mut App, tx: &mut Tx| source::refresh(s, tx))
        .build(&k)
        .key("image-gen-refresh")
        .busy(loading);

    row()
        .key("image-gen-header")
        .w_full()
        .gap(10.0)
        .center_y()
        .child(badge)
        .child(titles)
        .child(refresh_btn)
}

fn needs_onboarding(catalog: &CatalogState) -> bool {
    match catalog {
        CatalogState::NeedsAuth { .. } | CatalogState::Unavailable { .. } => true,
        CatalogState::Ready { models, .. } => models.is_empty(),
        CatalogState::Unloaded | CatalogState::Loading { .. } => false,
    }
}

fn onboarding_card(p: &Pal, catalog: &CatalogState) -> El {
    let k = kit(p);
    let (title, desc) = match catalog {
        CatalogState::NeedsAuth { message, .. } => (
            "请先登录 WeiLai.Chat",
            message
                .as_deref()
                .unwrap_or("登录后即可自动发现账号下的专用生图分组与可用图像模型。"),
        ),
        CatalogState::Unavailable { message, .. } => (
            "暂未获取到生图模型",
            message
                .as_deref()
                .unwrap_or("请确认已登录 WeiLai.Chat 账号并检查服务连接后重试。"),
        ),
        CatalogState::Ready { .. } => (
            "当前账号暂无可用生图模型",
            "请登录拥有生图分组的 WeiLai.Chat 账号，或在账号页刷新模型分组。",
        ),
        _ => ("", ""),
    };

    let login_btn = button("登录 WeiLai.Chat", ButtonVariant::Submit)
        .on_press(|s: &mut App, tx: &mut Tx| s.open_weilai_auth(tx))
        .build(&k)
        .key("image-gen-login");

    let retry_btn = button("刷新列表", ButtonVariant::Ghost)
        .on_press(|s: &mut App, tx: &mut Tx| source::refresh(s, tx))
        .build(&k)
        .key("image-gen-retry");

    col()
        .key("image-gen-onboarding")
        .w_full()
        .padding(14.0)
        .gap(10.0)
        .radius(10.0)
        .fill(p.layer1)
        .border(1.0, p.border_muted)
        .child(text(title).font(SECTION_LABEL).color(p.text))
        .child(text(desc).font(CAPTION_STYLE).color(p.muted).wrap())
        .child(row().gap(8.0).center_y().child(login_btn).child(retry_btn))
}

fn group_label_of(m: &ImageModel) -> &str {
    if m.group_name.trim().is_empty() { "默认分组" } else { m.group_name.as_str() }
}

fn collect_groups<'a>(models: &'a [ImageModel]) -> Vec<(&'a str, bool, usize)> {
    let mut groups: Vec<(&'a str, bool, usize)> = Vec::new();
    for m in models {
        let gname = group_label_of(m);
        if let Some(existing) = groups.iter_mut().find(|(name, _, _)| *name == gname) {
            existing.1 |= m.dedicated;
            existing.2 += 1;
        } else {
            groups.push((gname, m.dedicated, 1));
        }
    }
    groups
}

fn model_section(
    p: &Pal,
    st: &State,
    models: &[ImageModel],
    active: Option<&ImageModel>,
    loading: bool,
    disabled: bool,
) -> El {
    let mut section = col().key("image-gen-models-section").w_full().gap(8.0);
    let mut head = row()
        .w_full()
        .center_y()
        .gap(6.0)
        .child(text("模型选择").font(SECTION_LABEL).color(p.text))
        .child(spacer());
    if !models.is_empty() {
        head = head.child(
            text(format!("共 {} 个可用", models.len()))
                .font(CAPTION_STYLE)
                .color(p.faint),
        );
    }
    section = section.child(head);

    if needs_onboarding(&st.catalog) {
        return section.child(onboarding_card(p, &st.catalog));
    }

    if loading && models.is_empty() {
        return section.child(
            row()
                .w_full()
                .padding(12.0)
                .gap(8.0)
                .center_y()
                .radius(8.0)
                .fill(p.layer1)
                .border(1.0, p.border_muted)
                .child(Loader::new().size(14.0).build(&kit(p)))
                .child(text("正在加载生图模型…").font(CAPTION_STYLE).color(p.muted)),
        );
    }

    let expanded = st.model_picker.is_expanded();
    section = section.child(active_model_trigger(p, active, models.len(), expanded));

    if !expanded {
        return section;
    }

    section.child(model_picker_panel(p, st, models, active, disabled))
}

fn active_model_trigger(p: &Pal, active: Option<&ImageModel>, total: usize, expanded: bool) -> El {
    let (name, group, dedicated) = match active {
        Some(m) => (m.name.as_str(), group_label_of(m), m.dedicated),
        None => ("请选择生图模型", "", false),
    };

    let top_row = row()
        .w_full()
        .gap(6.0)
        .center_y()
        .child(text("当前生图模型").font(CAPTION_STYLE).color(p.faint))
        .child(
            el()
                .px(5.0)
                .py(1.0)
                .radius(4.0)
                .fill(p.layer2)
                .child(text(format!("{total} 个")).font(BADGE_STYLE).color(p.muted)),
        )
        .child(spacer())
        .child(text(if expanded { "收起" } else { "展开切换" }).font(CAPTION_STYLE).color(p.accent))
        .child(
            icon(&ic::CHEVRON_DOWN, 12.0)
                .color(p.accent)
                .icon_rotation(if expanded { 0.0 } else { -std::f32::consts::FRAC_PI_2 }),
        );

    let mut sub_row = row().w_full().gap(6.0).center_y();
    if !group.is_empty() {
        sub_row = sub_row.child(text(group).font(CAPTION_STYLE).color(p.muted).truncate());
    }
    if dedicated {
        sub_row = sub_row.child(recommended_pill(p));
    }

    col()
        .key("image-gen-active-model-card")
        .role("button")
        .label(format!("当前生图模型：{name}"))
        .w_full()
        .padding(10.0)
        .gap(4.0)
        .radius(10.0)
        .focus_inset(p)
        .fill(p.layer1)
        .border(1.0, if expanded { p.accent.alpha(0.65) } else { p.border_muted })
        .hover(p.hover)
        .press(p.pressed)
        .on_press(|s: &mut App, tx: &mut Tx| actions::toggle_model_picker(s, tx))
        .child(top_row)
        .child(text(name).font(ACTIVE_MODEL_STYLE).color(p.text).truncate())
        .children((!group.is_empty() || dedicated).then_some(sub_row))
}

fn model_picker_panel(
    p: &Pal,
    st: &State,
    models: &[ImageModel],
    active: Option<&ImageModel>,
    disabled: bool,
) -> El {
    let k = kit(p);
    let mut search = TextInput::new(&st.model_query)
        .placeholder("搜索模型名、ID 或分组…")
        .label("搜索生图模型")
        .leading_icon(&ic::MAGNIFYING_GLASS)
        .spellcheck(false)
        .width(None)
        .height(28.0)
        .disabled(disabled);
    if !st.model_query.text.is_empty() {
        search = search.clear_button().on_action(|s: &mut App, tx: &mut Tx| {
            let st = s.kernel.slots.get_mut(&IMAGE_GEN);
            st.model_query.replace_text("");
            st.model_query.focused = true;
            st.bump();
            tx.instant();
        });
    }
    let search_el = search
        .on_edit(|s: &mut App| &mut s.kernel.slots.get_mut(&IMAGE_GEN).model_query)
        .build(&k)
        .key("image-gen-model-search");

    let all_groups = collect_groups(models);
    let mut group_bar = row().key("image-gen-group-chips").w_full().flex_wrap().gap(5.0);
    if all_groups.len() > 1 {
        let all_active = st.model_group.is_none();
        group_bar = group_bar.child(group_filter_chip(
            p,
            "img-grp-all".to_owned(),
            "全部",
            false,
            all_active,
            disabled,
            |s, tx| actions::select_model_group(s, None, tx),
        ));
        for (idx, (gname, dedicated, _)) in all_groups.iter().enumerate() {
            let active_grp = st.model_group.as_deref() == Some(*gname);
            let target = (*gname).to_owned();
            group_bar = group_bar.child(group_filter_chip(
                p,
                format!("img-grp-{idx}"),
                gname,
                *dedicated,
                active_grp,
                disabled,
                move |s, tx| actions::select_model_group(s, Some(target.clone()), tx),
            ));
        }
    }

    let query = st.model_query.text.trim().to_ascii_lowercase();
    let mut grouped: Vec<(&str, bool, Vec<&ImageModel>)> = Vec::new();
    for m in models {
        let gname = group_label_of(m);
        if let Some(sel_g) = st.model_group.as_deref()
            && gname != sel_g
        {
            continue;
        }
        if !query.is_empty() {
            let matched = m.name.to_ascii_lowercase().contains(&query)
                || m.model_id.to_ascii_lowercase().contains(&query)
                || gname.to_ascii_lowercase().contains(&query);
            if !matched {
                continue;
            }
        }
        if let Some(existing) = grouped.iter_mut().find(|(name, _, _)| *name == gname) {
            existing.1 |= m.dedicated;
            existing.2.push(m);
        } else {
            grouped.push((gname, m.dedicated, vec![m]));
        }
    }

    let body = if grouped.is_empty() {
        col()
            .key("image-gen-models-empty")
            .w_full()
            .py(18.0)
            .gap(8.0)
            .center()
            .child(text("没有匹配的生图模型").font(CAPTION_STYLE).color(p.muted))
            .child(
                button("重置筛选", ButtonVariant::Ghost)
                    .on_press(|s: &mut App, tx: &mut Tx| actions::reset_model_filter(s, tx))
                    .build(&k)
                    .key("image-gen-reset-model-filter"),
            )
    } else {
        let mut list = col().key("image-gen-models-list").w_full().gap(8.0);
        for (g_idx, (gname, dedicated, items)) in grouped.into_iter().enumerate() {
            let mut ghead = row()
                .key(format!("img-group-head-{g_idx}"))
                .w_full()
                .gap(6.0)
                .center_y()
                .child(text(gname).font(GROUP_LABEL).color(p.muted).truncate());
            if dedicated {
                ghead = ghead.child(recommended_pill(p));
            }

            let mut rows = col().w_full().gap(4.0);
            for m in items {
                rows = rows.child(model_item_row(p, m, active.is_some_and(|c| c.key == m.key), disabled));
            }
            list = list.child(col().w_full().gap(5.0).child(ghead).child(rows));
        }
        let vp = col().w_full().max_h(190.0);
        session_view::scroller::scroller("image-gen-models-scroll")
            .stable_gutter()
            .build::<App>(p, vp, list)
    };

    col()
        .key("image-gen-model-picker-body")
        .w_full()
        .padding(8.0)
        .gap(8.0)
        .radius(9.0)
        .fill(p.layer1)
        .border(1.0, p.border_muted)
        .child(search_el)
        .children((all_groups.len() > 1).then_some(group_bar))
        .child(body)
}

fn model_item_row(p: &Pal, m: &ImageModel, selected: bool, disabled: bool) -> El {
    let key_owned = m.key.clone();
    let mut item_row = row()
        .key(format!("img-model-{}", m.key))
        .role("button")
        .label(m.name.clone())
        .w_full()
        .px(10.0)
        .py(7.0)
        .gap(8.0)
        .center_y()
        .radius(7.0)
        .focus_inset(p)
        .fill(if selected { p.layer2 } else { p.bg_base })
        .border(1.0, if selected { p.accent } else { p.border_muted })
        .child(
            el()
                .size(6.0, 6.0)
                .radius(3.0)
                .fill(if selected { p.accent } else { p.border }),
        )
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .gap(1.0)
                .child(text(m.name.clone()).font(BODY_STYLE).color(p.text).truncate())
                .children((m.name != m.model_id).then(|| {
                    text(m.model_id.clone())
                        .font(CAPTION_STYLE)
                        .color(p.faint)
                        .truncate()
                })),
        )
        .children(selected.then(|| icon(&ic::CHECK, 13.0).color(p.accent)));
    if !disabled {
        item_row = item_row
            .hover(if selected { p.layer2 } else { p.hover })
            .press(p.pressed)
            .on_press(move |s: &mut App, tx: &mut Tx| {
                actions::select_model(s, key_owned.clone(), tx);
            });
    }
    item_row
}

fn group_filter_chip(
    p: &Pal,
    key: String,
    label: &str,
    dedicated: bool,
    active: bool,
    disabled: bool,
    on_pick: impl Fn(&mut App, &mut Tx) + 'static,
) -> El {
    let mut chip = row()
        .key(key)
        .role("button")
        .label(label)
        .px(7.0)
        .py(3.0)
        .gap(4.0)
        .center_y()
        .radius(6.0)
        .focus_inset(p)
        .fill(if active { p.layer2 } else { p.bg_base })
        .border(1.0, if active { p.accent } else { p.border_muted })
        .child(text(label).font(CAPTION_STYLE).color(if active { p.text } else { p.muted }))
        .children(dedicated.then(|| text("推荐").font(BADGE_STYLE).color(p.accent)));
    if !disabled {
        chip = chip
            .hover(if active { p.layer2 } else { p.hover })
            .press(p.pressed)
            .on_press(on_pick);
    }
    chip
}

fn recommended_pill(p: &Pal) -> El {
    el()
        .px(6.0)
        .py(1.0)
        .radius(4.0)
        .fill(p.accent.alpha(0.14))
        .child(text("推荐").font(BADGE_STYLE).color(p.accent))
}

fn prompt_section(p: &Pal, st: &State, disabled: bool) -> El {
    let k = kit(p);
    let area = TextArea::new(&st.prompt)
        .width(None)
        .rows(4)
        .max_height(136.0)
        .scroll_bar(true)
        .return_inserts_newline(true)
        .placeholder("描述你想要的画面内容、风格、光影与细节（包含「动图 / GIF」可尝试生成动图）…")
        .disabled(disabled)
        .on_edit(|s: &mut App| &mut s.kernel.slots.get_mut(&IMAGE_GEN).prompt)
        .on_submit(|s: &mut App, tx: &mut Tx| source::generate(s, tx))
        .build(&k)
        .key("image-gen-prompt");

    let mut chips = row().key("image-gen-presets").w_full().flex_wrap().gap(6.0);
    for (idx, (label, prompt_text)) in PRESET_PROMPTS.iter().enumerate() {
        let mut chip = row()
            .key(format!("img-preset-{idx}"))
            .role("button")
            .label(*label)
            .px(8.0)
            .py(4.0)
            .radius(6.0)
            .fill(p.layer1)
            .border(1.0, p.border_muted)
            .focus_inset(p)
            .child(text(*label).font(CAPTION_STYLE).color(p.muted));
        if !disabled {
            chip = chip
                .hover(p.hover)
                .press(p.pressed)
                .on_press(move |s: &mut App, tx: &mut Tx| {
                    actions::apply_preset_prompt(s, prompt_text, tx);
                });
        }
        chips = chips.child(chip);
    }

    col()
        .key("image-gen-prompt-section")
        .w_full()
        .gap(8.0)
        .child(
            row()
                .w_full()
                .center_y()
                .child(text("画面提示词").font(SECTION_LABEL).color(p.text))
                .child(spacer())
                .child(text("⌘/Ctrl + 回车生成").font(CAPTION_STYLE).color(p.faint)),
        )
        .child(area)
        .child(chips)
}

fn params_section(p: &Pal, st: &State, disabled: bool) -> El {
    let mut size_row = row().w_full().gap(6.0);
    for preset in SizePreset::ALL {
        let active = st.size == preset;
        size_row = size_row.child(
            choice_chip(
                p,
                format!("img-size-{}", preset.as_str()),
                preset.label(),
                active,
                disabled,
                move |s, tx| actions::set_size(s, preset, tx),
            )
            .grow(1.0),
        );
    }

    let mut count_row = row().w_full().gap(6.0);
    for count in [1u8, 2, 4] {
        let active = st.count == count;
        let label = format!("{count} 张");
        count_row = count_row.child(
            choice_chip(
                p,
                format!("img-count-{count}"),
                &label,
                active,
                disabled,
                move |s, tx| actions::set_count(s, count, tx),
            )
            .grow(1.0),
        );
    }

    let mut quality_row = row().w_full().gap(6.0);
    for q in QualityPreset::ALL {
        let active = st.quality == q;
        quality_row = quality_row.child(
            choice_chip(
                p,
                format!("img-quality-{}", q.as_str()),
                q.label(),
                active,
                disabled,
                move |s, tx| actions::set_quality(s, q, tx),
            )
            .grow(1.0),
        );
    }

    col()
        .key("image-gen-params")
        .w_full()
        .gap(12.0)
        .child(col().w_full().gap(6.0).child(text("画面比例 / 尺寸").font(SECTION_LABEL).color(p.text)).child(size_row))
        .child(col().w_full().gap(6.0).child(text("生成张数").font(SECTION_LABEL).color(p.text)).child(count_row))
        .child(col().w_full().gap(6.0).child(text("画质").font(SECTION_LABEL).color(p.text)).child(quality_row))
}

fn choice_chip(
    p: &Pal,
    key: String,
    label: &str,
    active: bool,
    disabled: bool,
    on_pick: impl Fn(&mut App, &mut Tx) + 'static,
) -> El {
    let mut chip = row()
        .key(key)
        .role("button")
        .label(label)
        .h(30.0)
        .px(8.0)
        .center()
        .radius(7.0)
        .focus_inset(p)
        .fill(if active { p.layer2 } else { p.layer1 })
        .border(1.0, if active { p.accent } else { p.border_muted })
        .child(text(label).font(CHIP_STYLE).color(if active { p.text } else { p.muted }));
    if !disabled {
        chip = chip
            .hover(if active { p.layer2 } else { p.hover })
            .press(p.pressed)
            .on_press(on_pick);
    }
    chip
}

#[cfg(not(target_arch = "wasm32"))]
fn reference_section(p: &Pal, st: &State, disabled: bool) -> El {
    let k = kit(p);
    let pick_label = if st.reference_path.is_some() { "更换参考图" } else { "选择参考图" };
    let pick_btn = button(pick_label, ButtonVariant::Ghost)
        .disabled(disabled)
        .on_press(|s: &mut App, tx: &mut Tx| actions::pick_reference_image(s, tx))
        .build(&k)
        .key("image-gen-pick-ref");

    let mut row_el = row().w_full().gap(8.0).center_y().child(pick_btn);
    if let Some(ref_path) = st.reference_path.as_deref() {
        let fname = opencode_kit::path::basename(ref_path);
        let clear_btn = button("清除", ButtonVariant::Ghost)
            .disabled(disabled)
            .on_press(|s: &mut App, tx: &mut Tx| actions::clear_reference_image(s, tx))
            .build(&k)
            .key("image-gen-clear-ref");
        row_el = row_el
            .child(
                row()
                    .grow(1.0)
                    .min_w(0.0)
                    .px(8.0)
                    .py(4.0)
                    .gap(5.0)
                    .center_y()
                    .radius(6.0)
                    .fill(p.layer1)
                    .border(1.0, p.border_muted)
                    .child(icon(&ICON, 13.0).color(p.icon_muted))
                    .child(text(fname).font(CAPTION_STYLE).color(p.text).truncate()),
            )
            .child(clear_btn);
    } else {
        row_el = row_el.child(
            text("未选择，默认文生图")
                .font(CAPTION_STYLE)
                .color(p.faint)
                .truncate(),
        );
    }

    col()
        .key("image-gen-ref-section")
        .w_full()
        .gap(6.0)
        .child(text("参考图（图生图，选填）").font(SECTION_LABEL).color(p.text))
        .child(row_el)
}

fn error_box(p: &Pal, err: &str) -> El {
    row()
        .key("image-gen-error")
        .w_full()
        .padding(10.0)
        .radius(8.0)
        .fill(p.danger.alpha(0.08))
        .border(1.0, p.danger.alpha(0.45))
        .child(text(err).font(CAPTION_STYLE).color(p.danger).wrap())
}
