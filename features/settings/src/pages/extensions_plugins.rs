//! WeiLai plugin manager UI and explicit RPC sync state machine for Settings › Extensions › Plugins
//! (`POST /api/rpc/rune.weilai-plugins/{listPlugins,togglePlugin,installPlugin,deletePlugin}`).

use opencode_ui::focus::FocusExt;
use opencode_ui::palette::{Pal, kit};
use opencode_ui::widgets::{self, badge};
use rune::{El, TextEdit, TextStyle, Tx, col, icon, row, rule, spacer, text};
use rune_kit::{ButtonVariant, ControlSize, Switch, TextInput};
use rune_theme_opencode::icons as ic;
use serde_json::Value;

use super::{BODY, NAME, catalog_with};
use crate::host::{InstallPluginReq, ManagedPluginItem, SettingsHost, WeiLaiPluginsView};

const SUB_TEXT: TextStyle = TextStyle::new(12.0, 440.0).lh(16.0);
const CHIP_TEXT: TextStyle = TextStyle::new(12.0, 480.0).lh(16.0);
const LABEL_TEXT: TextStyle = TextStyle::new(12.0, 530.0).lh(16.0);

/// Explicit state machine for WeiLai plugin manager RPC synchronization.
#[derive(Clone, Debug, Default)]
pub enum PluginsSyncState {
    #[default]
    Idle,
    Loading {
        server: String,
    },
    Ready {
        server: String,
        plugins: Vec<ManagedPluginItem>,
        global_dir: String,
        project_dir: Option<String>,
        restart_required: bool,
        error: Option<String>,
    },
    Refreshing {
        server: String,
        plugins: Vec<ManagedPluginItem>,
        global_dir: String,
        project_dir: Option<String>,
        restart_required: bool,
    },
    Mutating {
        server: String,
        plugins: Vec<ManagedPluginItem>,
        global_dir: String,
        project_dir: Option<String>,
        restart_required: bool,
        busy_id: String,
    },
}

impl PluginsSyncState {
    pub fn server(&self) -> Option<&str> {
        match self {
            Self::Idle => None,
            Self::Loading { server }
            | Self::Ready { server, .. }
            | Self::Refreshing { server, .. }
            | Self::Mutating { server, .. } => Some(server.as_str()),
        }
    }

    pub fn to_view(&self) -> WeiLaiPluginsView {
        match self {
            Self::Idle => WeiLaiPluginsView::default(),
            Self::Loading { .. } => WeiLaiPluginsView { loading: true, ..WeiLaiPluginsView::default() },
            Self::Ready { plugins, global_dir, project_dir, restart_required, error, .. } => WeiLaiPluginsView {
                plugins: plugins.clone(),
                loading: false,
                busy_id: None,
                restart_required: *restart_required,
                global_dir: global_dir.clone(),
                project_dir: project_dir.clone(),
                error: error.clone(),
            },
            Self::Refreshing { plugins, global_dir, project_dir, restart_required, .. } => WeiLaiPluginsView {
                plugins: plugins.clone(),
                loading: true,
                busy_id: None,
                restart_required: *restart_required,
                global_dir: global_dir.clone(),
                project_dir: project_dir.clone(),
                error: None,
            },
            Self::Mutating { plugins, global_dir, project_dir, restart_required, busy_id, .. } => WeiLaiPluginsView {
                plugins: plugins.clone(),
                loading: false,
                busy_id: Some(busy_id.clone()),
                restart_required: *restart_required,
                global_dir: global_dir.clone(),
                project_dir: project_dir.clone(),
                error: None,
            },
        }
    }
}

pub enum PluginsEvent {
    EnsureLoaded { server: String, directory: Option<String> },
    Refresh { server: String, directory: Option<String> },
    ListLoaded {
        server: String,
        plugins: Vec<ManagedPluginItem>,
        global_dir: String,
        project_dir: Option<String>,
    },
    ListFailed { server: String, message: String },
    Toggle { server: String, id: String, enabled: bool, directory: Option<String> },
    Install { server: String, req: InstallPluginReq },
    Delete { server: String, id: String, directory: Option<String> },
    MutationFinished {
        server: String,
        result: Result<(Vec<ManagedPluginItem>, bool), String>,
    },
}

