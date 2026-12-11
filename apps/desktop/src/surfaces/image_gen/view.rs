//! Main Studio page layout and right-hand preview stage + persistent history gallery for 「在线生图」.

use opencode_ui::focus::FocusExt;
use opencode_ui::palette::{Pal, kit};
use opencode_ui::widgets::button;
use rune::{El, SurfaceFit, TextStyle, Tx, col, el, icon, row, spacer, text};
use rune_kit::{ButtonVariant, Loader};
use rune_theme_opencode::icons as ic;

use crate::App;

use super::{
    CachedImageState, GenPhase, GeneratedImage, ICON, IMAGE_GEN, State, actions, controls,
    format_bytes, format_time, source,
};

const WIDE_BP: f32 = 820.0;
const RAIL_W: f32 = 340.0;

const STAGE_TITLE: TextStyle = TextStyle::new(14.0, 580.0).lh(20.0);
const BODY_STYLE: TextStyle = TextStyle::new(13.0, 440.0).lh(19.0);
const META_STYLE: TextStyle = TextStyle::new(12.0, 460.0).lh(17.0);
const CAPTION_STYLE: TextStyle = TextStyle::new(11.0, 440.0).lh(15.0);
const BADGE_STYLE: TextStyle = TextStyle::new(10.5, 600.0).lh(14.0);

pub fn page(s: &App, p: &Pal, panel_sz: [f32; 2]) -> El {
    let st = s.kernel.slots.get(&IMAGE_GEN);
    let w = if panel_sz[0] <= 0.0 { 1080.0 } else { panel_sz[0] };
    let wide = w >= WIDE_BP;
    let fade = || rune::ScrollFade::strength(14.0);

    if wide {
        let stage_w = (w - RAIL_W - 48.0).max(360.0);
        let left_vp = col().w(RAIL_W).h_full().min_h(0.0).scroll_fade(fade());
        let left_inner = col()
            .key("image-gen-left-inner")
            .w_full()
            .padding(20.0)
            .child(controls::panel(p, st));
        let left = session_view::scroller::scroller("image-gen-controls-scroll")
            .stable_gutter()
            .build::<App>(p, left_vp, left_inner);

        let right_vp = col().grow(1.0).shrink().min_w(0.0).h_full().min_h(0.0).scroll_fade(fade());
        let right_inner = col()
            .key("image-gen-stage-inner")
            .w_full()
            .padding(24.0)
            .gap(20.0)
            .child(stage_and_gallery(s, p, st, stage_w, true));
        let right = session_view::scroller::scroller("image-gen-stage-scroll")
            .stable_gutter()
            .build::<App>(p, right_vp, right_inner);

        row()
            .key("image-gen-panel")
            .w_full()
            .h_full()
            .min_h(0.0)
            .child(left)
            .child(el().w(1.0).h_full().fill(p.border_muted))
            .child(right)
    } else {
        let stage_w = (w - 32.0).max(280.0);
        let vp = col().w_full().h_full().min_h(0.0).scroll_fade(fade());
        let inner = col()
            .key("image-gen-stacked-inner")
            .w_full()
            .padding(16.0)
            .gap(20.0)
            .child(controls::panel(p, st))
            .child(rune::rule(1.0, p.border_muted))
            .child(stage_and_gallery(s, p, st, stage_w, false));
        let scrolled = session_view::scroller::scroller("image-gen-stage-scroll")
            .stable_gutter()
            .build::<App>(p, vp, inner);

        col()
            .key("image-gen-panel")
            .w_full()
            .h_full()
            .min_h(0.0)
            .child(scrolled)
    }
}

fn stage_and_gallery(s: &App, p: &Pal, st: &State, stage_w: f32, wide: bool) -> El {
    let mut out = col().key("image-gen-right").w_full().gap(20.0);

    if let GenPhase::Generating { model_label, size_label, prompt_preview, .. } = &st.phase {
        out = out.child(generating_card(p, model_label, size_label, prompt_preview));
    }

    if let Some(item) = st.selected_item() {
        out = out.child(preview_stage(s, p, st, item, wide));
    } else if !st.phase.is_generating() {
        out = out.child(empty_welcome(p));
    }

    // Always render the persistent History section so users clearly see local archive & past runs.
    out.child(history_gallery(p, st, stage_w))
}

