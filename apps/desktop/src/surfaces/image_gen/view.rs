//! Conversational image workspace: one scrollable timeline and a fixed composer.
use opencode_ui::focus::FocusExt;
use opencode_ui::palette::{Pal, kit};
use opencode_ui::widgets::button;
use rune::{El, SurfaceFit, TextStyle, Tx, col, el, icon, row, spacer, text};
use rune_kit::{ButtonVariant, Loader};
use rune_theme_opencode::icons as ic;
use std::collections::HashSet;

use super::chat::{self, Event, Pane};
use super::{
    CachedImageState, GenPhase, GeneratedImage, ICON, IMAGE_GEN, State, actions, composer, controls, format_bytes, format_time,
    source,
};
use crate::App;

const TITLE: TextStyle = TextStyle::new(15.0, 590.0).lh(21.0);
const HEAD: TextStyle = TextStyle::new(24.0, 610.0).lh(32.0);
const BODY: TextStyle = TextStyle::new(14.0, 450.0).lh(21.0);
const META: TextStyle = TextStyle::new(12.0, 460.0).lh(17.0);
const LABEL: TextStyle = TextStyle::new(13.0, 550.0).lh(18.0);

fn centered(inner: El) -> El {
    col().w_full().center().child(inner)
}

pub(crate) fn region(s: &App, p: &Pal, panel_sz: [f32; 2], shell: impl std::hash::Hash) -> El {
    let gutters = ["image-gen-stage-scroll", "image-gen-models-scroll"].map(|k| session_view::scroller::gutter(k) > 0.0);
    let inputs = (shell, panel_sz.map(f32::to_bits), super::slot_version(s), gutters);
    rune::region_with("image-gen-panel", inputs, || page(s, p, panel_sz))
}

pub fn page(s: &App, p: &Pal, panel_sz: [f32; 2]) -> El {
    let st = s.kernel.slots.get(&IMAGE_GEN);
    let width = if panel_sz[0] > 0.0 { panel_sz[0] } else { 1024.0 };
    let short = panel_sz[1] > 0.0 && panel_sz[1] < 520.0;
    let narrow = width < 570.0;
    let pad = if narrow { 10.0 } else { 22.0 };
    let on_chat = st.chat.pane == Pane::Thread;
    let body = match &st.chat.pane {
        Pane::Thread => conversation(s, p, st, width, panel_sz[1], short),
        Pane::History => history(s, p, st, narrow),
        Pane::Models => controls::models(p, st),
        Pane::Options => controls::params_section(p, st, false),
        _ => confirm(p, st),
    };
    let mut inner = col()
        .key("image-gen-content")
        .w_full()
        .max_w(if on_chat { 788.0 } else { 680.0 })
        .py(if short { 8.0 } else { 20.0 })
        .gap(14.0);
    if let Some(msg) = &st.chat.notice {
        inner = inner.child(text(msg.clone()).font(META).color(p.muted).wrap());
    }
    inner = inner.child(body);
    let scroller = session_view::scroller::scroller("image-gen-stage-scroll").stable_gutter().build::<App>(
        p,
        col().w_full().grow(1.0).shrink().min_h(0.0).scroll_fade(rune::ScrollFade::strength(12.0)),
        col().w_full().px(pad).child(centered(inner)),
    );
    let mut pane = col().key("image-gen-panel").w_full().h_full().min_h(0.0).child(toolbar(p, st, width)).child(scroller);
    if on_chat {
        pane = pane.child(col().w_full().px(pad).pt(4.0).pb(if short { 6.0 } else { 16.0 }).child(centered(composer::dock(
            p,
            st,
            width - 2.0 * pad,
            short,
        ))));
    } else if st.chat.pane == Pane::Options {
        pane = pane.child(
            col().w_full().padding(14.0).child(centered(
                button("完成", ButtonVariant::Submit)
                    .on_press(|s: &mut App, tx: &mut Tx| chat::dispatch(s, Event::Reset, tx))
                    .build(&kit(p))
                    .key("image-params-done"),
            )),
        );
    }
    pane
}