pub enum PluginsEffect {
    None,
    FetchList { directory: Option<String> },
    RunToggle { id: String, enabled: bool, directory: Option<String> },
    RunInstall { req: InstallPluginReq },
    RunDelete { id: String, directory: Option<String> },
}

fn take_cached(state: &mut PluginsSyncState, server: &str) -> (Vec<ManagedPluginItem>, String, Option<String>, bool) {
    match std::mem::take(state) {
        PluginsSyncState::Ready { server: cur, plugins, global_dir, project_dir, restart_required, .. }
        | PluginsSyncState::Refreshing { server: cur, plugins, global_dir, project_dir, restart_required }
        | PluginsSyncState::Mutating { server: cur, plugins, global_dir, project_dir, restart_required, .. }
            if cur == server =>
        {
            (plugins, global_dir, project_dir, restart_required)
        }
        _ => (Vec::new(), String::new(), None, false),
    }
}

pub fn step_sync(state: &mut PluginsSyncState, ev: PluginsEvent) -> (bool, PluginsEffect) {
    match ev {
        PluginsEvent::EnsureLoaded { server, directory } => {
            if state.server() == Some(server.as_str()) {
                return (false, PluginsEffect::None);
            }
            *state = PluginsSyncState::Loading { server };
            (true, PluginsEffect::FetchList { directory })
        }
        PluginsEvent::Refresh { server, directory } => match std::mem::take(state) {
            PluginsSyncState::Loading { server: cur } if cur == server => {
                *state = PluginsSyncState::Loading { server: cur };
                (false, PluginsEffect::None)
            }
            PluginsSyncState::Refreshing { server: cur, plugins, global_dir, project_dir, restart_required }
                if cur == server =>
            {
                *state = PluginsSyncState::Refreshing { server: cur, plugins, global_dir, project_dir, restart_required };
                (false, PluginsEffect::None)
            }
            PluginsSyncState::Mutating { server: cur, plugins, global_dir, project_dir, restart_required, busy_id }
                if cur == server =>
            {
                *state = PluginsSyncState::Mutating { server: cur, plugins, global_dir, project_dir, restart_required, busy_id };
                (false, PluginsEffect::None)
            }
            PluginsSyncState::Ready { server: cur, plugins, global_dir, project_dir, restart_required, .. }
                if cur == server =>
            {
                *state = PluginsSyncState::Refreshing { server: cur, plugins, global_dir, project_dir, restart_required };
                (true, PluginsEffect::FetchList { directory })
            }
            _ => {
                *state = PluginsSyncState::Loading { server };
                (true, PluginsEffect::FetchList { directory })
            }
        },
        PluginsEvent::ListLoaded { server, plugins, global_dir, project_dir } => {
            if state.server() != Some(server.as_str()) {
                return (false, PluginsEffect::None);
            }
            let restart_required = match state {
                PluginsSyncState::Ready { restart_required, .. }
                | PluginsSyncState::Refreshing { restart_required, .. }
                | PluginsSyncState::Mutating { restart_required, .. } => *restart_required,
                _ => false,
            };
            *state = PluginsSyncState::Ready { server, plugins, global_dir, project_dir, restart_required, error: None };
            (true, PluginsEffect::None)
        }
        PluginsEvent::ListFailed { server, message } => {
            if state.server() != Some(server.as_str()) {
                return (false, PluginsEffect::None);
            }
            let (plugins, global_dir, project_dir, restart_required) = take_cached(state, &server);
            *state = PluginsSyncState::Ready {
                server,
                plugins,
                global_dir,
                project_dir,
                restart_required,
                error: Some(message),
            };
            (true, PluginsEffect::None)
        }
        PluginsEvent::Toggle { server, id, enabled, directory } => {
            let (plugins, global_dir, project_dir, restart_required) = take_cached(state, &server);
            *state = PluginsSyncState::Mutating {
                server,
                plugins,
                global_dir,
                project_dir,
                restart_required,
                busy_id: id.clone(),
            };
            (true, PluginsEffect::RunToggle { id, enabled, directory })
        }
        PluginsEvent::Install { server, req } => {
            let (plugins, global_dir, project_dir, restart_required) = take_cached(state, &server);
            *state = PluginsSyncState::Mutating {
                server,
                plugins,
                global_dir,
                project_dir,
                restart_required,
                busy_id: "__install__".to_owned(),
            };
            (true, PluginsEffect::RunInstall { req })
        }
        PluginsEvent::Delete { server, id, directory } => {
            let (plugins, global_dir, project_dir, restart_required) = take_cached(state, &server);
            *state = PluginsSyncState::Mutating {
                server,
                plugins,
                global_dir,
                project_dir,
                restart_required,
                busy_id: id.clone(),
            };
            (true, PluginsEffect::RunDelete { id, directory })
        }
        PluginsEvent::MutationFinished { server, result } => {
            if state.server() != Some(server.as_str()) {
                return (false, PluginsEffect::None);
            }
            let (prev_plugins, global_dir, project_dir, prev_restart) = take_cached(state, &server);
            match result {
                Ok((plugins, restart)) => {
                    *state = PluginsSyncState::Ready {
                        server,
                        plugins,
                        global_dir,
                        project_dir,
                        restart_required: prev_restart || restart,
                        error: None,
                    };
                }
                Err(msg) => {
                    *state = PluginsSyncState::Ready {
                        server,
                        plugins: prev_plugins,
                        global_dir,
                        project_dir,
                        restart_required: prev_restart,
                        error: Some(msg),
                    };
                }
            }
            (true, PluginsEffect::None)
        }
    }
}

