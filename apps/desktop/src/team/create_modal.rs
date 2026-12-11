//! Modal dialog for creating and dispatching a new multi-worker team member.

use opencode_feature_settings::SettingsHost as _;
use opencode_kit::model::Model;
use opencode_ui::dialog::{TITLE, dialog_close_button};
use opencode_ui::focus::FocusExt;
use opencode_ui::popup::{self, Item, Menu, MenuButton as _, PopupHost as _};
use opencode_ui::widgets::{BODY, DialogKind, DialogSize, Fit, button, dialog_card, dialog_window, sized_modal};
use rune::{Align, Cx, El, Key, KeyEvent, TextStyle, Tx, col, icon, row, spacer, text};
use rune_kit::{ButtonVariant, Switch, TextInput};
use rune_theme_opencode::icons as ic;

use super::state::{CreateWorkerDraft, SubmitPhase, TEAM_SLOT};
use crate::App;
use crate::palette::{Pal, kit};

const LABEL_STYLE: TextStyle = TextStyle::new(12.0, 530.0).lh(16.0);
const CHIP_STYLE: TextStyle = TextStyle::new(12.0, 480.0).lh(16.0);
const CAPTION_STYLE: TextStyle = TextStyle::new(11.5, 440.0).lh(15.0);
const MODEL_ANCHOR: &str = "team-create-model-trigger";
const DEFAULT_MODEL_ID: &str = "__default__";

const ROLE_PRESETS: [(&str, &str); 4] = [
    ("前端 UI", "frontend"),
    ("后端插件", "backend"),
    ("调研分析", "researcher"),
    ("只读复核", "reviewer"),
];

const VARIANT_CHOICES: [(Option<&str>, &str); 4] = [
    (None, "默认"),
    (Some("low"), "低"),
    (Some("medium"), "中"),
    (Some("high"), "高"),
];

const NON_CHAT_MARKERS: [&str; 20] = [
    "image", "dall-e", "dalle", "imagen", "flux", "midjourney", "ideogram", "recraft",
    "seedream", "nano-banana", "whisper", "tts", "audio", "video", "sora", "veo-",
    "kling", "embed", "moderation", "rerank",
];

fn is_chat_model(m: &Model) -> bool {
    if m.is_speed() {
        return false;
    }
    let check = |s: &str| {
        if s.contains("生图") || s.contains("画图") || s.contains("绘图") {
            return true;
        }
        let lower = s.to_ascii_lowercase();
        NON_CHAT_MARKERS.iter().any(|k| lower.contains(k))
    };
    !check(m.group.as_str()) && !check(m.id()) && !check(&m.name)
}

pub(crate) fn close(s: &mut App, tx: &mut Tx) {
    s.close_create_worker_modal(tx);
}

pub(crate) fn key(s: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if !s.kernel.slots.untracked(&TEAM_SLOT).modal.is_open() {
        return false;
    }
    if ev.key == Key::Escape {
        s.close_create_worker_modal(tx);
        return true;
    }
    false
}

fn apply_preset(s: &mut App, role_name: &str, default_label: &str, tx: &mut Tx) {
    if let Some(d) = s.kernel.slots.get_mut(&TEAM_SLOT).modal.draft_mut() {
        if d.phase.busy() {
            return;
        }
        let cur_label = d.label.text.trim();
        let is_auto = cur_label.is_empty()
            || cur_label.starts_with("worker-")
            || ROLE_PRESETS.iter().any(|(_, lbl)| *lbl == cur_label);
        if is_auto {
            d.label = rune::TextEdit::new(default_label);
        }
        d.role = rune::TextEdit::new(role_name);
    }
    tx.instant();
}