fn toolbar(p: &Pal, st: &State, width: f32) -> El {
    let k = kit(p);
    let busy = st.phase.is_generating() || st.history_op.is_busy();
    let title = match &st.chat.pane {
        Pane::Thread => "在线生图",
        Pane::Models => "生图模型",
        Pane::Options => "生成参数",
        Pane::History => "历史对话",
        _ => "确认操作",
    };
    let mut bar =
        row().key("image-gen-header").w_full().min_w(0.0).px(if width < 480.0 { 8.0 } else { 18.0 }).py(8.0).center_y().gap(5.0);
    if width >= 420.0 {
        bar = bar.child(icon(&ICON, 17.0).color(p.icon_muted));
    }
    bar = bar.child(text(title).font(TITLE).color(p.text));
    if width > 670.0
        && st.chat.pane == Pane::Thread
        && let Some(id) = st.thread()
        && let Some(item) = st.history.iter().rev().find(|i| i.thread == id)
    {
        bar = bar
            .child(text(" / ").font(META).color(p.faint))
            .child(text(item.prompt.clone()).font(META).color(p.muted).shrink().max_w(270.0).truncate());
    }
    bar = bar.child(spacer());
    if matches!(st.chat.pane, Pane::Thread | Pane::Models | Pane::History) {
        let mut refresh = el()
            .key("image-gen-refresh")
            .role("button")
            .label("刷新模型与历史")
            .w(30.0)
            .h(30.0)
            .center()
            .radius(7.0)
            .focus_inset(p)
            .child(icon(&ic::REFRESH, 14.0).color(p.icon_muted));
        if !busy && !st.catalog.is_loading() {
            refresh = refresh.hover(p.hover).press(p.pressed).on_press(source::refresh);
        }
        bar = bar.child(refresh);
    }
    if st.chat.pane == Pane::Thread {
        if width >= 460.0 {
            bar = bar.child(
                button("接口", ButtonVariant::Ghost)
                    .disabled(busy)
                    .on_press(|s: &mut App, tx: &mut Tx| s.open_custom_provider(tx))
                    .build(&k)
                    .key("image-gen-manage-api"),
            );
        }
        bar = bar
            .child(
                button("历史", ButtonVariant::Ghost)
                    .disabled(busy)
                    .on_press(|s: &mut App, tx: &mut Tx| chat::dispatch(s, Event::View(Pane::History), tx))
                    .build(&k)
                    .key("image-gen-history"),
            )
            .child(
                button("新对话", ButtonVariant::Neutral)
                    .disabled(busy)
                    .on_press(|s: &mut App, tx: &mut Tx| chat::open_thread(s, None, tx))
                    .build(&k)
                    .key("image-gen-new"),
            );
    } else {
        bar = bar.child(
            button("返回对话", ButtonVariant::Ghost)
                .disabled(busy)
                .on_press(|s: &mut App, tx: &mut Tx| chat::dispatch(s, Event::Reset, tx))
                .build(&k)
                .key("image-gen-back"),
        );
    }
    col().w_full().child(bar).child(rune::rule(1.0, p.border_muted))
}

