//! Multi-model orchestration role assignment card on Settings › Models, plus its explicit
//! load/save state machine and RPC response parser.
//!
//! Displays each orchestration role (`orchestrate` lead + specialist subagents) with a drawn popup
//! picker backed by connected chat models and an automatic default option.

use opencode_kit::model::Model;
use opencode_ui::focus::FocusExt;
use opencode_ui::palette::Pal;
use opencode_ui::popup::{self, Item, Menu, MenuButton as _, PopupHost};
use rune::{Align, Color, El, TextStyle, Tx, col, icon, row, text};
use rune_theme_opencode::icons as ic;
use serde_json::Value;

use super::NAME;
use super::models::group_models;
use crate::host::{OrchestrateRole, SettingsHost};

/// Explicit state machine for loading and updating multi-model orchestration role configuration.
#[derive(Clone, Debug, Default)]
pub enum OrchestrateState {
    #[default]
    Idle,
    Loading { server: String },
    Ready { server: String, roles: Vec<OrchestrateRole> },
    Refreshing { server: String, roles: Vec<OrchestrateRole> },
    Saving { server: String, roles: Vec<OrchestrateRole> },
    Unavailable { server: String },
}

impl OrchestrateState {
    pub fn server(&self) -> Option<&str> {
        match self {
            Self::Idle => None,
            Self::Loading { server }
            | Self::Ready { server, .. }
            | Self::Refreshing { server, .. }
            | Self::Saving { server, .. }
            | Self::Unavailable { server } => Some(server.as_str()),
        }
    }

    pub fn roles(&self) -> &[OrchestrateRole] {
        match self {
            Self::Ready { roles, .. } | Self::Refreshing { roles, .. } | Self::Saving { roles, .. } => roles,
            Self::Idle | Self::Loading { .. } | Self::Unavailable { .. } => &[],
        }
    }
}

pub enum OrchestrateEvent {
    EnsureLoaded { server: String },
    Refresh { server: String },
    ConfigLoaded { server: String, roles: Vec<OrchestrateRole> },
    ConfigFailed { server: String },
    OptimisticSet { server: String, role: String, model_key: Option<String> },
    RoleSaved { server: String, roles: Vec<OrchestrateRole> },
    SaveFailed { server: String },
}

pub enum OrchestrateEffect {
    None,
    FetchConfig,
    SaveRole { role: String, model_key: Option<String> },
}

/// Pure state transition returning `(state_changed, effect)`.
pub fn step(state: &mut OrchestrateState, ev: OrchestrateEvent) -> (bool, OrchestrateEffect) {
    match ev {
        OrchestrateEvent::EnsureLoaded { server } => {
            if state.server() == Some(server.as_str()) {
                return (false, OrchestrateEffect::None);
            }
            *state = OrchestrateState::Loading { server };
            (true, OrchestrateEffect::FetchConfig)
        }
        OrchestrateEvent::Refresh { server } => match std::mem::take(state) {
            OrchestrateState::Loading { server: cur } if cur == server => {
                *state = OrchestrateState::Loading { server: cur };
                (false, OrchestrateEffect::None)
            }
            OrchestrateState::Refreshing { server: cur, roles } if cur == server => {
                *state = OrchestrateState::Refreshing { server: cur, roles };
                (false, OrchestrateEffect::None)
            }
            OrchestrateState::Saving { server: cur, roles } if cur == server => {
                *state = OrchestrateState::Saving { server: cur, roles };
                (false, OrchestrateEffect::None)
            }
            OrchestrateState::Ready { server: cur, roles } if cur == server => {
                *state = OrchestrateState::Refreshing { server: cur, roles };
                (true, OrchestrateEffect::FetchConfig)
            }
            _ => {
                *state = OrchestrateState::Loading { server };
                (true, OrchestrateEffect::FetchConfig)
            }
        },
        OrchestrateEvent::ConfigLoaded { server, roles } => match std::mem::take(state) {
            OrchestrateState::Loading { server: cur } | OrchestrateState::Refreshing { server: cur, .. } if cur == server => {
                *state = if roles.is_empty() {
                    OrchestrateState::Unavailable { server }
                } else {
                    OrchestrateState::Ready { server, roles }
                };
                (true, OrchestrateEffect::None)
            }
            other => {
                *state = other;
                (false, OrchestrateEffect::None)
            }
        },
        OrchestrateEvent::ConfigFailed { server } => match std::mem::take(state) {
            OrchestrateState::Loading { server: cur } if cur == server => {
                *state = OrchestrateState::Unavailable { server };
                (true, OrchestrateEffect::None)
            }
            OrchestrateState::Refreshing { server: cur, roles } if cur == server => {
                *state = OrchestrateState::Ready { server: cur, roles };
                (true, OrchestrateEffect::None)
            }
            other => {
                *state = other;
                (false, OrchestrateEffect::None)
            }
        },
        OrchestrateEvent::OptimisticSet { server, role, model_key } => {
            let mut roles = match std::mem::take(state) {
                OrchestrateState::Ready { server: cur, roles }
                | OrchestrateState::Refreshing { server: cur, roles }
                | OrchestrateState::Saving { server: cur, roles }
                    if cur == server =>
                {
                    roles
                }
                _ => Vec::new(),
            };
            if let Some(entry) = roles.iter_mut().find(|r| r.id == role) {
                match &model_key {
                    Some(k) => {
                        entry.model_key.clone_from(k);
                        entry.custom = true;
                    }
                    None => {
                        entry.model_key.clone_from(&entry.default_model_key);
                        entry.custom = false;
                    }
                }
            }
            *state = OrchestrateState::Saving { server, roles };
            (true, OrchestrateEffect::SaveRole { role, model_key })
        }
        OrchestrateEvent::RoleSaved { server, roles } => {
            if state.server() != Some(server.as_str()) {
                return (false, OrchestrateEffect::None);
            }
            *state = OrchestrateState::Ready { server, roles };
            (true, OrchestrateEffect::None)
        }
        OrchestrateEvent::SaveFailed { server } => match std::mem::take(state) {
            OrchestrateState::Saving { server: cur, roles } if cur == server => {
                *state = OrchestrateState::Refreshing { server: cur, roles };
                (true, OrchestrateEffect::FetchConfig)
            }
            other => {
                *state = other;
                (false, OrchestrateEffect::None)
            }
        },
    }
}