fn build_model_menu(s: &App, current: Option<&str>) -> Menu {
    let mut menu = Menu::new("选择 Worker 模型")
        .align(Align::Start)
        .gap(4.0)
        .rows_before_scroll(12.0)
        .item(Item::new(DEFAULT_MODEL_ID, "跟随角色默认").checked(current.is_none()));

    let mut grouped: Vec<(String, Vec<&Model>)> = Vec::new();
    for m in s.models().iter().filter(|m| is_chat_model(m)) {
        let group = if m.group.is_empty() { m.provider().to_owned() } else { m.group.to_string() };
        if let Some((_, items)) = grouped.iter_mut().find(|(g, _)| *g == group) {
            items.push(m);
        } else {
            grouped.push((group, vec![m]));
        }
    }
    if !grouped.is_empty() {
        menu = menu.separator();
    }
    for (group, items) in grouped {
        menu = menu.group(group);
        for m in items {
            let checked = current == Some(m.key.as_ref());
            menu = menu.item(Item::new(m.key.to_string(), m.name.to_string()).checked(checked));
        }
    }
    menu
}

fn model_display(s: &App, model_key: Option<&str>) -> (Option<String>, String) {
    let Some(key) = model_key.filter(|k| !k.is_empty()) else {
        return (None, "跟随角色默认".to_owned());
    };
    if let Some(m) = s.models().iter().find(|m| m.key.as_ref() == key) {
        let group = (!m.group.is_empty()).then(|| m.group.to_string());
        return (group, m.name.to_string());
    }
    (None, key.split_once(':').map_or(key, |(_, id)| id).to_owned())
}

fn chip_button(
    p: &Pal,
    key: String,
    label: &str,
    selected: bool,
    disabled: bool,
    press: impl Fn(&mut App, &mut Tx) + 'static,
) -> El {
    let mut b = row()
        .key(key)
        .role("button")
        .label(label.to_owned())
        .h(26.0)
        .px(10.0)
        .center()
        .radius(6.0)
        .focus_inset(p)
        .border(if selected { 1.0 } else { 0.5 }, if selected { p.accent.alpha(0.55) } else { p.border_muted })
        .border_layout()
        .fill(if selected { p.layer3 } else { p.layer1 })
        .child(text(label.to_owned()).font(CHIP_STYLE).color(if selected { p.text } else { p.muted }));
    if disabled {
        b.disabled(true).opacity(0.5)
    } else {
        if !selected {
            b = b.hover(p.hover).press(p.pressed);
        }
        b.on_press(press)
    }
}