pub fn parse_plugin(v: &Value) -> Option<ManagedPluginItem> {
    let id = v.get("id")?.as_str()?.trim();
    if id.is_empty() {
        return None;
    }
    Some(ManagedPluginItem {
        id: id.to_owned(),
        filename: v.get("filename").and_then(Value::as_str).unwrap_or(id).to_owned(),
        name: v.get("name").and_then(Value::as_str).unwrap_or(id).to_owned(),
        description: v.get("description").and_then(Value::as_str).unwrap_or_default().to_owned(),
        scope: v.get("scope").and_then(Value::as_str).unwrap_or("global").to_owned(),
        builtin: v.get("builtin").and_then(Value::as_bool).unwrap_or(false),
        core: v.get("core").and_then(Value::as_bool).unwrap_or(false),
        enabled: v.get("enabled").and_then(Value::as_bool).unwrap_or(true),
        path: v.get("path").and_then(Value::as_str).unwrap_or_default().to_owned(),
        size_bytes: v.get("sizeBytes").and_then(Value::as_u64).unwrap_or(0),
        updated_at: v.get("updatedAt").and_then(Value::as_i64).unwrap_or(0),
    })
}

pub fn parse_list_reply(v: &Value) -> Option<(Vec<ManagedPluginItem>, String, Option<String>)> {
    let out = v.get("output")?;
    let plugins = out.get("plugins")?.as_array()?.iter().filter_map(parse_plugin).collect();
    let global_dir = out.get("globalDir").and_then(Value::as_str).unwrap_or_default().to_owned();
    let project_dir = out.get("projectDir").and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_owned);
    Some((plugins, global_dir, project_dir))
}

pub fn parse_mutation_reply(v: &Value) -> Result<(Vec<ManagedPluginItem>, bool), String> {
    let out = v.get("output").ok_or_else(|| "服务端未返回插件操作结果".to_owned())?;
    let ok = out.get("ok").and_then(Value::as_bool).unwrap_or(false);
    if !ok {
        return Err(out.get("error").and_then(Value::as_str).unwrap_or("插件操作失败").to_owned());
    }
    let plugins = out
        .get("plugins")
        .and_then(Value::as_array)
        .map(|arr| arr.iter().filter_map(parse_plugin).collect())
        .unwrap_or_default();
    let restart = out.get("restartRequired").and_then(Value::as_bool).unwrap_or(true);
    Ok((plugins, restart))
}

