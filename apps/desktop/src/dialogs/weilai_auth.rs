//! Native WeiLai.Chat sign-in dialog and bottom-left sidebar entry.
//!
//! Supports direct in-app Email + Password (with optional 2FA code) login or API Key login against
//! the `weilai-chat` provider plugin, then immediately refreshes groups and models.

use std::time::Duration;

use opencode_kernel::{Feature, KernelBuilder, OverlayRegistration, Slot};
use opencode_kit::client::Server;
use opencode_kit::integration::{AttemptStatus, location_query};
use opencode_ui::dialog::{TITLE, dialog_close_button};
use opencode_ui::focus::FocusExt;
use opencode_ui::widgets::{BODY, DialogKind, DialogSize, Fit, button, dialog_card, dialog_window, sized_modal};
use rune::{Cx, El, Key, KeyEvent, TextEdit, TextStyle, Tx, col, el, icon, row, spacer, text};
use rune_kit::{ButtonVariant, TextInput};
use rune_theme_opencode::icons as ic;
use serde_json::json;

use crate::App;
use crate::jobs::Apply;
use crate::palette::{Pal, kit};
use crate::pickers::PickerHost as _;

pub const OVERLAY_ID: &str = "dialog.weilai_auth";
const PROVIDER_ID: &str = "weilai-chat";
const ACCOUNT_METHOD: &str = "weilai-account";
const WEILAI_HOME_URL: &str = "https://weilai.chat";
const WEILAI_KEYS_URL: &str = "https://weilai.chat/keys";