fn welcome(p: &Pal, st: &State, height: f32, short: bool) -> El {
    let k = kit(p);
    let top = if short {
        4.0
    } else if st.history.is_empty() {
        ((height - 475.0) * 0.34).clamp(26.0, 190.0)
    } else {
        26.0
    };
    let mut welcome = col().key("image-gen-empty").w_full().center().gap(14.0).pt(top);
    if !short {
        welcome = welcome.child(
            el().w(48.0).h(48.0).radius(15.0).center().fill(p.accent.alpha(0.11)).child(icon(&ICON, 24.0).color(p.accent)),
        );
    }
    welcome = welcome.child(text("想画一张什么样的图？").font(if short { TITLE } else { HEAD }).color(p.text).wrap());
    let mut suggestions = row().key("image-gen-presets").flex_wrap().center().gap(7.0);
    for (i, (label, prompt)) in controls::PRESET_PROMPTS.iter().copied().enumerate() {
        suggestions = suggestions.child(
            button(label, ButtonVariant::Neutral)
                .on_press(move |s: &mut App, tx: &mut Tx| actions::apply_preset_prompt(s, prompt, tx))
                .build(&k)
                .key(format!("img-preset-{i}")),
        );
    }
    if st.catalog.is_loading() {
        welcome = welcome.child(text("正在加载模型与历史…").font(META).color(p.muted));
    } else if st.catalog.models().is_empty() {
        welcome = welcome.child(text("选择生图服务，或先写下你的想法。").font(BODY).color(p.muted).wrap()).child(
            row()
                .center()
                .flex_wrap()
                .gap(6.0)
                .child(
                    button("添加 OpenAI 或 Gemini", ButtonVariant::Submit)
                        .on_press(|s: &mut App, tx: &mut Tx| s.open_custom_provider(tx))
                        .build(&k)
                        .key("image-gen-providers"),
                )
                .child(
                    button("登录 WeiLai.Chat", ButtonVariant::Neutral)
                        .on_press(|s: &mut App, tx: &mut Tx| s.open_weilai_auth(tx))
                        .build(&k)
                        .key("image-gen-login"),
                ),
        );
    } else {
        welcome = welcome.child(text("从一段描述开始，或上传参考图继续创作。").font(BODY).color(p.muted).wrap());
    }
    welcome = welcome.child(suggestions);
    let drafts = st.chat.saved_drafts(&st.history);
    if !st.history.is_empty() || !drafts.is_empty() {
        let mut seen = HashSet::new();
        let mut recent = col().w_full().max_w(510.0).pt(16.0).gap(3.0).child(text("继续最近的对话").font(META).color(p.muted));
        if let Some((id, label)) = drafts.into_iter().next() {
            recent = recent.child(draft_row(p, id, label));
        }
        for item in st.history.iter().filter(|i| seen.insert(i.thread.as_str())).take(3) {
            recent = recent.child(history_row(p, item, st, true));
        }
        welcome = welcome.child(recent);
    }
    welcome
}

fn user(p: &Pal, prompt: &str, reference: bool) -> El {
    let mut bubble = col().shrink().min_w(0.0).max_w(570.0).px(14.0).py(10.0).radius(14.0).gap(5.0).fill(p.layer2);
    if reference {
        bubble = bubble.child(text("已附参考图").font(META).color(p.muted));
    }
    row().w_full().child(spacer()).child(bubble.child(text(prompt).font(BODY).color(p.text).wrap()))
}

