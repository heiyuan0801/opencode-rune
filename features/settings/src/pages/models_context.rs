//! Per-model custom context window controls for Settings › Models.
//!
//! Renders a compact clickable context badge (`1M 上下文` / `200K 上下文`) on each model row that
//! opens a preset menu (`128K` .. `2M`, custom input, reset to default) or an inline input field.

use opencode_kit::model::Model;
use opencode_ui::focus::FocusExt;
use opencode_ui::palette::{Pal, kit};
use opencode_ui::popup::{self, Item, Menu, MenuButton as _, PopupHost};
use rune::{El, Key, KeyEvent, TextEdit, TextStyle, Tx, icon, row, text};
use rune_kit::{ButtonVariant, TextInput};
use rune_theme_opencode::icons as ic;

use crate::host::SettingsHost;

const PILL_FONT: TextStyle = TextStyle::new(11.5, 480.0).lh(15.0);

const PRESETS: [(&str, &str, u64); 7] = [
    ("128K", "128,000", 128_000),
    ("200K", "200,000", 200_000),
    ("256K", "256,000", 256_000),
    ("400K", "400,000", 400_000),
    ("512K", "512,000", 512_000),
    ("1M", "1,000,000", 1_000_000),
    ("2M", "2,000,000", 2_000_000),
];

/// Inline custom context-limit editor open on one model row in Settings › Models.
pub struct ContextEdit {
    pub key: String,
    pub field: TextEdit,
}

impl ContextEdit {
    pub fn blur(&mut self) {
        self.field.focused = false;
    }
}

pub fn format_limit(tokens: u64) -> String {
    if tokens == 0 {
        return "默认上下文".to_owned();
    }
    if tokens >= 1_000_000 {
        let m = tokens as f64 / 1_000_000.0;
        if (m - m.round()).abs() < 0.01 {
            format!("{}M 上下文", m.round() as u64)
        } else {
            format!("{m:.1}M 上下文")
        }
    } else if tokens >= 1_000 {
        let k = tokens as f64 / 1_000.0;
        if (k - k.round()).abs() < 0.01 {
            format!("{}K 上下文", k.round() as u64)
        } else {
            format!("{k:.1}K 上下文")
        }
    } else {
        format!("{tokens} 上下文")
    }
}

pub fn parse_context_input(raw: &str) -> Option<u64> {
    let s = raw.trim().replace([',', '_', ' '], "");
    if s.is_empty() {
        return None;
    }
    let lower = s.to_ascii_lowercase();
    let tokens = if let Some(num) = lower.strip_suffix('m') {
        (num.parse::<f64>().ok()? * 1_000_000.0).round()
    } else if let Some(num) = lower.strip_suffix('k') {
        (num.parse::<f64>().ok()? * 1_000.0).round()
    } else {
        let n = lower.parse::<f64>().ok()?;
        if n > 0.0 && n < 1024.0 {
            // Treat short bare inputs like "200" or "1000" as K tokens.
            (n * 1_000.0).round()
        } else {
            n.round()
        }
    };
    if !tokens.is_finite() || tokens < 1024.0 || tokens > 100_000_000.0 {
        return None;
    }
    Some(tokens as u64)
}

pub fn is_editing(s: &dyn SettingsHost, key: &str) -> bool {
    s.settings_pages().context_edit.as_ref().is_some_and(|e| e.key == key)
}

fn menu_anchor(key: &str) -> String {
    format!("settings-model-ctx-{key}")
}

fn start_edit(s: &mut dyn SettingsHost, key: &str, current: u64, tx: &mut Tx) {
    let prefill = if current >= 1_000_000 && current % 1_000_000 == 0 {
        format!("{}M", current / 1_000_000)
    } else if current >= 1_000 && current % 1_000 == 0 {
        format!("{}K", current / 1_000)
    } else if current > 0 {
        current.to_string()
    } else {
        String::new()
    };
    let mut field = TextEdit::new(&prefill);
    field.focused = true;
    s.settings_pages_mut().context_edit = Some(ContextEdit { key: key.to_owned(), field });
    tx.instant();
}

fn cancel_edit(s: &mut dyn SettingsHost, tx: &mut Tx) {
    s.settings_pages_mut().context_edit = None;
    tx.instant();
}

fn commit_edit(s: &mut dyn SettingsHost, tx: &mut Tx) {
    let Some((key, raw)) = s.settings_pages().context_edit.as_ref().map(|e| (e.key.clone(), e.field.text.clone())) else {
        return;
    };
    let Some(tokens) = parse_context_input(&raw) else {
        s.toast_fail("上下文格式无效".into(), "请输入如 1M、512K、200K 或具体 Token 数".into());
        return;
    };
    s.settings_pages_mut().context_edit = None;
    s.set_model_context_limit(&key, Some(tokens), tx);
    tx.instant();
}