const LABEL_STYLE: TextStyle = TextStyle::new(12.0, 530.0).lh(16.0);
const CAPTION_STYLE: TextStyle = TextStyle::new(11.0, 440.0).lh(14.0);
const TAB_STYLE: TextStyle = TextStyle::new(13.0, 530.0).lh(18.0);
const BADGE_STYLE: TextStyle = TextStyle::new(12.0, 650.0).lh(14.0);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LoginMode {
    #[default]
    Password,
    ApiKey,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Phase {
    #[default]
    Idle,
    Submitting,
    Refreshing,
    SigningOut,
    Failed(String),
}

impl Phase {
    fn busy(&self) -> bool {
        matches!(self, Self::Submitting | Self::Refreshing | Self::SigningOut)
    }
}

pub struct FormState {
    pub session: u32,
    pub mode: LoginMode,
    pub email: TextEdit,
    pub password: TextEdit,
    pub totp: TextEdit,
    pub api_key: TextEdit,
    pub show_totp: bool,
    pub phase: Phase,
}

impl FormState {
    fn new(session: u32, mode: LoginMode) -> Self {
        let mut email = TextEdit::new("");
        let mut api_key = TextEdit::new("");
        match mode {
            LoginMode::Password => email.focused = true,
            LoginMode::ApiKey => api_key.focused = true,
        }
        Self {
            session,
            mode,
            email,
            password: TextEdit::new(""),
            totp: TextEdit::new(""),
            api_key,
            show_totp: false,
            phase: Phase::Idle,
        }
    }

    fn focus_active_field(&mut self) {
        self.email.focused = false;
        self.password.focused = false;
        self.totp.focused = false;
        self.api_key.focused = false;
        match self.mode {
            LoginMode::Password => self.email.focused = true,
            LoginMode::ApiKey => self.api_key.focused = true,
        }
    }
}

#[derive(Default)]
pub enum State {
    #[default]
    Closed,
    Open(Box<FormState>),
}

#[derive(Default)]
pub struct WeiLaiAuth {
    seq: u32,
    state: State,
}

impl WeiLaiAuth {
    pub fn is_open(&self) -> bool {
        matches!(self.state, State::Open(_))
    }

    fn form(&self) -> Option<&FormState> {
        match &self.state {
            State::Open(f) => Some(f),
            State::Closed => None,
        }
    }

    fn form_mut(&mut self) -> Option<&mut FormState> {
        match &mut self.state {
            State::Open(f) => Some(f),
            State::Closed => None,
        }
    }
}

pub(crate) static WEILAI_AUTH: Slot<WeiLaiAuth> = Slot::new();

pub enum Event {
    Open,
    Close,
    SwitchMode(LoginMode),
    ToggleTotp,
    Submit,
    Refresh,
    SignOut(String),
    PasswordFinished { session: u32, result: Result<(), String> },
    ApiKeyFinished { session: u32, result: Result<(), String> },
    RefreshFinished { session: u32, result: Result<(), String> },
    SignOutFinished { session: u32, result: Result<(), String> },
}

enum Effect {
    Opened,
    Closed,
    RunPassword { session: u32, email: String, password: String, totp: String },
    RunApiKey { session: u32, key: String },
    RunRefresh { session: u32 },
    RunSignOut { session: u32, credential_id: String },
    ToastSuccess { title: String, description: String },
    SyncCatalogs,
}

fn step(auth: &mut WeiLaiAuth, event: Event) -> Vec<Effect> {
    match event {
        Event::Open => {
            if auth.is_open() {
                return vec![];
            }
            auth.seq = auth.seq.wrapping_add(1);
            auth.state = State::Open(Box::new(FormState::new(auth.seq, LoginMode::Password)));
            vec![Effect::Opened]
        }
        Event::Close => {
            if auth.form().is_some_and(|f| f.phase.busy()) {
                return vec![];
            }
            if !auth.is_open() {
                return vec![];
            }
            auth.state = State::Closed;
            vec![Effect::Closed]
        }
        Event::SwitchMode(mode) => {
            let Some(f) = auth.form_mut() else { return vec![] };
            if f.phase.busy() || f.mode == mode {
                return vec![];
            }
            f.mode = mode;
            f.phase = Phase::Idle;
            f.focus_active_field();
            vec![]
        }
        Event::ToggleTotp => {
            let Some(f) = auth.form_mut() else { return vec![] };
            if f.phase.busy() {
                return vec![];
            }
            f.show_totp = !f.show_totp;
            if f.show_totp {
                f.email.focused = false;
                f.password.focused = false;
                f.totp.focused = true;
            }
            vec![]
        }
        Event::Submit => {
            let Some(f) = auth.form_mut() else { return vec![] };
            if f.phase.busy() {
                return vec![];
            }
            match f.mode {
                LoginMode::Password => {
                    let email = f.email.text.trim().to_owned();
                    let password = f.password.text.clone();
                    let totp = f.totp.text.trim().to_owned();
                    if email.is_empty() || password.is_empty() {
                        f.phase = Phase::Failed("请输入邮箱和密码".into());
                        return vec![];
                    }
                    f.phase = Phase::Submitting;
                    vec![Effect::RunPassword { session: f.session, email, password, totp }]
                }
                LoginMode::ApiKey => {
                    let key = f.api_key.text.trim().to_owned();
                    if key.is_empty() {
                        f.phase = Phase::Failed("请输入 WeiLai.Chat API Key".into());
                        return vec![];
                    }
                    f.phase = Phase::Submitting;
                    vec![Effect::RunApiKey { session: f.session, key }]
                }
            }
        }
        Event::Refresh => {
            let Some(f) = auth.form_mut() else { return vec![] };
            if f.phase.busy() {
                return vec![];
            }
            f.phase = Phase::Refreshing;
            vec![Effect::RunRefresh { session: f.session }]
        }
        Event::SignOut(credential_id) => {
            let Some(f) = auth.form_mut() else { return vec![] };
            if f.phase.busy() {
                return vec![];
            }
            f.phase = Phase::SigningOut;
            vec![Effect::RunSignOut { session: f.session, credential_id }]
        }
        Event::PasswordFinished { session, result } => {
            let Some(f) = auth.form_mut() else { return vec![] };
            if f.session != session {
                return vec![];
            }
            match result {
                Ok(()) => {
                    let label = f.email.text.trim().to_owned();
                    auth.state = State::Closed;
                    vec![
                        Effect::Closed,
                        Effect::SyncCatalogs,
                        Effect::ToastSuccess {
                            title: "已登录 WeiLai.Chat".into(),
                            description: format!("账号 {label} 的分组与模型已同步"),
                        },
                    ]
                }
                Err(msg) => {
                    if msg.contains("两步验证") || msg.to_ascii_lowercase().contains("2fa") || msg.to_ascii_lowercase().contains("totp") {
                        f.show_totp = true;
                        f.email.focused = false;
                        f.password.focused = false;
                        f.totp.focused = true;
                    }
                    f.phase = Phase::Failed(msg);
                    vec![]
                }
            }
        }
        Event::ApiKeyFinished { session, result } => {
            let Some(f) = auth.form_mut() else { return vec![] };
            if f.session != session {
                return vec![];
            }
            match result {
                Ok(()) => {
                    auth.state = State::Closed;
                    vec![
                        Effect::Closed,
                        Effect::SyncCatalogs,
                        Effect::ToastSuccess {
                            title: "已登录 WeiLai.Chat".into(),
                            description: "API Key 验证成功，模型列表已更新".into(),
                        },
                    ]
                }
                Err(msg) => {
                    f.phase = Phase::Failed(msg);
                    vec![Effect::SyncCatalogs]
                }
            }
        }
        Event::RefreshFinished { session, result } => {
            let Some(f) = auth.form_mut() else { return vec![] };
            if f.session != session {
                return vec![];
            }
            match result {
                Ok(()) => {
                    f.phase = Phase::Idle;
                    vec![
                        Effect::SyncCatalogs,
                        Effect::ToastSuccess {
                            title: "已刷新 WeiLai.Chat 模型".into(),
                            description: "分组与可用模型已同步到底部选择器".into(),
                        },
                    ]
                }
                Err(msg) => {
                    f.phase = Phase::Failed(msg);
                    vec![Effect::SyncCatalogs]
                }
            }
        }
        Event::SignOutFinished { session, result } => {
            let Some(f) = auth.form_mut() else { return vec![] };
            if f.session != session {
                return vec![];
            }
            match result {
                Ok(()) => {
                    f.phase = Phase::Idle;
                    vec![
                        Effect::SyncCatalogs,
                        Effect::ToastSuccess {
                            title: "已退出 WeiLai.Chat".into(),
                            description: "可以重新使用邮箱密码或 API Key 登录".into(),
                        },
                    ]
                }
                Err(msg) => {
                    f.phase = Phase::Failed(msg);
                    vec![]
                }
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

pub(crate) struct AccountInfo {
    pub credential_id: String,
    pub label: String,
    pub needs_auth: bool,
    pub method: String,
}

pub(crate) fn active_account(s: &App) -> Option<AccountInfo> {
    let dir = active_dir(s);
    let integration = s.integrations(dir.as_deref())?.iter().find(|i| i.id == PROVIDER_ID)?;
    let first = integration.connections.first()?;
    Some(AccountInfo {
        credential_id: first.id.clone(),
        label: first.label.clone(),
        needs_auth: first.status.is_some(),
        method: first.method.clone(),
    })
}

fn friendly_error(raw: &str) -> String {
    let lower = raw.to_ascii_lowercase();
    if lower.contains("invalid email or password") || lower.contains("invalid credentials") {
        return "邮箱或密码错误，请检查后重试".into();
    }
    if lower.contains("connection refused") || lower.contains("failed to connect") || lower.contains("timed out") {
        return "无法连接到 WeiLai.Chat 或本地服务，请检查网络后重试".into();
    }
    if lower.contains("not found") && lower.contains("weilai-chat") {
        return "WeiLai.Chat 插件尚未加载完成，请稍后重试".into();
    }
    raw.trim().to_owned()
}

fn refresh_weilai(srv: &Server, dir: Option<&str>) -> Result<String, String> {
    let path = format!("/api/rpc/rune.weilai-chat/refresh{}", location_query(dir));
    let reply = srv.write("POST", &path, Some(json!({ "input": {} })))?;
    Ok(reply["output"]["status"].as_str().unwrap_or("unavailable").to_owned())
}

fn run_password_login(srv: &Server, dir: Option<&str>, email: &str, password: &str, totp: &str) -> Result<(), String> {
    let answer = json!({ "email": email, "password": password, "totp": totp });
    let auth = srv.oauth_connect(PROVIDER_ID, dir, ACCOUNT_METHOD, Some(&answer)).map_err(|e| friendly_error(&e))?;
    for _ in 0..40 {
        match srv.oauth_status(PROVIDER_ID, &auth.attempt, dir) {
            Ok(AttemptStatus::Complete) => {
                let _ = refresh_weilai(srv, dir);
                return Ok(());
            }
            Ok(AttemptStatus::Failed(msg)) => return Err(friendly_error(&msg)),
            Ok(AttemptStatus::Expired) => return Err("登录已过期，请重试".into()),
            Ok(AttemptStatus::Pending(_)) => std::thread::sleep(Duration::from_millis(50)),
            Err(e) => return Err(friendly_error(&e)),
        }
    }
    Err("等待登录确认超时，请重试".into())
}

fn run_api_key_login(srv: &Server, dir: Option<&str>, key: &str) -> Result<(), String> {
    srv.connect_key(PROVIDER_ID, dir, key, None).map_err(|e| friendly_error(&e))?;
    match refresh_weilai(srv, dir) {
        Ok(status) if status == "ready" => Ok(()),
        Ok(status) if status == "needs_auth" => Err("API Key 无效或无权限，请检查后重试".into()),
        Ok(_) => Err("API Key 已保存，但暂时无法从 WeiLai.Chat 获取模型列表".into()),
        Err(e) => Err(friendly_error(&e)),
    }
}

fn run_refresh(srv: &Server, dir: Option<&str>) -> Result<(), String> {
    match refresh_weilai(srv, dir) {
        Ok(status) if status == "ready" => Ok(()),
        Ok(status) if status == "needs_auth" => Err("当前凭据已失效，请重新登录".into()),
        Ok(_) => Err("暂时无法连接 WeiLai.Chat 获取模型列表".into()),
        Err(e) => Err(friendly_error(&e)),
    }
}

fn run_sign_out(srv: &Server, dir: Option<&str>, credential_id: &str) -> Result<(), String> {
    srv.credential_remove(credential_id).map_err(|e| friendly_error(&e))?;
    let _ = refresh_weilai(srv, dir);
    Ok(())
}

pub fn dispatch(s: &mut App, event: Event, tx: &mut Tx) {
    let effects = step(s.kernel.slots.get_mut(&WEILAI_AUTH), event);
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
            Effect::RunPassword { session, email, password, totp } => {
                let dir = active_dir(s);
                s.job(move |srv| {
                    let result = run_password_login(srv, dir.as_deref(), &email, &password, &totp);
                    Box::new(move |s: &mut App, tx: &mut Tx| {
                        dispatch(s, Event::PasswordFinished { session, result }, tx);
                    }) as Apply
                });
            }
            Effect::RunApiKey { session, key } => {
                let dir = active_dir(s);
                s.job(move |srv| {
                    let result = run_api_key_login(srv, dir.as_deref(), &key);
                    Box::new(move |s: &mut App, tx: &mut Tx| {
                        dispatch(s, Event::ApiKeyFinished { session, result }, tx);
                    }) as Apply
                });
            }
            Effect::RunRefresh { session } => {
                let dir = active_dir(s);
                s.job(move |srv| {
                    let result = run_refresh(srv, dir.as_deref());
                    Box::new(move |s: &mut App, tx: &mut Tx| {
                        dispatch(s, Event::RefreshFinished { session, result }, tx);
                    }) as Apply
                });
            }
            Effect::RunSignOut { session, credential_id } => {
                let dir = active_dir(s);
                s.job(move |srv| {
                    let result = run_sign_out(srv, dir.as_deref(), &credential_id);
                    Box::new(move |s: &mut App, tx: &mut Tx| {
                        dispatch(s, Event::SignOutFinished { session, result }, tx);
                    }) as Apply
                });
            }
            Effect::ToastSuccess { title, description } => {
                crate::status_toast::succeed(s, title, description);
            }
            Effect::SyncCatalogs => {
                let dir = active_dir(s);
                s.sync_catalogs(None);
                if let Some(d) = dir {
                    s.sync_catalogs(Some(d));
                }
            }
        }
    }
}

impl App {
    pub fn open_weilai_auth(&mut self, tx: &mut Tx) {
        dispatch(self, Event::Open, tx);
    }
}

pub fn close(s: &mut App, tx: &mut Tx) {
    dispatch(s, Event::Close, tx);
}

pub fn key(s: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if !s.kernel.slots.get(&WEILAI_AUTH).is_open() {
        return false;
    }
    if ev.key == Key::Escape {
        close(s, tx);
        tx.animated();
        return true;
    }
    false
}

/// Bottom-left sidebar entry for WeiLai.Chat sign-in / account status.
pub(crate) fn sidebar_button(s: &App, p: &Pal) -> El {
    let account = active_account(s);
    let (title, subtitle, dot_color) = match &account {
        Some(acc) if acc.needs_auth => {
            let label = if acc.label.is_empty() { "WeiLai.Chat".to_owned() } else { acc.label.clone() };
            (label, "WeiLai.Chat · 需重新登录", Some(p.danger))
        }
        Some(acc) => {
            let label = if acc.label.is_empty() {
                if acc.method == "key" { "API Key 已连接".to_owned() } else { "WeiLai.Chat".to_owned() }
            } else {
                acc.label.clone()
            };
            (label, "WeiLai.Chat · 已登录", Some(p.success))
        }
        None => ("登录 WeiLai.Chat".to_owned(), "邮箱密码 / API Key", None),
    };
    let badge = el()
        .key("weilai-auth-badge")
        .size(26.0, 26.0)
        .radius(6.0)
        .fill(p.layer2)
        .center()
        .child(text("W").font(BADGE_STYLE).color(p.accent))
        .children(dot_color.map(|c| {
            el()
                .key("weilai-auth-dot")
                .absolute(19.0, 19.0)
                .size(7.0, 7.0)
                .radius(3.5)
                .fill(c)
        }));
    let info = col()
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .gap(1.0)
        .child(text(title.clone()).font(TextStyle::new(13.0, 530.0).lh(16.0)).color(p.text).truncate())
        .child(text(subtitle).font(CAPTION_STYLE).color(if account.as_ref().is_some_and(|a| a.needs_auth) { p.danger } else { p.faint }).truncate());
    let btn = row()
        .key("sidebar-weilai-auth")
        .role("button")
        .label(title)
        .w_full()
        .h(42.0)
        .px(8.0)
        .gap(10.0)
        .center_y()
        .radius(8.0)
        .focus_inset(p)
        .hover(p.hover)
        .press(p.pressed)
        .on_press(|s: &mut App, tx: &mut Tx| s.open_weilai_auth(tx))
        .child(badge)
        .child(info)
        .child(icon(&ic::CHEVRON_RIGHT, 14.0).color(p.icon_muted));
    btn
}

fn mode_tab(p: &Pal, key: &'static str, label: &'static str, active: bool, mode: LoginMode, disabled: bool) -> El {
    let mut r = row()
        .key(key)
        .role("tab")
        .label(label)
        .grow(1.0)
        .h(32.0)
        .px(12.0)
        .center()
        .radius(6.0)
        .focus_inset(p)
        .child(text(label).font(TAB_STYLE).color(if active { p.text } else { p.muted }));
    if active {
        r = r.fill(p.bg_base).border(1.0, p.border).border_layout();
    } else if !disabled {
        r = r.hover(p.hover).press(p.pressed).on_press(move |s: &mut App, tx: &mut Tx| {
            dispatch(s, Event::SwitchMode(mode), tx);
        });
    }
    r
}

fn account_banner(p: &Pal, acc: &AccountInfo, busy: bool, refreshing: bool, signing_out: bool) -> El {
    let k = &kit(p);
    let cred_id = acc.credential_id.clone();
    let status_text = if acc.needs_auth {
        "当前登录已失效，请重新登录"
    } else if acc.method == "key" {
        "当前使用 API Key 连接"
    } else {
        "已连接账号，可在底部选择分组与模型"
    };
    let dot = el()
        .size(8.0, 8.0)
        .radius(4.0)
        .fill(if acc.needs_auth { p.danger } else { p.success });
    let refresh_btn = button(if refreshing { "刷新中…" } else { "刷新模型" }, ButtonVariant::Ghost)
        .disabled(busy)
        .on_press(|s: &mut App, tx: &mut Tx| dispatch(s, Event::Refresh, tx))
        .build(k)
        .key("weilai-auth-refresh");
    let signout_btn = button(if signing_out { "退出中…" } else { "退出登录" }, ButtonVariant::Ghost)
        .disabled(busy)
        .on_press(move |s: &mut App, tx: &mut Tx| dispatch(s, Event::SignOut(cred_id.clone()), tx))
        .build(k)
        .key("weilai-auth-signout");
    row()
        .key("weilai-auth-account")
        .w_full()
        .px(12.0)
        .py(10.0)
        .gap(10.0)
        .center_y()
        .radius(8.0)
        .fill(p.layer1)
        .border(1.0, p.border_muted)
        .border_layout()
        .child(dot)
        .child(
            col()
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .gap(2.0)
                .child(text(if acc.label.is_empty() { "WeiLai.Chat".to_owned() } else { acc.label.clone() }).font(LABEL_STYLE).color(p.text).truncate())
                .child(text(status_text).font(CAPTION_STYLE).color(if acc.needs_auth { p.danger } else { p.muted }).truncate()),
        )
        .child(refresh_btn)
        .child(signout_btn)
}

pub fn view(s: &App, p: &Pal, cx: &Cx<App>) -> Vec<El> {
    let Some(f) = s.kernel.slots.get(&WEILAI_AUTH).form() else { return vec![] };
    let k = &kit(p);
    let busy = f.phase.busy();
    let submitting = matches!(f.phase, Phase::Submitting);
    let refreshing = matches!(f.phase, Phase::Refreshing);
    let signing_out = matches!(f.phase, Phase::SigningOut);
    let error = match &f.phase {
        Phase::Failed(msg) => Some(msg.as_str()),
        _ => None,
    };

    let close_btn = dialog_close_button(p, "weilai-auth-close").on_press(|s: &mut App, tx: &mut Tx| {
        close(s, tx);
        tx.animated();
    });
    let header = row()
        .key("weilai-auth-header")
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
                .child(text("登录 WeiLai.Chat").font(TITLE).color(p.text))
                .child(text("使用邮箱密码获取账号分组与全部模型，或直接使用 API Key 登录").font(BODY).color(p.muted).wrap()),
        )
        .child(close_btn.mr(-2.0));

    let tabs = row()
        .key("weilai-auth-tabs")
        .w_full()
        .padding(3.0)
        .gap(4.0)
        .radius(8.0)
        .fill(p.layer1)
        .child(mode_tab(p, "weilai-tab-password", "邮箱密码登录", f.mode == LoginMode::Password, LoginMode::Password, busy))
        .child(mode_tab(p, "weilai-tab-apikey", "API Key 登录", f.mode == LoginMode::ApiKey, LoginMode::ApiKey, busy));

    let form_body = match f.mode {
        LoginMode::Password => {
            let email_field = TextInput::new(&f.email)
                .large()
                .spellcheck(false)
                .disabled(busy)
                .placeholder("name@example.com")
                .label("邮箱")
                .width(None)
                .on_edit_opt(|s: &mut App| s.kernel.slots.get_mut(&WEILAI_AUTH).form_mut().map(|f| &mut f.email))
                .on_submit(|s: &mut App, tx: &mut Tx| dispatch(s, Event::Submit, tx))
                .build(k)
                .key("weilai-email");
            let pass_field = TextInput::new(&f.password)
                .large()
                .secure()
                .spellcheck(false)
                .disabled(busy)
                .placeholder("输入 WeiLai.Chat 账号密码")
                .label("密码")
                .width(None)
                .on_edit_opt(|s: &mut App| s.kernel.slots.get_mut(&WEILAI_AUTH).form_mut().map(|f| &mut f.password))
                .on_submit(|s: &mut App, tx: &mut Tx| dispatch(s, Event::Submit, tx))
                .build(k)
                .key("weilai-password");
            let totp_toggle = button(if f.show_totp { "隐藏两步验证码" } else { "已开启两步验证？填写验证码" }, ButtonVariant::Ghost)
                .disabled(busy)
                .on_press(|s: &mut App, tx: &mut Tx| dispatch(s, Event::ToggleTotp, tx))
                .build(k)
                .key("weilai-totp-toggle");
            let mut body = col()
                .key("weilai-password-form")
                .w_full()
                .gap(12.0)
                .child(col().w_full().gap(6.0).child(text("邮箱").font(LABEL_STYLE).color(p.text)).child(email_field))
                .child(col().w_full().gap(6.0).child(text("密码").font(LABEL_STYLE).color(p.text)).child(pass_field));
            if f.show_totp {
                let totp_field = TextInput::new(&f.totp)
                    .large()
                    .spellcheck(false)
                    .disabled(busy)
                    .placeholder("6 位动态验证码")
                    .label("两步验证码")
                    .width(None)
                    .on_edit_opt(|s: &mut App| s.kernel.slots.get_mut(&WEILAI_AUTH).form_mut().map(|f| &mut f.totp))
                    .on_submit(|s: &mut App, tx: &mut Tx| dispatch(s, Event::Submit, tx))
                    .build(k)
                    .key("weilai-totp");
                body = body.child(col().w_full().gap(6.0).child(text("两步验证码（选填）").font(LABEL_STYLE).color(p.text)).child(totp_field));
            }
            body.child(row().w_full().child(totp_toggle))
        }
        LoginMode::ApiKey => {
            let key_field = TextInput::new(&f.api_key)
                .large()
                .secure()
                .spellcheck(false)
                .disabled(busy)
                .placeholder("sk-...")
                .label("API Key")
                .width(None)
                .on_edit_opt(|s: &mut App| s.kernel.slots.get_mut(&WEILAI_AUTH).form_mut().map(|f| &mut f.api_key))
                .on_submit(|s: &mut App, tx: &mut Tx| dispatch(s, Event::Submit, tx))
                .build(k)
                .key("weilai-apikey");
            col()
                .key("weilai-apikey-form")
                .w_full()
                .gap(10.0)
                .child(col().w_full().gap(6.0).child(text("API Key").font(LABEL_STYLE).color(p.text)).child(key_field))
                .child(text("可在 WeiLai.Chat 网页端的「API 密钥」页面创建并复制 Key。").font(BODY).color(p.muted).wrap())
        }
    };

    let open_site_label = if f.mode == LoginMode::ApiKey { "获取 API Key" } else { "打开 WeiLai.Chat" };
    let open_site_url = if f.mode == LoginMode::ApiKey { WEILAI_KEYS_URL } else { WEILAI_HOME_URL };
    let site_btn = button(open_site_label, ButtonVariant::Ghost)
        .on_press(move |_: &mut App, tx: &mut Tx| {
            let _ = crate::open_in::open_external(tx, open_site_url);
        })
        .build(k)
        .key("weilai-open-site");

    let cancel_btn = button("取消", ButtonVariant::Ghost)
        .disabled(busy)
        .on_press(|s: &mut App, tx: &mut Tx| {
            close(s, tx);
            tx.animated();
        })
        .build(k)
        .key("weilai-cancel");

    let submit_label = match (f.mode, submitting) {
        (LoginMode::Password, true) => "正在登录…",
        (LoginMode::Password, false) => "登录",
        (LoginMode::ApiKey, true) => "正在验证…",
        (LoginMode::ApiKey, false) => "使用 API Key 登录",
    };
    let submit_btn = button(submit_label, ButtonVariant::Submit)
        .disabled(busy)
        .on_press(|s: &mut App, tx: &mut Tx| dispatch(s, Event::Submit, tx))
        .build(k)
        .key("weilai-submit")
        .busy(submitting);

    let account = active_account(s);
    let mut content = col().key("weilai-auth-body").w_full().px(16.0).py(8.0).gap(14.0);
    if let Some(acc) = &account {
        content = content.child(account_banner(p, acc, busy, refreshing, signing_out));
    }
    content = content.child(tabs).child(form_body);
    if let Some(msg) = error {
        content = content.child(text(msg.to_owned()).key("weilai-auth-error").role("alert").font(BODY).color(p.danger).wrap());
    }

    let footer = row()
        .key("weilai-auth-footer")
        .w_full()
        .px(16.0)
        .pt(8.0)
        .pb(16.0)
        .gap(8.0)
        .center_y()
        .child(site_btn)
        .child(spacer())
        .child(cancel_btn)
        .child(submit_btn);

    let card = dialog_card(p, DialogKind::Form)
        .key("weilai-auth-card")
        .role("dialog")
        .label("登录 WeiLai.Chat")
        .clip_soft(0.0)
        .modal_tx(true, move |s: &mut App, tx: &mut Tx| {
            if !busy {
                close(s, tx);
                tx.animated();
            }
        })
        .child(header)
        .child(content)
        .child(footer);

    sized_modal("weilai-auth-dialog", p, DialogSize::Normal, Fit::Content, dialog_window(cx, s.effective_zoom()), card)
}

pub struct WeiLaiAuthFeature;

impl Feature<App> for WeiLaiAuthFeature {
    fn id(&self) -> &'static str {
        "feature.weilai_auth"
    }

    fn register(&self, builder: &mut KernelBuilder<App>) {
        builder.register_slot(&WEILAI_AUTH);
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