fn conversation(s: &App, p: &Pal, st: &State, width: f32, height: f32, short: bool) -> El {
    let mut list = col().key("image-conversation").w_full().gap(18.0);
    if let Some(thread) = st.thread() {
        let mut last = None;
        for item in st.history.iter().rev().filter(|i| i.thread == thread) {
            if item.imported {
                list = list.child(
                    row()
                        .w_full()
                        .gap(7.0)
                        .center_y()
                        .child(icon(&ICON, 16.0).color(p.icon_muted))
                        .child(text("本地导入").font(LABEL).color(p.text))
                        .child(text(item.prompt.clone()).font(META).color(p.muted).truncate().shrink())
                        .child(spacer())
                        .child(text(format_time(item.created_at)).font(META).color(p.faint)),
                );
            } else if last != Some(&item.turn) {
                list = list.child(user(p, &item.prompt, item.parent.is_some())).child(
                    row()
                        .w_full()
                        .gap(7.0)
                        .center_y()
                        .child(icon(&ICON, 16.0).color(p.accent))
                        .child(text(item.group_name.clone()).font(LABEL).color(p.text).truncate().shrink())
                        .child(text(item.model_id.clone()).font(META).color(p.muted).truncate().shrink())
                        .child(spacer())
                        .child(text(format_time(item.created_at)).font(META).color(p.faint)),
                );
                if let Some(answer) = &item.response {
                    list = list.child(text(answer.clone()).font(BODY).color(p.text).wrap());
                }
                last = Some(&item.turn);
            }
            list = list.child(picture(s, p, st, item, width));
        }
    } else if matches!(st.phase, GenPhase::Idle) {
        list = list.child(welcome(p, st, height, short));
    }
    match &st.phase {
        GenPhase::Generating { model_label, size_label, prompt_preview, .. } => {
            list = list.child(user(p, prompt_preview, st.chat.reference.label(st).is_some())).child(
                row()
                    .w_full()
                    .gap(9.0)
                    .center_y()
                    .key("image-gen-progress")
                    .child(Loader::new().size(16.0).build(&kit(p)))
                    .child(text("正在绘制…").font(LABEL).color(p.text))
                    .child(text(format!("{model_label} · {size_label}")).font(META).color(p.muted).truncate().shrink()),
            );
        }
        #[cfg(not(target_arch = "wasm32"))]
        GenPhase::Importing { .. } => list = list.child(text("正在存入本地对话…").font(META).color(p.muted)),
        GenPhase::Stopping { .. } => list = list.child(text("正在停止等待…").font(META).color(p.muted)),
        GenPhase::Failed(msg) => {
            if let Some(attempt) = &st.chat.attempt {
                list = list.child(user(p, &attempt.prompt, attempt.attached)).child(
                    row()
                        .w_full()
                        .center_y()
                        .gap(8.0)
                        .child(icon(&ICON, 16.0).color(p.accent))
                        .child(text(attempt.model.clone()).font(LABEL).color(p.text).truncate().shrink()),
                );
            }
            list = list.child(
                col()
                    .key("image-gen-error")
                    .w_full()
                    .padding(14.0)
                    .gap(8.0)
                    .radius(10.0)
                    .fill(p.danger.alpha(0.06))
                    .child(text(msg.clone()).font(LABEL).color(p.danger).wrap())
                    .child(
                        row()
                            .gap(6.0)
                            .flex_wrap()
                            .child(
                                button("刷新历史", ButtonVariant::Neutral)
                                    .on_press(source::refresh)
                                    .build(&kit(p))
                                    .key("image-error-refresh"),
                            )
                            .child(
                                button("更换模型", ButtonVariant::Ghost)
                                    .on_press(|s: &mut App, tx: &mut Tx| chat::dispatch(s, Event::View(Pane::Models), tx))
                                    .build(&kit(p))
                                    .key("image-error-model"),
                            ),
                    ),
            );
        }
        GenPhase::Idle => {}
    }
    list
}