fn generating_card(p: &Pal, model_label: &str, size_label: &str, prompt_preview: &str) -> El {
    row()
        .key("image-gen-progress")
        .w_full()
        .padding(16.0)
        .gap(14.0)
        .center_y()
        .radius(12.0)
        .fill(p.layer1)
        .border(1.0, p.accent.alpha(0.55))
        .child(Loader::new().size(20.0).build(&kit(p)))
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .gap(4.0)
                .child(
                    row()
                        .gap(8.0)
                        .center_y()
                        .flex_wrap()
                        .child(text("正在绘制图片，请稍候…").font(STAGE_TITLE).color(p.text))
                        .child(tag_pill(p, model_label))
                        .child(tag_pill(p, size_label)),
                )
                .child(
                    text(prompt_preview)
                        .font(CAPTION_STYLE)
                        .color(p.muted)
                        .truncate(),
                ),
        )
}

fn preview_stage(s: &App, p: &Pal, st: &State, item: &GeneratedImage, wide: bool) -> El {
    let k = kit(p);
    let cached = st.images.get(&item.id);
    let ready = matches!(cached, Some(CachedImageState::Ready { .. }));
    let busy_del = st.history_op.is_busy();
    let stage_h = if wide { 400.0 } else { 300.0 };

    let canvas = match cached {
        Some(CachedImageState::Ready { image, .. }) => {
            let id_open = item.id.clone();
            el()
                .key(format!("image-gen-stage-pic-{}", item.id))
                .role("button")
                .label("点击全屏查看图片")
                .w_full()
                .h(stage_h)
                .padding(12.0)
                .center()
                .focus_inset(p)
                .on_press(move |s: &mut App, tx: &mut Tx| actions::open_lightbox(s, &id_open, tx))
                .child(
                    el()
                        .w_full()
                        .h_full()
                        .radius(8.0)
                        .clip_rounded(8.0)
                        .pixels_fit(image.pixels(), SurfaceFit::Fit),
                )
        }
        Some(CachedImageState::Failed(err)) => {
            let id_retry = item.id.clone();
            col()
                .w_full()
                .h(stage_h)
                .gap(10.0)
                .center()
                .child(text(format!("预览加载失败：{err}")).font(META_STYLE).color(p.danger))
                .child(
                    button("重试加载", ButtonVariant::Neutral)
                        .on_press(move |s: &mut App, tx: &mut Tx| source::ensure_image_loaded(s, &id_retry, tx))
                        .build(&k)
                        .key("image-gen-reload-pic"),
                )
        }
        _ => col()
            .w_full()
            .h(stage_h)
            .gap(10.0)
            .center()
            .child(Loader::new().size(20.0).build(&k))
            .child(text("正在加载图片预览…").font(META_STYLE).color(p.muted)),
    };

    let id_view = item.id.clone();
    let id_del = item.id.clone();

    let mut toolbar = row()
        .key("image-gen-toolbar")
        .w_full()
        .flex_wrap()
        .gap(8.0)
        .center_y()
        .child(
            button("保存到本地", ButtonVariant::Neutral)
                .on_press(|s: &mut App, tx: &mut Tx| actions::save_selected_image(s, tx))
                .build(&k)
                .key("image-gen-act-save"),
        )
        .child(
            button("全屏查看", ButtonVariant::Neutral)
                .disabled(!ready)
                .on_press(move |s: &mut App, tx: &mut Tx| actions::open_lightbox(s, &id_view, tx))
                .build(&k)
                .key("image-gen-act-view"),
        );

    #[cfg(not(target_arch = "wasm32"))]
    {
        let local_path = item.file_path.trim();
        if !local_path.is_empty() && std::path::Path::new(local_path).exists() {
            let reveal_path = local_path.to_owned();
            toolbar = toolbar.child(
                button(actions::reveal_label(), ButtonVariant::Ghost)
                    .on_press(move |s: &mut App, tx: &mut Tx| {
                        actions::reveal_local_file(s, reveal_path.clone(), tx);
                    })
                    .build(&k)
                    .key("image-gen-act-reveal"),
            );
        }
    }

    toolbar = toolbar
        .child(
            button("复制图片", ButtonVariant::Ghost)
                .disabled(!ready)
                .on_press(|s: &mut App, tx: &mut Tx| actions::copy_selected_image(s, tx))
                .build(&k)
                .key("image-gen-act-copy"),
        )
        .child(
            button("复用提示词", ButtonVariant::Ghost)
                .on_press(|s: &mut App, tx: &mut Tx| actions::reuse_selected_prompt(s, tx))
                .build(&k)
                .key("image-gen-act-reuse"),
        )
        .child(spacer())
        .child(
            button("删除", ButtonVariant::Danger)
                .disabled(busy_del)
                .on_press(move |s: &mut App, tx: &mut Tx| source::delete_history_item(s, id_del.clone(), tx))
                .build(&k)
                .key("image-gen-act-del"),
        );

    let time_str = format_time(item.created_at);
    let size_str = format_bytes(st.item_bytes_size(item));

    let mut meta_tags = row()
        .w_full()
        .flex_wrap()
        .gap(6.0)
        .center_y()
        .child(tag_pill(p, item.format_tag()));
    if !item.model_id.is_empty() {
        meta_tags = meta_tags.child(tag_pill(p, &item.model_id));
    }
    if !item.group_name.is_empty() {
        meta_tags = meta_tags.child(tag_pill(p, &item.group_name));
    }
    if !item.size.is_empty() {
        meta_tags = meta_tags.child(tag_pill(p, &item.size));
    }
    if !size_str.is_empty() {
        meta_tags = meta_tags.child(tag_pill(p, &size_str));
    }
    if !time_str.is_empty() {
        meta_tags = meta_tags.child(tag_pill(p, &time_str));
    }

    let mut meta = col()
        .key("image-gen-meta")
        .w_full()
        .gap(8.0)
        .child(meta_tags);

    if !item.prompt.trim().is_empty() {
        meta = meta.child(text(item.prompt.clone()).font(BODY_STYLE).color(p.text).wrap());
    }
    if let Some(revised) = item.revised_prompt.as_deref()
        && revised != item.prompt.trim()
    {
        meta = meta.child(
            col()
                .w_full()
                .padding(10.0)
                .gap(4.0)
                .radius(8.0)
                .fill(p.bg_base)
                .border(1.0, p.border_muted)
                .child(text("模型优化提示词").font(CAPTION_STYLE).color(p.faint))
                .child(text(revised).font(META_STYLE).color(p.muted).wrap()),
        );
    }

    if !item.file_path.trim().is_empty() {
        let tilde_path = opencode_kit::path::tilde(item.file_path.trim(), &s.home);
        let mut archive_row = row()
            .w_full()
            .gap(6.0)
            .center_y()
            .child(icon(&ic::FOLDER, 13.0).color(p.icon_muted))
            .child(text("本地归档").font(CAPTION_STYLE).color(p.faint))
            .child(text(tilde_path).font(CAPTION_STYLE).color(p.muted).grow(1.0).min_w(0.0).truncate());
        if !size_str.is_empty() {
            archive_row = archive_row.child(text(size_str).font(CAPTION_STYLE).color(p.faint));
        }
        meta = meta
            .child(rune::rule(1.0, p.border_muted))
            .child(archive_row);
    }

    col()
        .key("image-gen-stage")
        .w_full()
        .gap(12.0)
        .child(
            col()
                .w_full()
                .radius(12.0)
                .fill(p.layer1)
                .border(1.0, p.border_muted)
                .clip_rounded(12.0)
                .child(canvas),
        )
        .child(toolbar)
        .child(
            col()
                .w_full()
                .padding(14.0)
                .radius(10.0)
                .fill(p.layer1)
                .border(1.0, p.border_muted)
                .child(meta),
        )
}