fn form_content(s: &App, p: &Pal, d: &CreateWorkerDraft) -> El {
    let k = &kit(p);
    let busy = d.phase.busy();

    let mut presets = row().key("team-role-presets").w_full().gap(6.0).flex_wrap();
    for (role_name, default_label) in ROLE_PRESETS {
        let selected = d.role.text.trim() == role_name;
        presets = presets.child(chip_button(
            p,
            format!("team-preset-{default_label}"),
            role_name,
            selected,
            busy,
            move |s: &mut App, tx: &mut Tx| apply_preset(s, role_name, default_label, tx),
        ));
    }

    let label_field = TextInput::new(&d.label)
        .spellcheck(false)
        .disabled(busy)
        .placeholder("例如 frontend / backend")
        .label("Worker 标识")
        .width(None)
        .height(32.0)
        .on_edit_opt(|s: &mut App| s.kernel.slots.get_mut(&TEAM_SLOT).modal.draft_mut().map(|x| &mut x.label))
        .on_submit(|s: &mut App, tx: &mut Tx| s.submit_create_worker(tx))
        .build(k)
        .key("team-create-label");

    let role_field = TextInput::new(&d.role)
        .spellcheck(false)
        .disabled(busy)
        .placeholder("例如 前端 UI 开发")
        .label("角色分工")
        .width(None)
        .height(32.0)
        .on_edit_opt(|s: &mut App| s.kernel.slots.get_mut(&TEAM_SLOT).modal.draft_mut().map(|x| &mut x.role))
        .on_submit(|s: &mut App, tx: &mut Tx| s.submit_create_worker(tx))
        .build(k)
        .key("team-create-role");

    let (group_name, model_name) = model_display(s, d.model_key.as_deref());
    let menu_open = s.popup().open_at(MODEL_ANCHOR);
    let current_model = d.model_key.clone();
    let mut model_label = row().grow(1.0).shrink().min_w(0.0).gap(4.0).center_y();
    if let Some(g) = group_name {
        model_label = model_label
            .child(text(g).font(CHIP_STYLE).color(p.faint).truncate())
            .child(text("/").font(CHIP_STYLE).color(p.faint));
    }
    model_label = model_label.child(
        text(model_name)
            .font(CHIP_STYLE)
            .color(if d.model_key.is_some() { p.text } else { p.muted })
            .truncate(),
    );
    let model_trigger = row()
        .key(MODEL_ANCHOR)
        .role("button")
        .label("选择 Worker 模型")
        .expanded(menu_open)
        .w_full()
        .h(32.0)
        .px(10.0)
        .gap(6.0)
        .center_y()
        .radius(6.0)
        .border(0.5, p.border_muted)
        .border_layout()
        .fill(if menu_open { p.pressed } else { p.layer1 })
        .hover(if menu_open { p.pressed } else { p.layer2 })
        .press(p.pressed)
        .focus_inset(p)
        .menu_button(MODEL_ANCHOR, move |s: &mut App, tx: &mut Tx| {
            let menu = build_model_menu(s, current_model.as_deref());
            popup::open_drawn(s, menu, MODEL_ANCHOR, tx, |s: &mut App, picked, tx| {
                let Some(val) = picked else { return };
                if let Some(draft) = s.kernel.slots.get_mut(&TEAM_SLOT).modal.draft_mut() {
                    draft.model_key = (val != DEFAULT_MODEL_ID).then(|| val.to_owned());
                }
                tx.instant();
            });
        })
        .child(model_label)
        .child(icon(&ic::CHEVRON_DOWN, 14.0).color(p.icon_muted));

    let mut variants = row().key("team-create-variants").gap(6.0).center_y();
    for (val, label) in VARIANT_CHOICES {
        let selected = d.variant.as_deref() == val;
        let owned = val.map(str::to_owned);
        variants = variants.child(chip_button(
            p,
            format!("team-variant-{}", val.unwrap_or("default")),
            label,
            selected,
            busy,
            move |s: &mut App, tx: &mut Tx| {
                if let Some(draft) = s.kernel.slots.get_mut(&TEAM_SLOT).modal.draft_mut() {
                    draft.variant = owned.clone();
                }
                tx.instant();
            },
        ));
    }

    let worktree_row = row()
        .key("team-create-worktree")
        .w_full()
        .px(12.0)
        .py(10.0)
        .gap(12.0)
        .center_y()
        .radius(8.0)
        .fill(p.layer1)
        .border(0.5, p.border_muted)
        .child(
            col()
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .gap(2.0)
                .child(text("独立 Git Worktree").font(LABEL_STYLE).color(p.text))
                .child(text("Git 仓库可用，非 Git 目录自动共享工作区").font(CAPTION_STYLE).color(p.muted).wrap()),
        )
        .child(
            Switch::new(d.use_worktree)
                .web()
                .disabled(busy)
                .label("独立 Git Worktree")
                .hide_label()
                .on_toggle_tx(|s: &mut App, tx: &mut Tx| {
                    if let Some(draft) = s.kernel.slots.get_mut(&TEAM_SLOT).modal.draft_mut() {
                        draft.use_worktree = !draft.use_worktree;
                    }
                    tx.instant();
                })
                .build(k),
        );

    let task_field = TextInput::new(&d.initial_task)
        .disabled(busy)
        .placeholder("可选：创建后立即派发给该 Worker 的任务简报…")
        .label("初始任务简报")
        .width(None)
        .height(34.0)
        .on_edit_opt(|s: &mut App| s.kernel.slots.get_mut(&TEAM_SLOT).modal.draft_mut().map(|x| &mut x.initial_task))
        .on_submit(|s: &mut App, tx: &mut Tx| s.submit_create_worker(tx))
        .build(k)
        .key("team-create-task");

    let mut body = col()
        .key("team-create-body")
        .w_full()
        .px(16.0)
        .py(8.0)
        .gap(12.0)
        .child(col().w_full().gap(6.0).child(text("快捷角色").font(LABEL_STYLE).color(p.text)).child(presets))
        .child(
            row()
                .w_full()
                .gap(10.0)
                .child(col().grow(1.0).shrink().min_w(0.0).gap(5.0).child(text("Worker 标识").font(LABEL_STYLE).color(p.text)).child(label_field))
                .child(col().grow(1.0).shrink().min_w(0.0).gap(5.0).child(text("角色分工").font(LABEL_STYLE).color(p.text)).child(role_field)),
        )
        .child(col().w_full().gap(5.0).child(text("模型").font(LABEL_STYLE).color(p.text)).child(model_trigger))
        .child(row().w_full().gap(10.0).center_y().child(text("思考程度").font(LABEL_STYLE).color(p.text)).child(spacer()).child(variants))
        .child(worktree_row)
        .child(col().w_full().gap(5.0).child(text("初始任务简报（选填）").font(LABEL_STYLE).color(p.text)).child(task_field));

    if let SubmitPhase::Failed(msg) = &d.phase {
        body = body.child(text(msg.clone()).key("team-create-error").role("alert").font(BODY).color(p.danger).wrap());
    }
    body
}