fn picture(s: &App, p: &Pal, st: &State, item: &GeneratedImage, width: f32) -> El {
    let k = kit(p);
    let id = item.id.clone();
    let busy = st.phase.is_generating() || st.history_op.is_busy();
    let highlight = st.chat.reference.archive() == Some(item.id.as_str());
    let ready = matches!(st.images.get(&item.id), Some(CachedImageState::Ready { .. }));
    let height = (width * 0.56).clamp(174.0, if item.size == "1536x1024" { 342.0 } else { 418.0 });
    let canvas = match st.images.get(&item.id) {
        Some(CachedImageState::Ready { preview, .. }) => el()
            .key(format!("image-gen-stage-pic-{id}"))
            .role("button")
            .label("全屏查看图片")
            .w_full()
            .h(height)
            .center()
            .padding(6.0)
            .radius(12.0)
            .focus_inset(p)
            .fill(p.layer1)
            .border(1.0, if highlight { p.accent.alpha(0.55) } else { p.border_muted })
            .on_press(move |s: &mut App, tx: &mut Tx| actions::open_lightbox(s, &id, tx))
            .child(el().w_full().h_full().radius(8.0).clip_rounded(8.0).pixels_fit(preview.image.pixels(), SurfaceFit::Fit)),
        Some(CachedImageState::Loading) => col().w_full().h(height).center().child(Loader::new().size(18.0).build(&k)),
        state => {
            let label = if let Some(CachedImageState::Failed(reason)) = state {
                format!("加载失败 · {reason}")
            } else {
                "原图已保存在图库".to_owned()
            };
            col()
                .w_full()
                .padding(18.0)
                .gap(8.0)
                .center()
                .radius(10.0)
                .fill(p.layer1)
                .child(text(label).font(META).color(p.muted).wrap())
                .child(
                    button("加载图片", ButtonVariant::Neutral)
                        .on_press(move |s: &mut App, tx: &mut Tx| source::load_requested(s, &id, tx))
                        .build(&k)
                        .key(format!("image-reload-{}", item.id)),
                )
        }
    };
    let use_id = item.id.clone();
    let save = item.id.clone();
    let copy = item.id.clone();
    let reuse = item.id.clone();
    let delete = item.id.clone();
    let mut tools = row().w_full().flex_wrap().center_y().gap(4.0);
    if item.format_tag() != "GIF" {
        tools = tools.child(
            button(if highlight { "已作参考" } else { "继续改图" }, ButtonVariant::Neutral)
                .disabled(busy || highlight)
                .on_press(move |s: &mut App, tx: &mut Tx| chat::continue_from(s, &use_id, tx))
                .build(&k)
                .key(format!("image-continue-{}", item.id)),
        );
    }
    tools = tools
        .child(
            button("保存", ButtonVariant::Ghost)
                .on_press(move |s: &mut App, tx: &mut Tx| actions::save_image(s, &save, tx))
                .build(&k)
                .key(format!("image-save-{}", item.id)),
        )
        .child(
            button("复制", ButtonVariant::Ghost)
                .disabled(!ready)
                .on_press(move |s: &mut App, tx: &mut Tx| actions::copy_image(s, &copy, tx))
                .build(&k)
                .key(format!("image-copy-{}", item.id)),
        );
    if !item.imported {
        tools = tools.child(
            button("复用提示词", ButtonVariant::Ghost)
                .disabled(busy)
                .on_press(move |s: &mut App, tx: &mut Tx| chat::reuse(s, &reuse, tx))
                .build(&k)
                .key(format!("image-reuse-{}", item.id)),
        );
    }
    #[cfg(not(target_arch = "wasm32"))]
    if !item.file_path.is_empty() && s.live_server_ref().is_some_and(|v| v.is_local()) {
        let path = item.file_path.clone();
        tools = tools.child(
            button(actions::reveal_label(), ButtonVariant::Ghost)
                .on_press(move |s: &mut App, tx: &mut Tx| actions::reveal_local_file(s, path.clone(), tx))
                .build(&k)
                .key(format!("image-reveal-{}", item.id)),
        );
    }
    #[cfg(target_arch = "wasm32")]
    let _ = s;
    tools = tools.child(
        button("删除", ButtonVariant::Ghost)
            .disabled(busy)
            .on_press(move |s: &mut App, tx: &mut Tx| chat::dispatch(s, Event::View(Pane::Delete(delete.clone())), tx))
            .build(&k)
            .key(format!("image-delete-{}", item.id)),
    );
    let mut body = col()
        .key(format!("image-answer-{}", item.id))
        .w_full()
        .gap(6.0)
        .child(canvas)
        .child(
            text(format!(
                "{}  ·  {}  ·  {}",
                item.format_tag(),
                if item.imported {
                    "原图"
                } else if item.size == "auto" {
                    "自动尺寸"
                } else {
                    &item.size
                },
                format_bytes(st.item_bytes_size(item))
            ))
            .font(META)
            .color(p.faint),
        )
        .child(tools);
    if let Some(revised) = &item.revised_prompt
        && revised != &item.prompt
    {
        body = body.child(text(format!("模型优化提示词  {revised}")).font(META).color(p.muted).wrap());
    }
    body
}