fn empty_welcome(p: &Pal) -> El {
    col()
        .key("image-gen-empty")
        .w_full()
        .min_h(260.0)
        .padding(28.0)
        .gap(12.0)
        .center()
        .radius(12.0)
        .fill(p.layer1)
        .border(1.0, p.border_muted)
        .child(
            el()
                .size(48.0, 48.0)
                .radius(12.0)
                .fill(p.layer2)
                .border(1.0, p.border_muted)
                .center()
                .child(icon(&ICON, 22.0).color(p.accent)),
        )
        .child(text("开始在线生图").font(STAGE_TITLE).color(p.text))
        .child(
            text("在左侧选择 WeiLai.Chat 生图模型、输入提示词与比例，即可直接生成高清静图或像素动图。")
                .font(META_STYLE)
                .color(p.muted)
                .wrap(),
        )
}

fn history_gallery(p: &Pal, st: &State, stage_w: f32) -> El {
    let k = kit(p);
    let cols = if stage_w >= 860.0 {
        4
    } else if stage_w >= 580.0 {
        3
    } else {
        2
    };

    let mut head = row()
        .key("image-gen-history-head")
        .w_full()
        .gap(6.0)
        .center_y()
        .child(text(format!("历史记录 ({})", st.history.len())).font(STAGE_TITLE).color(p.text))
        .child(spacer());

    #[cfg(not(target_arch = "wasm32"))]
    {
        let has_dir = st.resolved_storage_dir().is_some();
        head = head.child(
            button("打开本地目录", ButtonVariant::Ghost)
                .disabled(!has_dir)
                .on_press(|s: &mut App, tx: &mut Tx| actions::open_storage_dir(s, tx))
                .build(&k)
                .key("image-gen-open-storage-dir"),
        );
    }

    head = head.child(
        button("清空历史", ButtonVariant::Ghost)
            .disabled(st.history_op.is_busy() || st.history.is_empty())
            .on_press(|s: &mut App, tx: &mut Tx| source::clear_history(s, tx))
            .build(&k)
            .key("image-gen-clear-history"),
    );

    if st.history.is_empty() {
        let empty = col()
            .key("image-gen-history-empty")
            .w_full()
            .padding(20.0)
            .gap(6.0)
            .center()
            .radius(10.0)
            .fill(p.layer1)
            .border(1.0, p.border_muted)
            .child(text("暂无历史记录").font(META_STYLE).color(p.text))
            .child(
                text("生成的图片会自动归档在此，支持随时切换预览、复用提示词与保存到本地。")
                    .font(CAPTION_STYLE)
                    .color(p.muted)
                    .wrap(),
            );
        return col()
            .key("image-gen-history")
            .w_full()
            .gap(10.0)
            .child(head)
            .child(empty);
    }

    let mut grid = col().key("image-gen-gallery-grid").w_full().gap(10.0);
    for (r_idx, chunk) in st.history.chunks(cols).enumerate() {
        let mut line = row().key(format!("img-hist-row-{r_idx}")).w_full().gap(10.0);
        for item in chunk {
            line = line.child(thumb_card(p, st, item));
        }
        for pad in chunk.len()..cols {
            line = line.child(el().key(format!("img-hist-pad-{r_idx}-{pad}")).grow(1.0).min_w(0.0));
        }
        grid = grid.child(line);
    }

    col()
        .key("image-gen-history")
        .w_full()
        .gap(10.0)
        .child(head)
        .child(grid)
}