fn edit_key(s: &mut dyn SettingsHost, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if ev.key == Key::Escape {
        cancel_edit(s, tx);
        return true;
    }
    false
}

fn open_menu<H: SettingsHost + PopupHost + 'static>(s: &mut H, key: String, current: u64, custom: bool, tx: &mut Tx) {
    let anchor = menu_anchor(&key);
    let mut menu = Menu::new("上下文窗口上限").align(rune::Align::End).gap(4.0);
    for (label, tokens_text, value) in PRESETS {
        let active = current == value;
        menu = menu.item(Item::new(format!("ctx-{value}"), label).note(tokens_text).checked(active));
    }
    menu = menu.separator().item(Item::new("ctx-custom", "自定义数值…"));
    if custom {
        menu = menu.item(Item::new("ctx-reset", "恢复默认"));
    }
    popup::open_drawn(s, menu, anchor, tx, move |s: &mut H, picked, tx| match picked {
        Some("ctx-custom") => start_edit(s, &key, current, tx),
        Some("ctx-reset") => {
            s.set_model_context_limit(&key, None, tx);
            tx.instant();
        }
        Some(id) => {
            if let Some(val) = id.strip_prefix("ctx-").and_then(|n| n.parse::<u64>().ok()) {
                s.set_model_context_limit(&key, Some(val), tx);
                tx.instant();
            }
        }
        None => {}
    });
}

/// Inline context-limit badge or active editor rendered before the visibility switch on a model row.
pub fn control<H: SettingsHost + PopupHost + 'static>(s: &H, p: &Pal, m: &Model) -> El {
    let (limit, custom) = s.model_context_limit(&m.key);
    if let Some(edit) = s.settings_pages().context_edit.as_ref().filter(|e| e.key == m.key.as_ref()) {
        let input = TextInput::new(&edit.field)
            .placeholder("如 1M / 200K")
            .label("自定义上下文上限")
            .spellcheck(false)
            .width(Some(112.0))
            .height(26.0)
            .on_edit_opt(|s: &mut H| s.settings_pages_mut().context_edit.as_mut().map(|e| &mut e.field))
            .on_submit(|s: &mut H, tx: &mut Tx| commit_edit(s, tx))
            .on_key(|s: &mut H, ev, tx| edit_key(s, ev, tx))
            .build(&kit(p))
            .key(format!("settings-model-ctx-input-{}", m.key));
        let ok = opencode_ui::widgets::button("保存", ButtonVariant::Submit)
            .on_press(|s: &mut H, tx: &mut Tx| commit_edit(s, tx))
            .build(&kit(p))
            .key(format!("settings-model-ctx-save-{}", m.key));
        let cancel = opencode_ui::widgets::button("取消", ButtonVariant::Ghost)
            .on_press(|s: &mut H, tx: &mut Tx| cancel_edit(s, tx))
            .build(&kit(p))
            .key(format!("settings-model-ctx-cancel-{}", m.key));
        return row()
            .key(format!("settings-model-ctx-edit-{}", m.key))
            .gap(6.0)
            .center_y()
            .on_press(|_: &mut H| {})
            .child(input)
            .child(ok)
            .child(cancel);
    }

    let anchor = menu_anchor(&m.key);
    let menu_open = s.popup().open_at(&anchor);
    let key = m.key.to_string();
    let label = format_limit(limit);
    let ink = if custom { p.accent } else { p.muted };
    let mut chip = row()
        .key(anchor.clone())
        .role("button")
        .label(format!("设置 {} 上下文上限", m.name))
        .help("点击自定义此模型的上下文窗口大小")
        .help_above()
        .h(24.0)
        .px(8.0)
        .gap(4.0)
        .center_y()
        .radius(6.0)
        .focus_inset(p)
        .fill(if menu_open { p.layer3 } else { p.layer1 })
        .hover(p.hover)
        .press(p.pressed)
        .menu_button(anchor, move |s: &mut H, tx: &mut Tx| open_menu(s, key.clone(), limit, custom, tx))
        .child(text(label).font(PILL_FONT.features("\"tnum\"")).color(ink))
        .child(icon(&ic::CHEVRON_DOWN, 12.0).color(p.icon_muted));
    if custom {
        chip = chip.border(1.0, p.accent.alpha(0.35)).border_layout();
    }
    chip
}