/// Parses `{ "output": { "roles": [...] } }` from `rune.weilai-chat` orchestration RPC replies.
pub fn parse_roles(v: &Value) -> Option<Vec<OrchestrateRole>> {
    let arr = v.get("output")?.get("roles")?.as_array()?;
    let mut roles = Vec::with_capacity(arr.len());
    for item in arr {
        let id = item.get("id").and_then(Value::as_str).unwrap_or_default();
        if id.is_empty() {
            continue;
        }
        roles.push(OrchestrateRole {
            id: id.to_owned(),
            label: item.get("label").and_then(Value::as_str).unwrap_or(id).to_owned(),
            description: item.get("description").and_then(Value::as_str).unwrap_or_default().to_owned(),
            model_key: item.get("modelKey").and_then(Value::as_str).unwrap_or_default().to_owned(),
            default_model_key: item.get("defaultModelKey").and_then(Value::as_str).unwrap_or_default().to_owned(),
            custom: item.get("custom").and_then(Value::as_bool).unwrap_or(false),
        });
    }
    Some(roles)
}

const CTRL: TextStyle = TextStyle::new(13.0, 440.0).lh(16.0);
const AUTO_OPTION_ID: &str = "__auto__";

const NON_CHAT_MARKERS: [&str; 22] = [
    "image",
    "dall-e",
    "dalle",
    "imagen",
    "flux",
    "midjourney",
    "ideogram",
    "recraft",
    "seedream",
    "nano-banana",
    "whisper",
    "tts",
    "audio",
    "video",
    "sora",
    "veo-",
    "kling",
    "embed",
    "moderation",
    "realtime",
    "rerank",
    "auto-review",
];

fn has_non_chat_marker(s: &str) -> bool {
    if s.contains("生图") || s.contains("画图") || s.contains("绘图") {
        return true;
    }
    let bytes = s.as_bytes();
    for marker in NON_CHAT_MARKERS {
        let needle = marker.as_bytes();
        if bytes.len() < needle.len() {
            continue;
        }
        for start in 0..=(bytes.len() - needle.len()) {
            let boundary = start == 0 || matches!(bytes[start - 1], b'-' | b'_' | b'/' | b'.' | b' ' | b':');
            if boundary && bytes[start..start + needle.len()].eq_ignore_ascii_case(needle) {
                return true;
            }
        }
    }
    false
}

fn is_chat_model(m: &Model) -> bool {
    !m.is_speed() && !has_non_chat_marker(m.group.as_str()) && !has_non_chat_marker(m.id()) && !has_non_chat_marker(&m.name)
}

fn find_model<'a>(models: &'a [Model], key: &str) -> Option<&'a Model> {
    if key.is_empty() {
        return None;
    }
    models.iter().find(|m| m.key.as_ref() == key)
}

fn fallback_model_name(key: &str) -> &str {
    key.split_once(':').map_or(key, |(_, id)| id)
}