fn draft_row(p: &Pal, id: String, label: String) -> El {
    row()
        .key(format!("image-draft-{id}"))
        .role("button")
        .label(label.clone())
        .w_full()
        .center_y()
        .gap(10.0)
        .px(10.0)
        .py(12.0)
        .radius(10.0)
        .focus_inset(p)
        .hover(p.hover)
        .press(p.pressed)
        .child(text("草稿").font(LABEL).color(p.accent))
        .child(text(label).font(LABEL).color(p.text).shrink().min_w(0.0).truncate())
        .on_press(move |s: &mut App, tx: &mut Tx| chat::open_thread(s, Some(&id), tx))
}

fn history_row(p: &Pal, item: &GeneratedImage, st: &State, compact: bool) -> El {
    let id = item.id.clone();
    let thread = &item.thread;
    let title = st.history.iter().rev().find(|it| &it.thread == thread).unwrap_or(item);
    let mut line = row()
        .key(format!("image-thread-{id}"))
        .role("button")
        .label(title.prompt.clone())
        .w_full()
        .center_y()
        .gap(10.0)
        .px(10.0)
        .py(9.0)
        .radius(10.0)
        .focus_inset(p)
        .hover(p.hover)
        .press(p.pressed);
    if let Some(CachedImageState::Ready { preview, .. }) = st.images.get(&item.id) {
        line = line.child(el().w(42.0).h(42.0).clip_rounded(6.0).pixels_fit(preview.image.pixels(), SurfaceFit::Fit));
    } else {
        line = line.child(el().w(38.0).h(38.0).radius(7.0).center().fill(p.layer2).child(icon(&ICON, 17.0).color(p.icon_muted)));
    }
    let count = st.history.iter().filter(|i| &i.thread == thread).count();
    let detail = if compact {
        format!("{} · {count} 张", item.model_id)
    } else {
        format!("{} · {} · {count} 张", item.group_name, item.model_id)
    };
    if st.chat.has_draft(thread) {
        line = line.child(text("草稿").font(META).color(p.accent));
    }
    line.child(
        col()
            .grow(1.0)
            .shrink()
            .min_w(0.0)
            .gap(3.0)
            .child(text(title.prompt.clone()).font(LABEL).color(p.text).truncate())
            .child(text(detail).font(META).color(p.muted).truncate()),
    )
    .child(text(format_time(item.created_at)).font(META).color(p.faint))
    .on_press(move |s: &mut App, tx: &mut Tx| chat::open_thread(s, Some(&id), tx))
}

fn history(s: &App, p: &Pal, st: &State, narrow: bool) -> El {
    let k = kit(p);
    let mut seen = HashSet::new();
    let mut body = col().w_full().gap(5.0);
    let drafts = st.chat.saved_drafts(&st.history);
    if !drafts.is_empty() {
        body = body.child(text("未发送的草稿仅保留在当前窗口").font(META).color(p.muted).wrap());
        for (id, label) in drafts {
            body = body.child(draft_row(p, id, label));
        }
    }
    for item in st.history.iter().filter(|i| seen.insert(i.thread.as_str())) {
        body = body.child(history_row(p, item, st, narrow));
    }
    if seen.is_empty() {
        body = body.child(text("生成的图片和提示词会按对话保存在这里。").font(BODY).color(p.muted).wrap());
    }
    if st.history.len() < st.chat.archive_total && st.history.len() < 360 {
        body = body.child(
            button("加载更早的图片", ButtonVariant::Ghost)
                .disabled(st.catalog.is_loading())
                .on_press(|s: &mut App, tx: &mut Tx| {
                    let st = s.kernel.slots.get_mut(&IMAGE_GEN);
                    st.chat.history_limit = (st.history.len() + 60).min(360);
                    source::refresh(s, tx);
                })
                .build(&k)
                .key("image-history-more"),
        );
    }
    let mut tools = row()
        .w_full()
        .center_y()
        .flex_wrap()
        .gap(6.0)
        .child(text(format!("{} 段对话 · 图库共 {} 张", seen.len(), st.chat.archive_total)).font(META).color(p.muted))
        .child(spacer());
    #[cfg(not(target_arch = "wasm32"))]
    if s.live_server_ref().is_some_and(|v| v.is_local()) && st.resolved_storage_dir().is_some() {
        tools = tools.child(
            button("打开本地目录", ButtonVariant::Ghost)
                .on_press(actions::open_storage_dir)
                .build(&k)
                .key("image-gen-open-storage-dir"),
        );
    }
    #[cfg(target_arch = "wasm32")]
    let _ = s;
    tools = tools.child(
        button("清空历史", ButtonVariant::Ghost)
            .disabled(st.history.is_empty() || st.history_op.is_busy() || st.catalog.is_loading())
            .on_press(|s: &mut App, tx: &mut Tx| chat::dispatch(s, Event::View(Pane::Clear), tx))
            .build(&k)
            .key("image-gen-clear-history"),
    );
    col().w_full().gap(8.0).child(tools).child(body)
}

