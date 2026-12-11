//! Native Custom OpenAI-compatible provider dialog.
//!
//! Lets users add, edit, refresh, and remove arbitrary OpenAI-compatible endpoints
//! (custom Base URL, API Key, and optional manual model IDs) backed by the bundled
//! `rune.custom-openai` server plugin.

use opencode_kernel::{Feature, KernelBuilder, OverlayRegistration, Slot};
use opencode_kit::client::Server;
use opencode_kit::integration::location_query;
use opencode_ui::dialog::{TITLE, dialog_close_button};
use opencode_ui::widgets::{BODY, DialogKind, DialogSize, Fit, badge, button, dialog_card, dialog_window, sized_modal};
use rune::{Cx, El, Key, KeyEvent, TextEdit, TextStyle, Tx, col, row, spacer, text};
use rune_kit::{ButtonVariant, TextInput};
use serde_json::{Value, json};

use crate::App;
use crate::jobs::Apply;
use crate::palette::{Pal, kit};
use crate::pickers::PickerHost as _;

pub const OVERLAY_ID: &str = "dialog.custom_provider";

const LABEL_STYLE: TextStyle = TextStyle::new(12.0, 530.0).lh(16.0);
const ITEM_TITLE: TextStyle = TextStyle::new(13.0, 530.0).lh(18.0);
const CAPTION_STYLE: TextStyle = TextStyle::new(11.5, 440.0).lh(15.0);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CustomProviderItem {
    pub id: String,
    pub name: String,
    pub base_url: String,
    pub has_key: bool,
    pub masked_key: String,
    pub manual_models: Vec<String>,
    pub model_count: usize,
    pub error: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Phase {
    #[default]
    Idle,
    Loading,
    Saving,
    Refreshing(String),
    Removing(String),
    Failed(String),
}

impl Phase {
    fn busy(&self) -> bool {
        matches!(self, Self::Loading | Self::Saving | Self::Refreshing(_) | Self::Removing(_))
    }
}

pub struct FormState {
    pub session: u32,
    pub providers: Vec<CustomProviderItem>,
    pub editing_id: Option<String>,
    pub name: TextEdit,
    pub base_url: TextEdit,
    pub api_key: TextEdit,
    pub models: TextEdit,
    pub phase: Phase,
    pub warning: Option<String>,
}

impl FormState {
    fn new(session: u32) -> Self {
        let mut name = TextEdit::new("");
        name.focused = true;
        Self {
            session,
            providers: Vec::new(),
            editing_id: None,
            name,
            base_url: TextEdit::new(""),
            api_key: TextEdit::new(""),
            models: TextEdit::new(""),
            phase: Phase::Loading,
            warning: None,
        }
    }

    fn reset_form(&mut self) {
        self.editing_id = None;
        self.name = TextEdit::new("");
        self.name.focused = true;
        self.base_url = TextEdit::new("");
        self.api_key = TextEdit::new("");
        self.models = TextEdit::new("");
        self.warning = None;
    }

    fn load_for_edit(&mut self, item: &CustomProviderItem) {
        self.editing_id = Some(item.id.clone());
        self.name = TextEdit::new(&item.name);
        self.name.focused = true;
        self.base_url = TextEdit::new(&item.base_url);
        self.api_key = TextEdit::new("");
        self.models = TextEdit::new(&item.manual_models.join(", "));
        self.warning = None;
        if matches!(self.phase, Phase::Failed(_)) {
            self.phase = Phase::Idle;
        }
    }
}

#[derive(Default)]
pub struct CustomProviderDialog {
    next_session: u32,
    open: Option<FormState>,
}

impl CustomProviderDialog {
    pub fn is_open(&self) -> bool {
        self.open.is_some()
    }

    fn form(&self) -> Option<&FormState> {
        self.open.as_ref()
    }

    fn form_mut(&mut self) -> Option<&mut FormState> {
        self.open.as_mut()
    }
}

pub(crate) static CUSTOM_PROVIDER: Slot<CustomProviderDialog> = Slot::new();

#[derive(Clone, Debug)]
pub struct MutationResult {
    providers: Vec<CustomProviderItem>,
    model_count: usize,
    warning: Option<String>,
}

pub enum Event {
    Open,
    Close,
    NewProvider,
    EditProvider(String),
    Submit,
    RefreshProvider(String),
    RemoveProvider(String),
    ListFinished { session: u32, result: Result<Vec<CustomProviderItem>, String> },
    SaveFinished { session: u32, name: String, result: Result<MutationResult, String> },
    RefreshFinished { session: u32, result: Result<MutationResult, String> },
    RemoveFinished { session: u32, removed_id: String, result: Result<Vec<CustomProviderItem>, String> },
}

enum Effect {
    Opened,
    Closed,
    LoadList { session: u32 },
    Save { session: u32, id: Option<String>, name: String, base_url: String, api_key: String, models: Vec<String> },
    Refresh { session: u32, id: String },
    Remove { session: u32, id: String },
    SyncCatalogs,
    ToastSuccess { title: String, description: String },
}

fn parse_models_input(raw: &str) -> Vec<String> {
    let mut out = Vec::new();
    for part in raw.split(['\n', ',', ';', '，', '；']) {
        let id = part.trim();
        if !id.is_empty() && !out.iter().any(|existing| existing == id) {
            out.push(id.to_owned());
        }
    }
    out
}

fn step(dialog: &mut CustomProviderDialog, event: Event) -> Vec<Effect> {
    match event {
        Event::Open => {
            if let Some(f) = dialog.form_mut() {
                if f.phase.busy() { return Vec::new(); }
                let session = f.session;
                f.phase = Phase::Loading;
                return vec![Effect::LoadList { session }];
            }
            dialog.next_session = dialog.next_session.wrapping_add(1).max(1);
            let session = dialog.next_session;
            dialog.open = Some(FormState::new(session));
            vec![Effect::Opened, Effect::LoadList { session }]
        }
        Event::Close => dialog.open.take().map(|_| Effect::Closed).into_iter().collect(),
        Event::NewProvider => {
            if let Some(f) = dialog.form_mut() && !f.phase.busy() {
                f.reset_form();
                f.phase = Phase::Idle;
            }
            Vec::new()
        }
        Event::EditProvider(id) => {
            if let Some(f) = dialog.form_mut() && !f.phase.busy()
                && let Some(item) = f.providers.iter().find(|p| p.id == id).cloned()
            {
                f.load_for_edit(&item);
            }
            Vec::new()
        }
        Event::Submit => {
            let Some(f) = dialog.form_mut() else { return Vec::new() };
            if f.phase.busy() {
                return Vec::new();
            }
            let name = f.name.text.trim().to_owned();
            let base_url = f.base_url.text.trim().to_owned();
            let api_key = f.api_key.text.trim().to_owned();
            let models = parse_models_input(&f.models.text);
            if name.is_empty() {
                f.phase = Phase::Failed("请输入供应商名称".into());
                return Vec::new();
            }
            if base_url.is_empty() {
                f.phase = Phase::Failed("请输入 OpenAI 兼容接口地址（Base URL）".into());
                return Vec::new();
            }
            if !(base_url.starts_with("http://") || base_url.starts_with("https://")) {
                f.phase = Phase::Failed("接口地址必须以 http:// 或 https:// 开头".into());
                return Vec::new();
            }
            let session = f.session;
            let id = f.editing_id.clone();
            f.phase = Phase::Saving;
            f.warning = None;
            vec![Effect::Save { session, id, name, base_url, api_key, models }]
        }
        Event::RefreshProvider(id) => {
            let Some(f) = dialog.form_mut() else { return Vec::new() };
            if f.phase.busy() { return Vec::new(); }
            let session = f.session;
            f.phase = Phase::Refreshing(id.clone());
            f.warning = None;
            vec![Effect::Refresh { session, id }]
        }
        Event::RemoveProvider(id) => {
            let Some(f) = dialog.form_mut() else { return Vec::new() };
            if f.phase.busy() { return Vec::new(); }
            let session = f.session;
            f.phase = Phase::Removing(id.clone());
            f.warning = None;
            vec![Effect::Remove { session, id }]
        }
        Event::ListFinished { session, result } => {
            let Some(f) = dialog.form_mut() else { return Vec::new() };
            if f.session != session { return Vec::new(); }
            match result {
                Ok(providers) => { f.providers = providers; f.phase = Phase::Idle; }
                Err(msg) => f.phase = Phase::Failed(msg),
            }
            Vec::new()
        }
        Event::SaveFinished { session, name, result } => {
            let Some(f) = dialog.form_mut() else { return Vec::new() };
            if f.session != session { return Vec::new(); }
            match result {
                Ok(ok) => {
                    f.providers = ok.providers;
                    f.reset_form();
                    f.warning = ok.warning.clone();
                    f.phase = Phase::Idle;
                    let desc = ok.warning.unwrap_or_else(|| format!("已加载 {} 个模型，可在模型选择器中直接使用", ok.model_count));
                    vec![Effect::SyncCatalogs, Effect::ToastSuccess { title: format!("已保存 {name}"), description: desc }]
                }
                Err(msg) => { f.phase = Phase::Failed(msg); Vec::new() }
            }
        }
        Event::RefreshFinished { session, result } => {
            let Some(f) = dialog.form_mut() else { return Vec::new() };
            if f.session != session { return Vec::new(); }
            match result {
                Ok(ok) => {
                    f.providers = ok.providers;
                    f.warning = ok.warning;
                    f.phase = Phase::Idle;
                    vec![Effect::SyncCatalogs, Effect::ToastSuccess { title: "模型列表已刷新".into(), description: format!("共发现 {} 个可用模型", ok.model_count) }]
                }
                Err(msg) => { f.phase = Phase::Failed(msg); Vec::new() }
            }
        }
        Event::RemoveFinished { session, removed_id, result } => {
            let Some(f) = dialog.form_mut() else { return Vec::new() };
            if f.session != session { return Vec::new(); }
            match result {
                Ok(providers) => {
                    f.providers = providers;
                    if f.editing_id.as_deref() == Some(removed_id.as_str()) { f.reset_form(); }
                    f.phase = Phase::Idle;
                    vec![Effect::SyncCatalogs, Effect::ToastSuccess { title: "已删除自定义供应商".into(), description: "模型目录已更新".into() }]
                }
                Err(msg) => { f.phase = Phase::Failed(msg); Vec::new() }
            }
        }
    }
}

fn active_dir(s: &App) -> Option<String> {
    let dir = match &*s.route {
        crate::Route::Session { id, .. } => s.session_untracked(id).map(|se| se.directory.as_str()).unwrap_or_default(),
        _ => s.draft_dir(),
    };
    (!dir.is_empty()).then(|| dir.to_owned())
}

fn is_rpc_unavailable(raw: &str) -> bool {
    let lower = raw.to_ascii_lowercase();
    lower.contains("rpc is unavailable") || (lower.contains("not found") && lower.contains("custom-openai"))
}

fn friendly_rpc_error(raw: &str) -> String {
    if is_rpc_unavailable(raw) {
        return "自定义 OpenAI 插件正在初始化或尚未加载，请点击「重新加载」重试（若持续出现请重启 WeiLai）。".into();
    }
    raw.to_owned()
}

fn parse_provider_items(arr: &[Value]) -> Vec<CustomProviderItem> {
    arr.iter()
        .filter_map(|v| {
            let id = v["id"].as_str()?.to_owned();
            let name = v["name"].as_str()?.to_owned();
            let base_url = v["baseURL"].as_str()?.to_owned();
            let has_key = v["hasKey"].as_bool().unwrap_or(false);
            let masked_key = v["maskedKey"].as_str().unwrap_or("").to_owned();
            let manual_models = v["manualModels"]
                .as_array()
                .map(|m| m.iter().filter_map(|s| s.as_str().map(str::to_owned)).collect())
                .unwrap_or_default();
            let model_count = v["modelCount"].as_u64().unwrap_or(0) as usize;
            let error = v["error"].as_str().filter(|s| !s.is_empty()).map(str::to_owned);
            Some(CustomProviderItem { id, name, base_url, has_key, masked_key, manual_models, model_count, error })
        })
        .collect()
}

fn call_rpc(srv: &Server, dir: Option<&str>, method: &str, body: Value) -> Result<Value, String> {
    let path = format!("/api/rpc/rune.custom-openai/{method}{}", location_query(dir));
    // Cold workspaces lazy-load plugins on first request; retry briefly when RPC is still initializing.
    for delay_ms in [0u64, 300, 600, 900, 1200] {
        if delay_ms > 0 {
            std::thread::sleep(std::time::Duration::from_millis(delay_ms));
        }
        match srv.write("POST", &path, Some(json!({ "input": body.clone() }))) {
            Ok(v) => return Ok(v.get("output").cloned().unwrap_or(v)),
            Err(e) => {
                let raw = e.to_string();
                if delay_ms < 1200 && is_rpc_unavailable(&raw) {
                    continue;
                }
                return Err(friendly_rpc_error(&raw));
            }
        }
    }
    Err(friendly_rpc_error("RPC is unavailable"))
}

fn rpc_list(srv: &Server, dir: Option<&str>) -> Result<Vec<CustomProviderItem>, String> {
    let out = call_rpc(srv, dir, "list", json!({}))?;
    Ok(out["providers"].as_array().map(|a| parse_provider_items(a)).unwrap_or_default())
}

fn rpc_save(
    srv: &Server,
    dir: Option<&str>,
    id: Option<&str>,
    name: &str,
    base_url: &str,
    api_key: &str,
    models: &[String],
) -> Result<MutationResult, String> {
    let out = call_rpc(
        srv,
        dir,
        "save",
        json!({
            "id": id,
            "name": name,
            "baseURL": base_url,
            "apiKey": if api_key.is_empty() { Value::Null } else { Value::String(api_key.to_owned()) },
            "models": models,
        }),
    )?;
    if !out["ok"].as_bool().unwrap_or(false) {
        return Err(out["error"].as_str().unwrap_or("保存自定义供应商失败").to_owned());
    }
    Ok(MutationResult {
        providers: out["providers"].as_array().map(|a| parse_provider_items(a)).unwrap_or_default(),
        model_count: out["modelCount"].as_u64().unwrap_or(0) as usize,
        warning: out["warning"].as_str().filter(|s| !s.is_empty()).map(str::to_owned),
    })
}

fn rpc_refresh(srv: &Server, dir: Option<&str>, id: &str) -> Result<MutationResult, String> {
    let out = call_rpc(srv, dir, "refresh", json!({ "id": id }))?;
    if !out["ok"].as_bool().unwrap_or(false) {
        return Err(out["error"].as_str().unwrap_or("刷新模型列表失败").to_owned());
    }
    Ok(MutationResult {
        providers: out["providers"].as_array().map(|a| parse_provider_items(a)).unwrap_or_default(),
        model_count: out["modelCount"].as_u64().unwrap_or(0) as usize,
        warning: out["warning"].as_str().filter(|s| !s.is_empty()).map(str::to_owned),
    })
}

fn rpc_remove(srv: &Server, dir: Option<&str>, id: &str) -> Result<Vec<CustomProviderItem>, String> {
    let out = call_rpc(srv, dir, "remove", json!({ "id": id }))?;
    if !out["ok"].as_bool().unwrap_or(false) {
        return Err(out["error"].as_str().unwrap_or("删除自定义供应商失败").to_owned());
    }
    Ok(out["providers"].as_array().map(|a| parse_provider_items(a)).unwrap_or_default())
}

pub fn dispatch(s: &mut App, event: Event, tx: &mut Tx) {
    let effects = step(s.kernel.slots.get_mut(&CUSTOM_PROVIDER), event);
    for effect in effects {
        tx.instant();
        match effect {
            Effect::Opened => {
                s.close_picker(false);
                s.composer.focused = false;
                let return_focus = tx.focused().map(str::to_owned);
                opencode_kernel::AppOverlays::on_overlay_opened(s, OVERLAY_ID, return_focus);
            }
            Effect::Closed => {
                opencode_kernel::AppOverlays::on_overlay_closed(s, OVERLAY_ID);
                if crate::auto_focus_composer(tx) {
                    s.composer.focused = s.has_composer() && !s.settings_open();
                }
            }
            Effect::LoadList { session } => {
                let dir = active_dir(s);
                s.job(move |srv| {
                    let result = rpc_list(srv, dir.as_deref());
                    Box::new(move |s: &mut App, tx: &mut Tx| {
                        dispatch(s, Event::ListFinished { session, result }, tx);
                    }) as Apply
                });
            }
            Effect::Save { session, id, name, base_url, api_key, models } => {
                let dir = active_dir(s);
                let name_for_cb = name.clone();
                s.job(move |srv| {
                    let result = rpc_save(srv, dir.as_deref(), id.as_deref(), &name, &base_url, &api_key, &models);
                    Box::new(move |s: &mut App, tx: &mut Tx| {
                        dispatch(s, Event::SaveFinished { session, name: name_for_cb, result }, tx);
                    }) as Apply
                });
            }
            Effect::Refresh { session, id } => {
                let dir = active_dir(s);
                s.job(move |srv| {
                    let result = rpc_refresh(srv, dir.as_deref(), &id);
                    Box::new(move |s: &mut App, tx: &mut Tx| {
                        dispatch(s, Event::RefreshFinished { session, result }, tx);
                    }) as Apply
                });
            }
            Effect::Remove { session, id } => {
                let dir = active_dir(s);
                let removed_id = id.clone();
                s.job(move |srv| {
                    let result = rpc_remove(srv, dir.as_deref(), &id);
                    Box::new(move |s: &mut App, tx: &mut Tx| {
                        dispatch(s, Event::RemoveFinished { session, removed_id, result }, tx);
                    }) as Apply
                });
            }
            Effect::SyncCatalogs => {
                let dir = active_dir(s);
                s.sync_catalogs(None);
                if let Some(d) = dir {
                    s.sync_catalogs(Some(d));
                }
            }
            Effect::ToastSuccess { title, description } => {
                crate::status_toast::succeed(s, title, description);
            }
        }
    }
}

impl App {
    pub fn open_custom_provider(&mut self, tx: &mut Tx) {
        dispatch(self, Event::Open, tx);
    }
}

pub fn close(s: &mut App, tx: &mut Tx) {
    dispatch(s, Event::Close, tx);
}

pub fn key(s: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if !s.kernel.slots.get(&CUSTOM_PROVIDER).is_open() {
        return false;
    }
    if ev.key == Key::Escape {
        close(s, tx);
        tx.animated();
        return true;
    }
    false
}

fn provider_card(p: &Pal, item: &CustomProviderItem, editing: bool, busy: bool, phase: &Phase) -> El {
    let k = &kit(p);
    let refreshing = matches!(phase, Phase::Refreshing(id) if id == &item.id);
    let removing = matches!(phase, Phase::Removing(id) if id == &item.id);
    let id_edit = item.id.clone();
    let id_refresh = item.id.clone();
    let id_remove = item.id.clone();

    let mut title_row = row()
        .gap(6.0)
        .center_y()
        .child(text(item.name.clone()).font(ITEM_TITLE).color(p.text).truncate())
        .child(badge(p, format!("{} 个模型", item.model_count)));
    if editing {
        title_row = title_row.child(badge(p, "编辑中"));
    }

    let subtitle = if item.has_key && !item.masked_key.is_empty() {
        format!("{} · Key {}", item.base_url, item.masked_key)
    } else {
        format!("{} · 无 API Key", item.base_url)
    };
    let mut info_col = col()
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .gap(2.0)
        .child(title_row)
        .child(text(subtitle).font(CAPTION_STYLE).color(p.muted).truncate());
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

    row()
        .key(format!("custom-provider-item-{}", item.id))
        .w_full()
        .px(12.0)
        .py(10.0)
        .gap(8.0)
        .center_y()
        .radius(8.0)
        .fill(p.layer1)
        .border(1.0, if editing { p.accent } else { p.border })
        .child(info_col)
        .child(edit_btn)
        .child(refresh_btn)
        .child(remove_btn)
}

pub fn view(s: &App, p: &Pal, cx: &Cx<App>) -> Vec<El> {
    let Some(f) = s.kernel.slots.get(&CUSTOM_PROVIDER).form() else { return Vec::new() };
    let k = &kit(p);
    let busy = f.phase.busy();
    let saving = matches!(f.phase, Phase::Saving);
    let error = match &f.phase {
        Phase::Failed(msg) => Some(msg.as_str()),
        _ => None,
    };

    let close_btn = dialog_close_button(p, "custom-provider-close").on_press(|s: &mut App, tx: &mut Tx| {
        close(s, tx);
        tx.animated();
    });
    let header = row()
        .key("custom-provider-header")
        .w_full()
        .pt(16.0)
        .px(16.0)
        .pb(8.0)
        .gap(8.0)
        .child(
            col()
                .grow(1.0)
                .shrink()
                .gap(2.0)
                .child(text("自定义 OpenAI 兼容供应商").font(TITLE).color(p.text))
                .child(text("填写任意 OpenAI 兼容 API 地址、API Key（可选）与模型 ID，保存后自动拉取 /models。").font(BODY).color(p.muted).wrap()),
        )
        .child(close_btn.mr(-2.0));

    let name_field = TextInput::new(&f.name)
        .large()
        .spellcheck(false)
        .disabled(busy)
        .placeholder("例如：DeepSeek 中转 / Ollama / 公司网关")
        .label("供应商名称")
        .width(None)
        .on_edit_opt(|s: &mut App| s.kernel.slots.get_mut(&CUSTOM_PROVIDER).form_mut().map(|f| &mut f.name))
        .on_submit(|s: &mut App, tx: &mut Tx| dispatch(s, Event::Submit, tx))
        .build(k)
        .key("custom-provider-name");

    let url_field = TextInput::new(&f.base_url)
        .large()
        .spellcheck(false)
        .disabled(busy)
        .placeholder("https://api.openai.com/v1")
        .label("接口地址 (Base URL)")
        .width(None)
        .on_edit_opt(|s: &mut App| s.kernel.slots.get_mut(&CUSTOM_PROVIDER).form_mut().map(|f| &mut f.base_url))
        .on_submit(|s: &mut App, tx: &mut Tx| dispatch(s, Event::Submit, tx))
        .build(k)
        .key("custom-provider-url");

    let key_placeholder = if f.editing_id.is_some() {
        "留空则保留原 API Key；输入新 Key 将覆盖"
    } else {
        "sk-...（本地 Ollama 等无需鉴权时可留空）"
    };
    let key_field = TextInput::new(&f.api_key)
        .large()
        .secure()
        .spellcheck(false)
        .disabled(busy)
        .placeholder(key_placeholder)
        .label("API Key")
        .width(None)
        .on_edit_opt(|s: &mut App| s.kernel.slots.get_mut(&CUSTOM_PROVIDER).form_mut().map(|f| &mut f.api_key))
        .on_submit(|s: &mut App, tx: &mut Tx| dispatch(s, Event::Submit, tx))
        .build(k)
        .key("custom-provider-key");

    let models_field = TextInput::new(&f.models)
        .large()
        .spellcheck(false)
        .disabled(busy)
        .placeholder("留空自动拉取 /models；也可手填，逗号分隔如 gpt-4o, deepseek-chat")
        .label("自定义模型 ID（可选）")
        .width(None)
        .on_edit_opt(|s: &mut App| s.kernel.slots.get_mut(&CUSTOM_PROVIDER).form_mut().map(|f| &mut f.models))
        .on_submit(|s: &mut App, tx: &mut Tx| dispatch(s, Event::Submit, tx))
        .build(k)
        .key("custom-provider-models");

    let form_title = if f.editing_id.is_some() { "编辑自定义供应商" } else { "添加自定义供应商" };
    let mut form_header = row().w_full().center_y().child(text(form_title).font(ITEM_TITLE).color(p.text)).child(spacer());
    if f.editing_id.is_some() {
        form_header = form_header.child(
            button("取消编辑", ButtonVariant::Ghost)
                .disabled(busy)
                .on_press(|s: &mut App, tx: &mut Tx| dispatch(s, Event::NewProvider, tx))
                .build(k)
                .key("custom-provider-cancel-edit"),
        );
    }

    let form_col = col()
        .key("custom-provider-form")
        .w_full()
        .gap(12.0)
        .child(form_header)
        .child(col().w_full().gap(6.0).child(text("供应商名称").font(LABEL_STYLE).color(p.text)).child(name_field))
        .child(col().w_full().gap(6.0).child(text("接口地址 (Base URL)").font(LABEL_STYLE).color(p.text)).child(url_field))
        .child(col().w_full().gap(6.0).child(text("API Key").font(LABEL_STYLE).color(p.text)).child(key_field))
        .child(col().w_full().gap(6.0).child(text("模型 ID（选填，留空自动从 /models 拉取）").font(LABEL_STYLE).color(p.text)).child(models_field));

    let mut content = col().key("custom-provider-body").w_full().px(16.0).py(8.0).gap(14.0);
    if !f.providers.is_empty() {
        let mut list = col().key("custom-provider-list").w_full().gap(8.0).child(text("已配置的自定义供应商").font(LABEL_STYLE).color(p.muted));
        for item in &f.providers {
            let editing = f.editing_id.as_deref() == Some(item.id.as_str());
            list = list.child(provider_card(p, item, editing, busy, &f.phase));
        }
        content = content.child(list);
    } else if matches!(f.phase, Phase::Loading) {
        content = content.child(text("正在加载已配置的自定义供应商…").font(BODY).color(p.muted));
    }
    content = content.child(form_col);
    if let Some(warn) = &f.warning {
        content = content.child(text(warn.clone()).key("custom-provider-warning").font(BODY).color(p.warning).wrap());
    }
    if let Some(msg) = error {
        let retry_btn = button("重新加载", ButtonVariant::Ghost)
            .disabled(busy)
            .on_press(|s: &mut App, tx: &mut Tx| dispatch(s, Event::Open, tx))
            .build(k)
            .key("custom-provider-retry");
        content = content.child(
            row()
                .key("custom-provider-error-row")
                .w_full()
                .gap(8.0)
                .center_y()
                .child(text(msg.to_owned()).key("custom-provider-error").role("alert").font(BODY).color(p.danger).wrap().grow(1.0).shrink().min_w(0.0))
                .child(retry_btn),
        );
    }

    let cancel_btn = button("关闭", ButtonVariant::Ghost)
        .disabled(busy)
        .on_press(|s: &mut App, tx: &mut Tx| {
            close(s, tx);
            tx.animated();
        })
        .build(k)
        .key("custom-provider-cancel");

    let submit_label = match (f.editing_id.is_some(), saving) {
        (_, true) => "正在保存并拉取模型…",
        (true, false) => "更新并拉取模型",
        (false, false) => "保存并拉取模型",
    };
    let submit_btn = button(submit_label, ButtonVariant::Submit)
        .disabled(busy)
        .on_press(|s: &mut App, tx: &mut Tx| dispatch(s, Event::Submit, tx))
        .build(k)
        .key("custom-provider-submit")
        .busy(saving);

    let footer = row()
        .key("custom-provider-footer")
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
        .key("custom-provider-card")
        .role("dialog")
        .label("自定义 OpenAI 兼容供应商")
        .clip_soft(0.0)
        .modal_tx(true, move |s: &mut App, tx: &mut Tx| {
            if !busy {
                close(s, tx);
                tx.animated();
            }
        })
        .child(header)
        .child(opencode_ui::scroller::scroller("custom-provider-scroll").build::<App>(p, col().w_full().max_h(440.0), content))
        .child(footer);

    sized_modal("custom-provider-dialog", p, DialogSize::Large, Fit::Content, dialog_window(cx, s.effective_zoom()), card)
}

pub struct CustomProviderFeature;

impl Feature<App> for CustomProviderFeature {
    fn id(&self) -> &'static str {
        "feature.custom_provider"
    }

    fn register(&self, builder: &mut KernelBuilder<App>) {
        builder.register_slot(&CUSTOM_PROVIDER);
        builder.register_overlay(
            OverlayRegistration::<App>::new(OVERLAY_ID)
                .with_render(crate::overlays::layer::DIALOG, |s, cx| {
                    let p = &crate::palette::pal(s.dark(cx));
                    view(s, p, cx)
                })
                .above(crate::connect::OVERLAY_ID)
                .with_key(|s, ev, tx| key(s, ev, tx))
                .with_dismiss(|s, tx| close(s, tx)),
        );
    }
}