pub(crate) fn view(s: &App, p: &Pal, cx: &Cx<App>) -> Vec<El> {
    let Some(draft) = s.kernel.slots.get(&TEAM_SLOT).modal.draft() else {
        return Vec::new();
    };
    let k = &kit(p);
    let busy = draft.phase.busy();

    let header = row()
        .key("team-create-header")
        .w_full()
        .px(16.0)
        .pt(16.0)
        .pb(8.0)
        .gap(8.0)
        .center_y()
        .child(icon(&ic::OUTLINE_BRAIN, 16.0).color(p.accent))
        .child(text("添加团队 Worker").font(TITLE).color(p.text))
        .child(spacer())
        .child(dialog_close_button(p, "team-create-close").on_press(|s: &mut App, tx: &mut Tx| close(s, tx)));

    let cancel_btn = button("取消", ButtonVariant::Ghost)
        .disabled(busy)
        .on_press(|s: &mut App, tx: &mut Tx| close(s, tx))
        .build(k)
        .key("team-create-cancel");

    let submit_btn = button(if busy { "正在创建…" } else { "创建并派发" }, ButtonVariant::Submit)
        .disabled(busy)
        .on_press(|s: &mut App, tx: &mut Tx| s.submit_create_worker(tx))
        .build(k)
        .key("team-create-submit")
        .busy(busy);

    let footer = row()
        .key("team-create-footer")
        .w_full()
        .px(16.0)
        .pt(8.0)
        .pb(16.0)
        .gap(8.0)
        .center_y()
        .child(spacer())
        .child(cancel_btn)
        .child(submit_btn);

    let card = dialog_card(p, DialogKind::Form)
        .key("team-create-card")
        .role("dialog")
        .label("添加团队 Worker")
        .clip_soft(0.0)
        .modal_tx(true, move |s: &mut App, tx: &mut Tx| {
            if !busy {
                close(s, tx);
            }
        })
        .child(header)
        .child(form_content(s, p, draft))
        .child(footer);

    sized_modal(
        "weilai-team-create-dialog",
        p,
        DialogSize::Large,
        Fit::Content,
        dialog_window(cx, s.effective_zoom()),
        card,
    )
}