// ── Inline installer form state & UI ─────────────────────────────────────────────────────────────

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum InstallMode {
    #[default]
    Template,
    File,
    Code,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum InstallScope {
    #[default]
    Global,
    Project,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PluginTemplate {
    #[default]
    Tool,
    Hook,
    Rpc,
}

impl PluginTemplate {
    const fn wire(self) -> &'static str {
        match self {
            Self::Tool => "tool",
            Self::Hook => "hook",
            Self::Rpc => "rpc",
        }
    }
}

#[derive(Default)]
pub struct InstallerState {
    pub open: bool,
    pub mode: InstallMode,
    pub scope: InstallScope,
    pub template: PluginTemplate,
    pub name: TextEdit,
    pub source_path: TextEdit,
    pub code: TextEdit,
    pub error: Option<String>,
}

impl InstallerState {
    pub fn blur(&mut self) {
        self.name.focused = false;
        self.source_path.focused = false;
        self.code.focused = false;
    }

    pub fn reset(&mut self) {
        self.open = false;
        self.name = TextEdit::new("");
        self.source_path = TextEdit::new("");
        self.code = TextEdit::new("");
        self.error = None;
    }
}

fn pill_btn<H: SettingsHost + 'static>(
    p: &Pal,
    key: &str,
    label: &str,
    selected: bool,
    disabled: bool,
    press: impl Fn(&mut H, &mut Tx) + 'static,
) -> El {
    let mut b = row()
        .key(key.to_owned())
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
        .child(text(label.to_owned()).font(CHIP_TEXT).color(if selected { p.text } else { p.muted }));
    if disabled {
        b.disabled(true).opacity(0.45)
    } else {
        if !selected {
            b = b.hover(p.hover).press(p.pressed);
        }
        b.on_press(press)
    }
}

fn submit_install<H: SettingsHost + 'static>(s: &mut H, tx: &mut Tx) {
    let dir = s.settings_pages().extensions.active_dir.clone();
    let req = {
        let inst = &mut s.settings_pages_mut().extensions.installer;
        let name = inst.name.text.trim().to_owned();
        if name.is_empty() {
            inst.error = Some("请填写插件文件名（如 my-helper.ts）".into());
            tx.instant();
            return;
        }
        let scope = match inst.scope {
            InstallScope::Global => "global".to_owned(),
            InstallScope::Project => "project".to_owned(),
        };
        let (code, source_path, template) = match inst.mode {
            InstallMode::Template => (None, None, Some(inst.template.wire().to_owned())),
            InstallMode::File => {
                let path = inst.source_path.text.trim().to_owned();
                if path.is_empty() {
                    inst.error = Some("请填写要导入的本地插件文件路径".into());
                    tx.instant();
                    return;
                }
                (None, Some(path), None)
            }
            InstallMode::Code => {
                let src = inst.code.text.trim().to_owned();
                if src.is_empty() {
                    inst.error = Some("请粘贴插件 TypeScript/JavaScript 代码".into());
                    tx.instant();
                    return;
                }
                (Some(src), None, None)
            }
        };
        inst.reset();
        InstallPluginReq { name, scope, directory: dir, code, source_path, template }
    };
    tx.instant();
    s.install_weilai_plugin(req, tx);
}

