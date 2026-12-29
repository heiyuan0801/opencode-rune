//! Native API connections for chat, OpenAI Images and Gemini image models.
//!
//! Lets users add, edit, refresh, and remove arbitrary OpenAI-compatible endpoints
//! (custom Base URL, API Key, and optional manual model IDs) backed by the bundled
//! `rune.custom-openai` server plugin.

mod card;
mod rpc;

use card::provider_card;
use rpc::{rpc_list, rpc_refresh, rpc_remove, rpc_save};

use opencode_kernel::{Feature, KernelBuilder, OverlayRegistration, Slot};
use opencode_ui::dialog::{TITLE, dialog_close_button};
use opencode_ui::widgets::{BODY, DialogKind, DialogSize, Fit, button, dialog_card, dialog_window, sized_modal};
use rune::{Cx, El, Key, KeyEvent, TextEdit, TextStyle, Tx, col, row, spacer, text};
use rune_kit::{ButtonVariant, TextInput};

use crate::App;
use crate::jobs::Apply;
use crate::palette::{Pal, kit};
use crate::pickers::PickerHost as _;

pub const OVERLAY_ID: &str = "dialog.custom_provider";

const LABEL_STYLE: TextStyle = TextStyle::new(12.0, 530.0).lh(16.0);
const ITEM_TITLE: TextStyle = TextStyle::new(13.0, 530.0).lh(18.0);
const SCROLL: &str = "custom-provider-scroll";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Protocol {
    #[default]
    Compatible,
    Images,
    Gemini,
}