fn build_menu(s: &dyn SettingsHost, role: &OrchestrateRole) -> Menu {
    let models = s.models();
    let default_note = if role.default_model_key.is_empty() {
        None
    } else if let Some(m) = find_model(models, &role.default_model_key) {
        Some(m.name.to_string())
    } else {
        Some(fallback_model_name(&role.default_model_key).to_owned())
    };
    let mut auto_item = Item::new(AUTO_OPTION_ID, "自动选择（默认）").checked(!role.custom);
    if let Some(note) = default_note {
        auto_item = auto_item.note(note);
    }

    let mut menu = Menu::new(format!("为「{}」选择模型", role.label))
        .align(Align::End)
        .gap(4.0)
        .rows_before_scroll(14.0)
        .item(auto_item);

    let groups = group_models(models, "");
    let mut added_separator = false;
    for (provider, items) in groups {
        let chat_items: Vec<&Model> = items.into_iter().filter(|m| is_chat_model(m)).collect();
        if chat_items.is_empty() {
            continue;
        }
        if !added_separator {
            menu = menu.separator();
            added_separator = true;
        }
        let group_label = chat_items
            .first()
            .map_or_else(|| provider.clone(), |m| m.group.to_string());
        menu = menu.group(group_label);
        for m in chat_items {
            let checked = role.custom && role.model_key == m.key.as_ref();
            menu = menu.item(Item::new(m.key.to_string(), m.name.to_string()).checked(checked));
        }
    }
    menu
}

fn role_row<H: SettingsHost + PopupHost + 'static>(s: &H, p: &Pal, role: &OrchestrateRole) -> El {
    let models = s.models();
    let effective_key = if !role.model_key.is_empty() {
        role.model_key.as_str()
    } else {
        role.default_model_key.as_str()
    };
    let selected = find_model(models, effective_key);
    let anchor = format!("settings-orchestrate-role-{}", role.id);
    let menu_open = s.popup().open_at(&anchor);

    let model_ink = if role.custom { p.text } else { p.muted };
    let mut trigger_label = row().center_y().gap(4.0).shrink().min_w(0.0);
    let a11y_value = if let Some(m) = selected {
        if !m.group.is_empty() {
            trigger_label = trigger_label
                .child(text(m.group.to_string()).font(CTRL).color(p.faint).truncate())
                .child(text("/").font(CTRL).color(p.faint));
        }
        trigger_label = trigger_label.child(text(m.name.to_string()).font(CTRL).color(model_ink).truncate());
        if !role.custom {
            trigger_label = trigger_label.child(text("· 自动").font(CTRL).color(p.faint));
        }
        m.name.to_string()
    } else if !effective_key.is_empty() {
        let short = fallback_model_name(effective_key).to_owned();
        trigger_label = trigger_label.child(text(short.clone()).font(CTRL).color(model_ink).truncate());
        if !role.custom {
            trigger_label = trigger_label.child(text("· 自动").font(CTRL).color(p.faint));
        }
        short
    } else {
        trigger_label = trigger_label.child(text("自动选择").font(CTRL).color(p.muted));
        "自动选择".to_owned()
    };

    let anchor_open = anchor.clone();
    let role_for_menu = role.clone();
    let trigger = row()
        .key(anchor.clone())
        .role("button")
        .label(format!("{}: {a11y_value}", role.label))
        .expanded(menu_open)
        .h(28.0)
        .px(8.0)
        .gap(6.0)
        .center_y()
        .shrink()
        .min_w(0.0)
        .radius(6.0)
        .focus_default(p)
        .fill(if menu_open { p.pressed } else { Color::TRANSPARENT })
        .hover(if menu_open { p.pressed } else { p.layer2 })
        .press(p.pressed)
        .menu_button(anchor, move |s: &mut H, tx: &mut Tx| {
            let menu = build_menu(s, &role_for_menu);
            let role_id = role_for_menu.id.clone();
            popup::open_drawn(s, menu, anchor_open.clone(), tx, move |s: &mut H, picked, tx| {
                let Some(val) = picked else { return };
                let next = if val == AUTO_OPTION_ID { None } else { Some(val.to_owned()) };
                tx.instant();
                s.set_orchestrate_role(&role_id, next, tx);
            });
        })
        .child(trigger_label)
        .child(icon(&ic::CHEVRON_DOWN, 14.0).color(p.icon_muted));

    let mut control = row()
        .key(format!("settings-orchestrate-role-{}-control", role.id))
        .min_w(0.0)
        .shrink()
        .center_y()
        .child(trigger);
    if !crate::rows_wrap() {
        control = control.max_w(400.0);
    }

    crate::setting(
        p,
        &format!("orchestrate-role-{}", role.id),
        &role.label,
        &role.description,
        control,
    )
}

/// Renders the multi-model orchestration role configuration card on Settings › Models when the
/// connected server exposes orchestration roles.
pub fn section<H: SettingsHost + PopupHost + 'static>(s: &H, p: &Pal) -> Option<El> {
    let roles = s.orchestrate_roles();
    if roles.is_empty() {
        return None;
    }
    let rows: Vec<El> = roles.iter().map(|role| role_row(s, p, role)).collect();
    let header = col()
        .key("settings-models-orchestrate-header")
        .w_full()
        .gap(4.0)
        .child(text("多模型协同").font(NAME).color(p.text))
        .child(crate::about(p, "配置主控与各专家子代理使用的模型，留空则按已连接模型自动分配").wrap());
    Some(
        col()
            .key("settings-models-orchestrate")
            .w_full()
            .gap(12.0)
            .mb(12.0)
            .child(header)
            .child(crate::list(p, "settings-models-orchestrate-list", rows)),
    )
}