fn confirm(p: &Pal, st: &State) -> El {
    let k = kit(p);
    let (title, description, action, danger) = match &st.chat.pane {
        Pane::Delete(id) => {
            let item = st.history.iter().find(|it| &it.id == id).map_or("", |i| i.prompt.as_str());
            ("删除这张图片？", format!("图库中的原图及这条记录将被移除，操作无法撤销。\n{item}"), "删除", true)
        }
        Pane::Clear => (
            "清空全部生图历史？",
            format!(
                "将删除当前服务的 {} 张原图与对应对话，包括未加载的旧记录。已另存的文件不受影响。此操作无法撤销。",
                st.chat.archive_total
            ),
            "全部删除",
            true,
        ),
        Pane::Retry => {
            ("上一轮可能已经受理", "建议先刷新历史记录。如果仍然发送，供应商可能再次计费。".to_owned(), "仍要发送", false)
        }
        Pane::Transfer { image, .. } => {
            let source = if st.history.iter().any(|i| i.id == *image && i.imported) {
                "这张图片来自本地。"
            } else {
                "这张图片来自另一模型或账号。"
            };
            (
                "将参考图发送给当前模型？",
                format!(
                    "{source}继续后将把当前提示词和选中的图片发送给 {}。",
                    st.active_model().map_or_else(|| "新接口".to_owned(), |m| m.title())
                ),
                "确认发送",
                false,
            )
        }
        _ => return col(),
    };
    let mut buttons = row().w_full().flex_wrap().center_y().gap(7.0);
    if st.chat.pane == Pane::Retry {
        buttons = buttons.child(
            button("刷新历史", ButtonVariant::Neutral)
                .on_press(|s: &mut App, tx: &mut Tx| {
                    chat::dispatch(s, Event::Reset, tx);
                    source::refresh(s, tx);
                })
                .build(&k)
                .key("image-recheck"),
        );
    }
    buttons = buttons
        .child(spacer())
        .child(
            button("取消", ButtonVariant::Ghost)
                .on_press(|s: &mut App, tx: &mut Tx| chat::dispatch(s, Event::Reset, tx))
                .build(&k)
                .key("image-cancel"),
        )
        .child(
            button(action, if danger { ButtonVariant::Danger } else { ButtonVariant::Submit })
                .on_press(|s: &mut App, tx: &mut Tx| chat::dispatch(s, Event::Confirm, tx))
                .build(&k)
                .key("image-confirm"),
        );
    col()
        .key("image-confirmation")
        .w_full()
        .gap(14.0)
        .padding(20.0)
        .radius(14.0)
        .fill(p.layer1)
        .border(1.0, p.border_muted)
        .child(text(title).font(TITLE).color(p.text))
        .child(text(description).font(BODY).color(p.muted).wrap())
        .child(buttons)
}