fn installer_card<H: SettingsHost + 'static>(s: &H, p: &Pal, has_project: bool, busy: bool) -> El {
    let inst = &s.settings_pages().extensions.installer;
    let k = &kit(p);

    let mode_row = row()
        .key("weilai-plugin-install-modes")
        .w_full()
        .gap(6.0)
        .flex_wrap()
        .child(pill_btn::<H>(p, "wp-mode-template", "从模板新建", inst.mode == InstallMode::Template, busy, |s, tx| {
            let st = &mut s.settings_pages_mut().extensions.installer;
            st.mode = InstallMode::Template;
            st.error = None;
            tx.instant();
        }))
        .child(pill_btn::<H>(p, "wp-mode-file", "本地文件导入", inst.mode == InstallMode::File, busy, |s, tx| {
            let st = &mut s.settings_pages_mut().extensions.installer;
            st.mode = InstallMode::File;
            st.error = None;
            tx.instant();
        }))
        .child(pill_btn::<H>(p, "wp-mode-code", "粘贴代码", inst.mode == InstallMode::Code, busy, |s, tx| {
            let st = &mut s.settings_pages_mut().extensions.installer;
            st.mode = InstallMode::Code;
            st.error = None;
            tx.instant();
        }));

    let name_input = TextInput::new(&inst.name)
        .placeholder("例如 my-helper.ts")
        .label("插件名称")
        .spellcheck(false)
        .disabled(busy)
        .width(None)
        .height(30.0)
        .on_edit(|s: &mut H| &mut s.settings_pages_mut().extensions.installer.name)
        .on_submit(|s: &mut H, tx: &mut Tx| submit_install(s, tx))
        .build(k)
        .key("wp-install-name");

    let scope_row = row()
        .key("wp-install-scope")
        .gap(6.0)
        .center_y()
        .child(pill_btn::<H>(p, "wp-scope-global", "全局", inst.scope == InstallScope::Global, busy, |s, tx| {
            s.settings_pages_mut().extensions.installer.scope = InstallScope::Global;
            tx.instant();
        }))
        .child(pill_btn::<H>(p, "wp-scope-project", "当前项目", inst.scope == InstallScope::Project, busy || !has_project, |s, tx| {
            s.settings_pages_mut().extensions.installer.scope = InstallScope::Project;
            tx.instant();
        }));

    let name_and_scope = row()
        .w_full()
        .gap(12.0)
        .center_y()
        .child(col().grow(1.0).shrink().min_w(0.0).gap(4.0).child(text("插件名称").font(LABEL_TEXT).color(p.text)).child(name_input))
        .child(col().gap(4.0).child(text("安装范围").font(LABEL_TEXT).color(p.text)).child(scope_row));

    let mode_detail = match inst.mode {
        InstallMode::Template => col()
            .w_full()
            .gap(6.0)
            .child(text("选择模板").font(LABEL_TEXT).color(p.text))
            .child(
                row()
                    .w_full()
                    .gap(6.0)
                    .flex_wrap()
                    .child(pill_btn::<H>(p, "wp-tpl-tool", "工具插件 (tool)", inst.template == PluginTemplate::Tool, busy, |s, tx| {
                        s.settings_pages_mut().extensions.installer.template = PluginTemplate::Tool;
                        tx.instant();
                    }))
                    .child(pill_btn::<H>(p, "wp-tpl-hook", "钩子插件 (hook)", inst.template == PluginTemplate::Hook, busy, |s, tx| {
                        s.settings_pages_mut().extensions.installer.template = PluginTemplate::Hook;
                        tx.instant();
                    }))
                    .child(pill_btn::<H>(p, "wp-tpl-rpc", "RPC 插件 (rpc)", inst.template == PluginTemplate::Rpc, busy, |s, tx| {
                        s.settings_pages_mut().extensions.installer.template = PluginTemplate::Rpc;
                        tx.instant();
                    })),
            ),
        InstallMode::File => col()
            .w_full()
            .gap(4.0)
            .child(text("本地文件路径").font(LABEL_TEXT).color(p.text))
            .child(
                TextInput::new(&inst.source_path)
                    .placeholder("/path/to/my-plugin.ts")
                    .label("本地文件路径")
                    .spellcheck(false)
                    .disabled(busy)
                    .width(None)
                    .height(30.0)
                    .on_edit(|s: &mut H| &mut s.settings_pages_mut().extensions.installer.source_path)
                    .on_submit(|s: &mut H, tx: &mut Tx| submit_install(s, tx))
                    .build(k)
                    .key("wp-install-file"),
            ),
        InstallMode::Code => col()
            .w_full()
            .gap(4.0)
            .child(text("插件源码").font(LABEL_TEXT).color(p.text))
            .child(
                TextInput::new(&inst.code)
                    .placeholder("export default async (ctx) => ({ ... })")
                    .label("插件源码")
                    .spellcheck(false)
                    .disabled(busy)
                    .width(None)
                    .height(34.0)
                    .on_edit(|s: &mut H| &mut s.settings_pages_mut().extensions.installer.code)
                    .build(k)
                    .key("wp-install-code"),
            ),
    };

    let actions = row()
        .w_full()
        .gap(8.0)
        .center_y()
        .child(spacer())
        .child(
            widgets::button("取消", ButtonVariant::Ghost)
                .control_size(ControlSize::Regular)
                .disabled(busy)
                .on_press(|s: &mut H, tx: &mut Tx| {
                    s.settings_pages_mut().extensions.installer.reset();
                    tx.instant();
                })
                .build(k)
                .key("wp-install-cancel"),
        )
        .child(
            widgets::button(if busy { "正在安装…" } else { "创建并安装" }, ButtonVariant::Submit)
                .control_size(ControlSize::Regular)
                .disabled(busy)
                .on_press(|s: &mut H, tx: &mut Tx| submit_install(s, tx))
                .build(k)
                .key("wp-install-submit")
                .busy(busy),
        );

    let mut card = col()
        .key("weilai-plugin-installer-card")
        .w_full()
        .padding(16.0)
        .gap(12.0)
        .radius(8.0)
        .fill(p.layer1)
        .box_shadow(Pal::ring_in(p.border_muted))
        .child(mode_row)
        .child(name_and_scope)
        .child(mode_detail);
    if let Some(err) = &inst.error {
        card = card.child(text(err.clone()).role("alert").font(SUB_TEXT).color(p.danger).wrap());
    }
    card.child(actions)
}