fn thumb_card(p: &Pal, st: &State, item: &GeneratedImage) -> El {
    let selected = st.selected_id.as_deref() == Some(item.id.as_str());
    let id = item.id.clone();

    let preview = match st.images.get(&item.id) {
        Some(CachedImageState::Ready { image, .. }) => el()
            .w_full()
            .h(124.0)
            .radius(7.0)
            .clip_rounded(7.0)
            .pixels_fit(image.pixels(), SurfaceFit::Fill),
        Some(CachedImageState::Loading) => el()
            .w_full()
            .h(124.0)
            .radius(7.0)
            .fill(p.layer2)
            .center()
            .child(Loader::new().size(14.0).build(&kit(p))),
        _ => el()
            .w_full()
            .h(124.0)
            .radius(7.0)
            .fill(p.layer2)
            .center()
            .child(icon(&ICON, 18.0).color(p.icon_muted)),
    };

    let prompt_label = if item.prompt.trim().is_empty() {
        "未命名作品"
    } else {
        item.prompt.trim()
    };
    let time_str = format_time(item.created_at);
    let size_str = format_bytes(st.item_bytes_size(item));

    col()
        .key(format!("img-thumb-{}", item.id))
        .role("button")
        .label(prompt_label)
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .padding(7.0)
        .gap(5.0)
        .radius(10.0)
        .focus_inset(p)
        .fill(if selected { p.layer2 } else { p.layer1 })
        .border(if selected { 2.0 } else { 1.0 }, if selected { p.accent } else { p.border_muted })
        .hover(if selected { p.layer2 } else { p.hover })
        .press(p.pressed)
        .on_press(move |s: &mut App, tx: &mut Tx| actions::select_image(s, id.clone(), tx))
        .child(preview)
        .child(text(prompt_label).font(CAPTION_STYLE).color(p.text).truncate())
        .child(
            row()
                .w_full()
                .gap(4.0)
                .center_y()
                .child(text(item.model_id.clone()).font(BADGE_STYLE).color(p.faint).truncate())
                .child(spacer())
                .child(text(item.format_tag()).font(BADGE_STYLE).color(p.muted)),
        )
        .children((!time_str.is_empty() || !size_str.is_empty()).then(|| {
            row()
                .w_full()
                .gap(4.0)
                .center_y()
                .child(text(time_str).font(BADGE_STYLE).color(p.faint).truncate())
                .child(spacer())
                .child(text(size_str).font(BADGE_STYLE).color(p.faint))
        }))
}

fn tag_pill(p: &Pal, label: &str) -> El {
    el()
        .px(7.0)
        .py(2.0)
        .radius(5.0)
        .fill(p.layer2)
        .border(1.0, p.border_muted)
        .child(text(label).font(BADGE_STYLE).color(p.muted))
}