impl Protocol {
    fn wire(self) -> &'static str {
        match self {
            Self::Compatible => "compatible",
            Self::Images => "openai-images",
            Self::Gemini => "gemini",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Compatible => "OpenAI 兼容",
            Self::Images => "OpenAI 生图",
            Self::Gemini => "Gemini 生图",
        }
    }

    fn endpoint(self) -> &'static str {
        match self {
            Self::Compatible => "",
            Self::Images => "https://api.openai.com/v1",
            Self::Gemini => "https://generativelanguage.googleapis.com/v1beta",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CustomProviderItem {
    pub protocol: Protocol,
    pub id: String,
    pub name: String,
    pub base_url: String,
    pub has_key: bool,
    pub masked_key: String,
    pub manual_models: Vec<String>,
    pub revision: Option<String>,
    pub source: Option<String>,
    pub warning: Option<String>,
    pub model_count: usize,
    pub error: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Phase {
    #[default]
    Idle,
    Loading,
    Saving,
    Saved(String),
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
    endpoint: Option<(String, String)>,
    pub protocol: Protocol,
    pub session: u32,
    pub providers: Vec<CustomProviderItem>,
    pub editing_id: Option<String>,
    revision: Option<String>,
    pub name: TextEdit,
    pub base_url: TextEdit,
    pub api_key: TextEdit,
    pub models: TextEdit,
    pub phase: Phase,
    pub warning: Option<String>,
}

impl FormState {
    fn new(session: u32, endpoint: Option<(String, String)>) -> Self {
        let mut name = TextEdit::new("");
        name.focused = true;
        Self {
            endpoint,
            session,
            providers: Vec::new(),
            protocol: Protocol::Compatible,
            editing_id: None,
            revision: None,
            name,
            base_url: TextEdit::new(""),
            api_key: TextEdit::new(""),
            models: TextEdit::new(""),
            phase: Phase::Loading,
            warning: None,
        }
    }

    fn matches(&self, s: &App) -> bool {
        match (&self.endpoint, s.live_server_ref()) {
            (Some((scope, base)), Some(srv)) => scope == srv.project_scope() && base == &srv.base,
            (None, None) => true,
            _ => false,
        }
    }

    fn reset_form(&mut self) {
        self.protocol = Protocol::Compatible;
        self.editing_id = None;
        self.revision = None;
        self.name = TextEdit::new("");
        self.name.focused = true;
        self.base_url = TextEdit::new("");
        self.api_key = TextEdit::new("");
        self.models = TextEdit::new("");
        self.warning = None;
    }

    fn load_for_edit(&mut self, item: &CustomProviderItem) {
        self.protocol = item.protocol;
        self.editing_id = Some(item.id.clone());
        self.revision = item.revision.clone();
        self.name = TextEdit::new(&item.name);
        self.name.focused = true;
        self.base_url = TextEdit::new(&item.base_url);
        self.api_key = TextEdit::new("");
        self.models = TextEdit::new(item.manual_models.join(", "));
        self.warning = None;
        self.phase = Phase::Idle;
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
    error: Option<String>,
    providers: Vec<CustomProviderItem>,
    model_count: usize,
    warning: Option<String>,
}

pub enum Event {
    Open(Option<(String, String)>),
    ServerChanged,
    Offline,
    Close,
    NewProvider,
    SetProtocol(Protocol),
    EditProvider(String),
    Submit,
    RefreshProvider(String),
    RemoveProvider(String),
    ListFinished { session: u32, result: Result<Vec<CustomProviderItem>, String> },
    SaveFinished { session: u32, name: String, result: Result<MutationResult, String> },
    RefreshFinished { session: u32, result: Result<MutationResult, String> },
    RemoveFinished { session: u32, removed_id: String, result: Result<MutationResult, String> },
}

enum Effect {
    Opened,
    Closed,
    ShowForm,
    LoadList { session: u32 },
    Save { protocol: Protocol, session: u32, id: Option<String>, revision: Option<String>, name: String, base_url: String, api_key: String, models: Vec<String> },
    Refresh { session: u32, id: String },
    Remove { session: u32, id: String, revision: Option<String> },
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
        Event::Open(endpoint) => {
            if let Some(f) = dialog.form_mut() {
                if f.phase.busy() { return Vec::new(); }
                let session = f.session;
                f.phase = Phase::Loading;
                f.warning = None;
                return vec![Effect::LoadList { session }];
            }
            dialog.next_session = dialog.next_session.wrapping_add(1).max(1);
            let session = dialog.next_session;
            let mut form = FormState::new(session, endpoint);
            let mut effects = vec![Effect::Opened];
            if form.endpoint.is_some() { effects.push(Effect::LoadList { session }); }
            else { form.phase = Phase::Failed("服务尚未连接，请连接后重试".into()); }
            dialog.open = Some(form);
            effects
        }
        Event::Offline => {
            if let Some(f) = dialog.form_mut() { f.phase = Phase::Failed("服务尚未连接，请连接后重试".into()); }
            Vec::new()
        }
        Event::Close if dialog.form().is_some_and(|f| matches!(f.phase, Phase::Saving | Phase::Removing(_))) => Vec::new(),
        Event::Close | Event::ServerChanged => dialog.open.take().map(|_| Effect::Closed).into_iter().collect(),
        Event::NewProvider => {
            if let Some(f) = dialog.form_mut() && !f.phase.busy() {
                // Reaching the add form again must not erase a partially entered key.
                if f.editing_id.is_some() { f.reset_form(); }
                f.phase = Phase::Idle;
                f.warning = None;
                return vec![Effect::ShowForm];
            }
            Vec::new()
        }
        Event::SetProtocol(next) => {
            if let Some(f) = dialog.form_mut() && !f.phase.busy() && f.protocol != next {
                if f.api_key.text.is_empty() && (f.base_url.text.is_empty() || f.base_url.text == f.protocol.endpoint()) {
                    f.base_url = TextEdit::new(next.endpoint());
                }
                if f.name.text.is_empty() || f.name.text == f.protocol.label() {
                    f.name = TextEdit::new(next.label());
                }
                f.protocol = next;
                if matches!(f.phase, Phase::Saved(_)) { f.phase = Phase::Idle; f.warning = None; }
            }
            Vec::new()
        }
        Event::EditProvider(id) => {
            if let Some(f) = dialog.form_mut() && !f.phase.busy()
                && let Some(item) = f.providers.iter().find(|p| p.id == id).cloned()
            {
                if f.editing_id.as_deref() != Some(id.as_str()) || f.revision != item.revision {
                    f.load_for_edit(&item);
                }
                return vec![Effect::ShowForm];
            }
            Vec::new()
        }
        Event::Submit => {
            let Some(f) = dialog.form_mut() else { return Vec::new() };
            if f.phase.busy() {
                return Vec::new();
            }
            f.warning = None;
            let name = f.name.text.trim().to_owned();
            let base_url = f.base_url.text.trim().to_owned();
            let api_key = f.api_key.text.trim().to_owned();
            let models = parse_models_input(&f.models.text);
            if name.is_empty() {
                f.phase = Phase::Failed("请输入供应商名称".into());
                return Vec::new();
            }
            if base_url.is_empty() {
                f.phase = Phase::Failed("请输入接口根地址（Base URL）".into());
                return Vec::new();
            }
            if !(base_url.starts_with("http://") || base_url.starts_with("https://")) {
                f.phase = Phase::Failed("接口地址必须以 http:// 或 https:// 开头".into());
                return Vec::new();
            }
            let session = f.session;
            let id = f.editing_id.clone();
            f.phase = Phase::Saving;
            vec![Effect::Save { protocol: f.protocol, session, id, revision: f.revision.clone(), name, base_url, api_key, models }]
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
            let revision = f.providers.iter().find(|provider| provider.id == id).and_then(|provider| provider.revision.clone());
            vec![Effect::Remove { session, id, revision }]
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
                    f.phase = Phase::Saved(if f.warning.is_some() {
                        format!("已保存 {name}")
                    } else { format!("已保存 {name}，已加载 {} 个模型", ok.model_count) });
                    let desc = ok.warning.unwrap_or_else(|| format!("已加载 {} 个模型，实际可用性以对话结果为准", ok.model_count));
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
                    if let Some(msg) = ok.error {
                        f.phase = Phase::Failed(msg);
                        return vec![Effect::SyncCatalogs];
                    }
                    f.phase = Phase::Idle;
                    let description = f.warning.clone().unwrap_or_else(|| format!("本次发现 {} 个模型", ok.model_count));
                    vec![Effect::SyncCatalogs, Effect::ToastSuccess { title: "模型目录已更新".into(), description }]
                }
                Err(msg) => { f.phase = Phase::Failed(msg); vec![Effect::SyncCatalogs] }
            }
        }
        Event::RemoveFinished { session, removed_id, result } => {
            let Some(f) = dialog.form_mut() else { return Vec::new() };
            if f.session != session { return Vec::new(); }
            match result {
                Ok(ok) => {
                    f.providers = ok.providers;
                    if f.editing_id.as_deref() == Some(removed_id.as_str()) { f.reset_form(); }
                    f.warning = ok.warning;
                    f.phase = Phase::Idle;
                    let description = f.warning.clone().unwrap_or_else(|| "模型目录已更新".to_owned());
                    vec![Effect::SyncCatalogs, Effect::ToastSuccess { title: "已删除自定义供应商".into(), description }]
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

pub fn dispatch(s: &mut App, event: Event, tx: &mut Tx) {
    let form = s.kernel.slots.untracked(&CUSTOM_PROVIDER).form();
    let reply = match &event {
        Event::ListFinished { session, .. } | Event::SaveFinished { session, .. }
        | Event::RefreshFinished { session, .. } | Event::RemoveFinished { session, .. } => Some(*session),
        _ => None,
    };
    if reply.is_some_and(|id| form.is_none_or(|f| f.session != id)) { return; }
    // The dialog belongs to the window. A parked server may deliver an old
    // callback under a temporary checkout, long after the user has switched.
    let event = if form.is_some_and(|f| !f.matches(s))
        || (form.is_some() && crate::servers::runtime::desired(s) != *crate::servers::runtime::active(s))
    {
        Event::ServerChanged
    } else if form.is_some() && s.live_server_ref().is_none()
        && matches!(event, Event::Open(_) | Event::Submit | Event::RefreshProvider(_) | Event::RemoveProvider(_))
    {
        Event::Offline
    } else { event };
    let report = reply.is_some() || matches!(event, Event::Offline | Event::Open(None) | Event::Submit);
    let effects = step(s.kernel.slots.get_mut(&CUSTOM_PROVIDER), event);
    if report && s.kernel.slots.untracked(&CUSTOM_PROVIDER).form().is_some_and(|f|
        matches!(f.phase, Phase::Failed(_) | Phase::Saved(_)) || f.warning.is_some())
    {
        tx.scroll_to_bottom_instant(SCROLL);
        tx.instant();
    }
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
            Effect::ShowForm => {
                tx.scroll_into_view_in(SCROLL, "custom-provider-form");
                tx.focus("custom-provider-name", false);
            }
            Effect::LoadList { session } => {
                let dir = active_dir(s);
                s.job_async(move |srv| async move {
                    let result = rpc_list(&srv, dir.as_deref()).await;
                    Box::new(move |s: &mut App, tx: &mut Tx| {
                        dispatch(s, Event::ListFinished { session, result }, tx);
                    }) as Apply
                });
            }
            Effect::Save { protocol, session, id, revision, name, base_url, api_key, models } => {
                let dir = active_dir(s);
                let name_for_cb = name.clone();
                s.job_async(move |srv| async move {
                    let result = rpc_save(&srv, dir.as_deref(), (id.as_deref(), revision.as_deref(), protocol), &name, &base_url, &api_key, &models).await;
                    Box::new(move |s: &mut App, tx: &mut Tx| {
                        dispatch(s, Event::SaveFinished { session, name: name_for_cb, result }, tx);
                    }) as Apply
                });
            }
            Effect::Refresh { session, id } => {
                let dir = active_dir(s);
                s.job_async(move |srv| async move {
                    let result = rpc_refresh(&srv, dir.as_deref(), &id).await;
                    Box::new(move |s: &mut App, tx: &mut Tx| {
                        dispatch(s, Event::RefreshFinished { session, result }, tx);
                    }) as Apply
                });
            }
            Effect::Remove { session, id, revision } => {
                let dir = active_dir(s);
                let removed_id = id.clone();
                s.job_async(move |srv| async move {
                    let result = rpc_remove(&srv, dir.as_deref(), &id, revision.as_deref()).await;
                    Box::new(move |s: &mut App, tx: &mut Tx| {
                        dispatch(s, Event::RemoveFinished { session, removed_id, result }, tx);
                    }) as Apply
                });
            }
            Effect::SyncCatalogs => {
                if *s.route == crate::Route::ImageGen {
                    crate::image_gen::source::refresh(s, tx);
                }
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
        let endpoint = self.live_server_ref().map(|srv| (srv.project_scope().to_owned(), srv.base.clone()));
        dispatch(self, Event::Open(endpoint), tx);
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

pub fn view(s: &App, p: &Pal, cx: &Cx<App>) -> Vec<El> {
    let Some(f) = s.kernel.slots.get(&CUSTOM_PROVIDER).form() else { return Vec::new() };
    let window = dialog_window(cx, s.effective_zoom());
    let size = if window[1] < 470.0 { DialogSize::Fullscreen } else { DialogSize::Large };
    let narrow = size.width(window[0]) < 525.0;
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
    let add_btn = button(if narrow { "添加" } else { "添加供应商" }, ButtonVariant::Ghost)
        .disabled(busy)
        .on_press(|s: &mut App, tx: &mut Tx| dispatch(s, Event::NewProvider, tx))
        .build(k).key("custom-provider-add");
    let header = row().center_y()
        .key("custom-provider-header")
        .w_full()
        .pt(16.0)
        .px(16.0)
        .pb(8.0)
        .gap(8.0)
        .child(text("管理 API 供应商").font(TITLE).color(p.text).grow(1.0).shrink().min_w(0.0).truncate())
        .child(add_btn)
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
        .placeholder(if f.protocol == Protocol::Gemini { Protocol::Gemini.endpoint() } else { Protocol::Images.endpoint() })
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
        .placeholder(match f.protocol {
            Protocol::Gemini => "例如 gemini-3.1-flash-image，也可填写网关提供的模型 ID",
            Protocol::Images => "例如 gpt-image-2，多个模型用逗号分隔",
            Protocol::Compatible => "例如 gpt-4o, deepseek-chat, gpt-image-2",
        })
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

    let mut protocols = row().key("api-protocols").w_full().gap(4.0).center_y().flex_wrap();
    for protocol in [Protocol::Compatible, Protocol::Images, Protocol::Gemini] {
        let kind = if protocol == f.protocol { ButtonVariant::Submit } else { ButtonVariant::Ghost };
        protocols = protocols.child(button(protocol.label(), kind).disabled(busy)
            .on_press(move |s: &mut App, tx: &mut Tx| dispatch(s, Event::SetProtocol(protocol), tx))
            .build(k).key(format!("protocol-{}", protocol.wire())));
    }
    let form_col = col()
        .key("custom-provider-form")
        .w_full()
        .gap(12.0)
        .child(form_header)
        .child(protocols)
        .child(text("OpenAI 兼容接口可用于对话和生图。专用生图接口仅在在线生图中显示。").font(BODY).color(p.muted).wrap())
        .child(col().w_full().gap(6.0).child(text("供应商名称").font(LABEL_STYLE).color(p.text)).child(name_field))
        .child(col().w_full().gap(6.0).child(text("接口地址 (Base URL)").font(LABEL_STYLE).color(p.text)).child(url_field))
        .child(col().w_full().gap(6.0).child(text("API Key").font(LABEL_STYLE).color(p.text)).child(key_field))
        .child(col().w_full().gap(6.0).child(text("模型 ID（选填，留空自动从 /models 拉取）").font(LABEL_STYLE).color(p.text)).child(models_field));

    let mut content = col().key("custom-provider-body").w_full().px(16.0).py(8.0).gap(14.0);
    if !f.providers.is_empty() {
        let mut list = col().key("custom-provider-list").w_full().gap(8.0).child(text("已配置的自定义供应商").font(LABEL_STYLE).color(p.muted));
        for item in &f.providers {
            let editing = f.editing_id.as_deref() == Some(item.id.as_str());
            list = list.child(provider_card(p, item, editing, narrow, &f.phase));
        }
        content = content.child(list);
    } else if matches!(f.phase, Phase::Loading) {
        content = content.child(text("正在加载已配置的自定义供应商…").font(BODY).color(p.muted));
    }
    content = content.child(form_col);
    if let Phase::Saved(msg) = &f.phase {
        content = content.child(text(msg.clone()).key("custom-provider-saved").role("status").font(BODY).color(p.success).wrap());
    }
    if let Some(warn) = &f.warning {
        content = content.child(text(warn.clone()).key("custom-provider-warning").role("alert").font(BODY).color(p.warning).wrap());
    }
    if let Some(msg) = error {
        let retry_btn = button("重新加载", ButtonVariant::Ghost)
            .disabled(busy)
            .on_press(|s: &mut App, tx: &mut Tx| s.open_custom_provider(tx))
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
        (_, true) if narrow => "保存中…",
        (true, false) if narrow => "更新",
        (false, false) if narrow => "保存",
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
        .label("管理 API 供应商")
        .clip_soft(0.0)
        .modal_tx(true, move |s: &mut App, tx: &mut Tx| {
            if !busy {
                close(s, tx);
                tx.animated();
            }
        })
        .child(header)
        .child(opencode_ui::scroller::scroller(SCROLL).build::<App>(p, col().w_full().min_h(0.0).shrink(), content))
        .child(footer);

    sized_modal("custom-provider-dialog", p, size, Fit::Content, window, card)
}

pub struct CustomProviderFeature;

impl Feature<App> for CustomProviderFeature {
    fn id(&self) -> &'static str {
        "feature.custom_provider"
    }

    fn register(&self, builder: &mut KernelBuilder<App>) {
        builder.register_slot(&CUSTOM_PROVIDER);
        builder.schedule(crate::tick::stage::REACT_STATUS, "custom_provider.server", |s, _, tx| {
            if s.kernel.slots.untracked(&CUSTOM_PROVIDER).form().is_none_or(|f| f.matches(s)) { return false; }
            dispatch(s, Event::ServerChanged, tx);
            true
        });
        builder.register_overlay(
            OverlayRegistration::<App>::new(OVERLAY_ID)
                .with_render(crate::overlays::layer::DIALOG, |s, cx| {
                    let p = &crate::palette::pal(s.dark(cx));
                    view(s, p, cx)
                })
                .above(crate::connect::OVERLAY_ID)
                .with_key(key)
                .with_dismiss(close),
        );
    }
}