fn plugin_row<H: SettingsHost + 'static>(p: &Pal, item: &ManagedPluginItem, busy_id: Option<&str>, last: bool) -> El {
    let k = &kit(p);
    let busy = busy_id == Some(item.id.as_str()) || busy_id == Some("__install__");
    let scope_label = if item.scope == "project" { "项目" } else { "全局" };

    let mut title_line = row()
        .w_full()
        .gap(6.0)
        .center_y()
        .child(text(item.name.clone()).font(NAME).color(p.text).shrink().truncate())
        .child(badge(p, scope_label));
    if item.builtin {
        title_line = title_line.child(badge(p, "内置"));
    }
    if item.core {
        title_line = title_line.child(badge(p, "核心"));
    }

    let desc_text = if item.description.is_empty() {
        item.filename.clone()
    } else {
        item.description.clone()
    };

    let info = col()
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .gap(3.0)
        .child(title_line)
        .child(text(desc_text).font(SUB_TEXT).color(p.muted).truncate());

    let id_toggle = item.id.clone();
    let next_enabled = !item.enabled;
    let switch = Switch::new(item.enabled)
        .web()
        .disabled(item.core || busy)
        .label(item.name.clone())
        .hide_label()
        .on_toggle_tx(move |s: &mut H, tx: &mut Tx| s.toggle_weilai_plugin(&id_toggle, next_enabled, tx))
        .build(k);

    let mut trailing = row().gap(8.0).center_y();
    if !item.builtin && !item.core {
        let id_del = item.id.clone();
        trailing = trailing.child(
            widgets::button("删除", ButtonVariant::GhostMuted)
                .control_size(ControlSize::Regular)
                .disabled(busy)
                .on_press(move |s: &mut H, tx: &mut Tx| s.delete_weilai_plugin(&id_del, tx))
                .build(k)
                .key(format!("wp-delete-{}", item.id)),
        );
    }
    trailing = trailing.child(switch);

    let r = row()
        .key(format!("weilai-plugin-row-{}", item.id))
        .w_full()
        .py(14.0)
        .gap(12.0)
        .center_y()
        .child(icon(&ic::CUBE, 16.0).color(if item.enabled { p.accent } else { p.icon_muted }))
        .child(info)
        .child(trailing);
    if last { r } else { r.child(rule(0.5, p.border).pin(Some(0.0), None, Some(0.0), Some(0.0))) }
}

/// Renders the WeiLai plugin manager section inside Settings › Extensions › Plugins.
pub fn section<H: SettingsHost + 'static>(s: &H, p: &Pal) -> El {
    let view = s.weilai_plugins();
    let inst = &s.settings_pages().extensions.installer;
    let k = &kit(p);
    let busy_install = view.busy_id.as_deref() == Some("__install__");
    let has_project = view.project_dir.is_some() || s.settings_pages().extensions.active_dir.as_deref().is_some_and(|d| !d.is_empty());

    let dir_note = "管理本地与内置 WeiLai 插件";

    let header = row()
        .key("weilai-plugins-header")
        .w_full()
        .gap(10.0)
        .center_y()
        .child(
            col()
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .gap(2.0)
                .child(text("WeiLai 插件系统").font(NAME).color(p.text))
                .child(text(dir_note).font(SUB_TEXT).color(p.muted).truncate()),
        )
        .child(
            widgets::button("刷新", ButtonVariant::GhostMuted)
                .control_size(ControlSize::Regular)
                .disabled(view.loading)
                .on_press(|s: &mut H, tx: &mut Tx| {
                    s.refresh_weilai_plugins();
                    tx.instant();
                })
                .build(k)
                .key("weilai-plugins-refresh"),
        )
        .child(
            widgets::button(if inst.open { "收起表单" } else { "+ 安装 / 新建插件" }, ButtonVariant::Neutral)
                .control_size(ControlSize::Regular)
                .on_press(|s: &mut H, tx: &mut Tx| {
                    let st = &mut s.settings_pages_mut().extensions.installer;
                    st.open = !st.open;
                    st.error = None;
                    if st.open {
                        st.name.focused = true;
                    }
                    tx.instant();
                })
                .build(k)
                .key("weilai-plugins-toggle-installer"),
        );

    let mut out = col().key("weilai-plugins-section").w_full().gap(12.0).child(header);

    if view.restart_required {
        out = out.child(
            row()
                .key("weilai-plugins-restart-banner")
                .w_full()
                .px(12.0)
                .py(10.0)
                .gap(8.0)
                .center_y()
                .radius(8.0)
                .fill(p.warning.alpha(0.14))
                .border(0.5, p.warning.alpha(0.45))
                .child(icon(&ic::INFO, 15.0).color(p.warning))
                .child(text("插件配置已更新，重启 WeiLai 服务或重新打开应用后生效").font(SUB_TEXT).color(p.text).wrap()),
        );
    }

    if let Some(err) = &view.error {
        out = out.child(text(err.clone()).key("weilai-plugins-error").role("alert").font(SUB_TEXT).color(p.danger).wrap());
    }

    if inst.open {
        out = out.child(installer_card::<H>(s, p, has_project, busy_install));
    }

    if view.loading && view.plugins.is_empty() {
        out = out.child(text("正在加载插件列表…").font(BODY).color(p.muted));
    } else if view.plugins.is_empty() {
        out = out.child(
            row()
                .key("weilai-plugins-empty")
                .w_full()
                .padding(16.0)
                .radius(8.0)
                .fill(p.layer1)
                .box_shadow(Pal::ring_in(p.border_muted))
                .child(text("暂未发现本地插件，点击上方「+ 安装 / 新建插件」快速创建或导入。").font(SUB_TEXT).color(p.muted).wrap()),
        );
    } else {
        let total = view.plugins.len();
        let rows: Vec<El> = view
            .plugins
            .iter()
            .enumerate()
            .map(|(i, item)| plugin_row::<H>(p, item, view.busy_id.as_deref(), i + 1 == total))
            .collect();
        out = out.child(catalog_with(p, "weilai-plugins-list", rows, false));
    }

    out
}
