//! Native WeiLai.Chat sign-in / account management dialog and bottom-left sidebar entry.
//!
//! When signed in and valid, shows a clean account card with refresh and sign-out actions only;
//! when signed out or expired, renders the Password (with optional 2FA) / API Key sign-in form.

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
const CAPTION_STYLE: TextStyle = TextStyle::new(11.0, 440.0).lh(15.0);
const TAB_STYLE: TextStyle = TextStyle::new(13.0, 530.0).lh(18.0);
const BADGE_STYLE: TextStyle = TextStyle::new(12.0, 650.0).lh(14.0);
const BRAND_STYLE: TextStyle = TextStyle::new(14.0, 680.0).lh(16.0);
const ACCOUNT_TITLE_STYLE: TextStyle = TextStyle::new(15.0, 600.0).lh(20.0);
const AVATAR_STYLE: TextStyle = TextStyle::new(15.0, 620.0).lh(18.0);
const TAG_STYLE: TextStyle = TextStyle::new(11.0, 520.0).lh(14.0);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LoginMode { #[default] Password, ApiKey }

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Phase { #[default] Idle, Submitting, Refreshing, SigningOut, Incomplete(String), Failed(String) }

pub enum Catalog { Ready(String), Incomplete(String) }

impl Phase {
    fn busy(&self) -> bool { matches!(self, Self::Submitting | Self::Refreshing | Self::SigningOut) }
}

pub struct FormState {
    pub session: u32,
    endpoint: Option<(String, String)>,
    pub mode: LoginMode,
    pub email: TextEdit,
    pub password: TextEdit,
    pub totp: TextEdit,
    pub api_key: TextEdit,
    pub show_totp: bool,
    pub phase: Phase,
}

impl FormState {
    fn new(session: u32, endpoint: Option<(String, String)>) -> Self {
        let mut s = Self {
            session, endpoint, mode: LoginMode::Password,
            email: TextEdit::new(""), password: TextEdit::new(""), totp: TextEdit::new(""), api_key: TextEdit::new(""),
            show_totp: false, phase: Phase::Idle,
        };
        s.focus_active_field();
        s
    }

    fn matches(&self, s: &App) -> bool {
        match (&self.endpoint, s.live_server_ref()) {
            (Some((scope, base)), Some(srv)) => scope == srv.project_scope() && base == &srv.base,
            (None, None) => true,
            _ => false,
        }
    }

    fn focus_active_field(&mut self) {
        self.email.focused = self.mode == LoginMode::Password;
        self.password.focused = false;
        self.totp.focused = false;
        self.api_key.focused = self.mode == LoginMode::ApiKey;
    }

    fn forget_secrets(&mut self) {
        self.password = TextEdit::new("");
        self.totp = TextEdit::new("");
        self.api_key = TextEdit::new("");
        self.show_totp = false;
    }

    fn reset_after_sign_out(&mut self) {
        self.forget_secrets();
        self.mode = LoginMode::Password;
        self.phase = Phase::Idle;
        self.focus_active_field();
    }
}

#[derive(Default)]
pub enum State { #[default] Closed, Open(Box<FormState>) }

#[derive(Default)]
pub struct WeiLaiAuth { seq: u32, state: State }

impl WeiLaiAuth {
    pub fn is_open(&self) -> bool { matches!(self.state, State::Open(_)) }
    fn form(&self) -> Option<&FormState> { match &self.state { State::Open(f) => Some(f), State::Closed => None } }
    fn form_mut(&mut self) -> Option<&mut FormState> { match &mut self.state { State::Open(f) => Some(f), State::Closed => None } }
}

pub(crate) static WEILAI_AUTH: Slot<WeiLaiAuth> = Slot::new();

pub enum Event {
    Open(Option<(String, String)>),
    ServerChanged,
    Offline,
    Close,
    SwitchMode(LoginMode),
    ToggleTotp,
    Submit,
    Refresh,
    SignOut(String),
    LoginFinished { session: u32, result: Result<Catalog, String> },
    RefreshFinished { session: u32, result: Result<Catalog, String> },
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
        Event::Open(endpoint) => {
            if auth.is_open() { return vec![]; }
            auth.seq = auth.seq.wrapping_add(1);
            auth.state = State::Open(Box::new(FormState::new(auth.seq, endpoint)));
            vec![Effect::Opened]
        }
        Event::ServerChanged => {
            auth.state = State::Closed;
            vec![Effect::Closed]
        }
        Event::Offline => {
            if let Some(f) = auth.form_mut() { f.phase = Phase::Failed("服务尚未连接，请连接后重试".into()); }
            vec![]
        }
        Event::Close => {
            if auth.form().is_some_and(|f| f.phase.busy()) || !auth.is_open() { return vec![]; }
            auth.state = State::Closed;
            vec![Effect::Closed]
        }
        Event::SwitchMode(mode) => {
            let Some(f) = auth.form_mut().filter(|f| !f.phase.busy() && f.mode != mode) else { return vec![] };
            f.mode = mode;
            f.phase = Phase::Idle;
            f.focus_active_field();
            vec![]
        }
        Event::ToggleTotp => {
            let Some(f) = auth.form_mut().filter(|f| !f.phase.busy()) else { return vec![] };
            f.show_totp = !f.show_totp;
            if f.show_totp {
                f.email.focused = false;
                f.password.focused = false;
                f.totp.focused = true;
            } else {
                f.totp = TextEdit::new("");
            }
            vec![]
        }
        Event::Submit => {
            let Some(f) = auth.form_mut().filter(|f| !f.phase.busy()) else { return vec![] };
            match f.mode {
                LoginMode::Password => {
                    let (email, password, totp) = (f.email.text.trim().to_owned(), f.password.text.clone(), f.totp.text.trim().to_owned());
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
            let Some(f) = auth.form_mut().filter(|f| !f.phase.busy()) else { return vec![] };
            f.phase = Phase::Refreshing;
            vec![Effect::RunRefresh { session: f.session }]
        }
        Event::SignOut(credential_id) => {
            let Some(f) = auth.form_mut().filter(|f| !f.phase.busy()) else { return vec![] };
            f.phase = Phase::SigningOut;
            vec![Effect::RunSignOut { session: f.session, credential_id }]
        }
        Event::LoginFinished { session, result } => {
            let Some(f) = auth.form_mut().filter(|f| f.session == session) else { return vec![] };
            match result {
                Ok(Catalog::Ready(description)) => {
                    auth.state = State::Closed;
                    vec![Effect::Closed, Effect::SyncCatalogs, Effect::ToastSuccess {
                        title: "已登录 WeiLai.Chat".into(),
                        description,
                    }]
                }
                Ok(Catalog::Incomplete(msg)) => {
                    f.forget_secrets();
                    f.phase = Phase::Incomplete(msg);
                    vec![Effect::SyncCatalogs]
                }
                Err(msg) => {
                    if f.mode == LoginMode::Password && msg.contains("两步验证") {
                        f.show_totp = true;
                        f.email.focused = false;
                        f.password.focused = false;
                        f.totp = TextEdit::new("");
                        f.totp.focused = true;
                    }
                    f.phase = Phase::Failed(msg);
                    vec![Effect::SyncCatalogs]
                }
            }
        }
        Event::RefreshFinished { session, result } => {
            let Some(f) = auth.form_mut().filter(|f| f.session == session) else { return vec![] };
            match result {
                Ok(Catalog::Ready(description)) => {
                    f.phase = Phase::Idle;
                    vec![Effect::SyncCatalogs, Effect::ToastSuccess {
                        title: "已刷新 WeiLai.Chat 模型".into(),
                        description,
                    }]
                }
                Ok(Catalog::Incomplete(msg)) => { f.phase = Phase::Incomplete(msg); vec![Effect::SyncCatalogs] }
                Err(msg) => { f.phase = Phase::Failed(msg); vec![Effect::SyncCatalogs] }
            }
        }
        Event::SignOutFinished { session, result } => {
            let Some(f) = auth.form_mut().filter(|f| f.session == session) else { return vec![] };
            match result {
                Ok(()) => {
                    f.reset_after_sign_out();
                    vec![Effect::SyncCatalogs, Effect::ToastSuccess {
                        title: "已退出 WeiLai.Chat".into(),
                        description: "可以重新使用邮箱密码或 API Key 登录".into(),
                    }]
                }
                Err(msg) => { f.phase = Phase::Failed(msg); vec![] }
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

impl AccountInfo {
    fn display_name(&self) -> String {
        if !self.label.trim().is_empty() {
            self.label.trim().to_owned()
        } else if self.method == "key" {
            "API Key 账号".to_owned()
        } else {
            "WeiLai.Chat".to_owned()
        }
    }

    fn avatar_initial(&self) -> String {
        self.label.trim().chars().next()
            .filter(|c| c.is_ascii_alphabetic())
            .map_or_else(|| "W".to_owned(), |c| c.to_ascii_uppercase().to_string())
    }

    fn method_tag(&self) -> &'static str {
        if self.method == "key" { "API Key" } else { "账号登录" }
    }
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
    if raw.contains("人机验证") || lower.contains("turnstile_verification_failed") || lower.contains("captcha_verification_failed") {
        return "网站要求人机验证，请改用 API Key 登录或联系站点管理员".into();
    }
    if raw.contains("邮箱格式") || lower.contains("invalid_email") {
        return "请检查邮箱格式".into();
    }
    if raw.contains("两步验证") || lower.contains("2fa") || lower.contains("totp") {
        return "请填写当前有效的 6 位两步验证码".into();
    }
    if raw.contains("过于频繁") || lower.contains("429") {
        return "请求过于频繁，请稍后重试".into();
    }
    if raw.contains("邮箱或密码错误") || lower.contains("invalid email or password") || lower.contains("invalid credentials")
        || lower.contains("invalid_credentials") {
        return "邮箱或密码错误，请检查后重试".into();
    }
    if raw.contains("超时") || raw.contains("无法连接") || lower.contains("connection refused")
        || lower.contains("failed to connect") || lower.contains("timed out") || lower.contains("timeout") {
        return "无法连接到 WeiLai.Chat 或本地服务，请检查网络后重试".into();
    }
    if lower.contains("not found") && lower.contains("weilai-chat") {
        return "WeiLai.Chat 插件尚未加载完成，请稍后重试".into();
    }
    if raw.contains("登录未获授权") || lower.contains("401") || lower.contains("403") {
        return "登录未获授权，请检查凭据和账号状态".into();
    }
    // The server's raw error may echo an API key or an OAuth answer.
    "WeiLai.Chat 请求失败，请检查凭据和服务状态后重试".into()
}

// Credentials and a usable inventory have separate outcomes. Older plugins returned
// only status, so never infer a count or a successful group sync from an empty response.
async fn refresh_weilai(srv: &Server, dir: Option<&str>, prefix: &str) -> Result<Catalog, String> {
    let path = format!("/api/rpc/rune.weilai-chat/refresh{}", location_query(dir));
    // The plugin has a 35s budget for paginated accounts and group catalogs.
    let reply = match srv.write_with_timeout("POST", &path, Some(json!({ "input": {} })), Duration::from_secs(45)).await {
        Ok(reply) => reply,
        Err(err) => {
            let detail = err.to_string().to_ascii_lowercase();
            let reason = if detail.contains("timed out") || detail.contains("timeout") { "模型同步超时" } else { "模型同步请求失败" };
            return Ok(Catalog::Incomplete(format!("{prefix}{reason}，请重新刷新")));
        }
    };
    let output = &reply["output"];
    let message = output["message"].as_str().filter(|m| !m.is_empty());
    let reason = output["reason"].as_str();
    match output["status"].as_str() {
        Some("needs_auth") => Err("当前凭据无效或无权限，请重新登录".into()),
        Some("ready") if reason != Some("partial") && output["modelCount"].as_u64() != Some(0) => {
            Ok(Catalog::Ready(message.unwrap_or("服务已响应，请在模型选择器中确认可用模型").to_owned()))
        }
        _ if reason == Some("changed") => Ok(Catalog::Incomplete("登录凭据已变更，请刷新当前账号".to_owned())),
        _ => Ok(Catalog::Incomplete(format!("{prefix}{}", message.unwrap_or("暂时无法获取模型列表，请重新刷新")))),
    }
}

async fn run_password_login(srv: &Server, dir: Option<&str>, email: &str, password: &str, totp: &str) -> Result<Catalog, String> {
    let answer = json!({ "email": email, "password": password, "totp": totp });
    let auth = srv.oauth_connect(PROVIDER_ID, dir, ACCOUNT_METHOD, Some(&answer)).await.map_err(|e| friendly_error(&e))?;
    // Only a completed attempt means the credential was saved. Follow the
    // terminal status like packages/app/src/providers/connect/controller.ts.
    for _ in 0..50 {
        match srv.oauth_status(PROVIDER_ID, &auth.attempt, dir).await {
            Ok(AttemptStatus::Complete) => return refresh_weilai(srv, dir, "账号已登录，").await,
            Ok(AttemptStatus::Failed(msg)) => return Err(friendly_error(&msg)),
            Ok(AttemptStatus::Expired) => return Err("登录已过期，请重试".into()),
            Ok(AttemptStatus::Pending(_)) => opencode_kit::async_task::sleep_async(Duration::from_millis(100)).await,
            Err(e) => {
                drop(srv.oauth_cancel(PROVIDER_ID, &auth.attempt, dir).await);
                return Err(friendly_error(&e));
            }
        }
    }
    drop(srv.oauth_cancel(PROVIDER_ID, &auth.attempt, dir).await);
    Err("等待登录确认超时，请重试".into())
}

async fn run_api_key_login(srv: &Server, dir: Option<&str>, key: &str) -> Result<Catalog, String> {
    srv.connect_key(PROVIDER_ID, dir, key, None).await.map_err(|e| friendly_error(&e))?;
    refresh_weilai(srv, dir, "API Key 已保存，").await
}

async fn run_refresh(srv: &Server, dir: Option<&str>) -> Result<Catalog, String> {
    refresh_weilai(srv, dir, "").await
}

async fn run_sign_out(srv: &Server, dir: Option<&str>, credential_id: &str) -> Result<(), String> {
    srv.credential_remove(credential_id).await.map_err(|e| friendly_error(&e))?;
    // Invalidate the plugin catalog after removal. Losing the last credential can
    // itself yield needs_auth, which must not turn a completed sign-out into a failure.
    drop(refresh_weilai(srv, dir, "").await);
    Ok(())
}

pub fn dispatch(s: &mut App, event: Event, tx: &mut Tx) {
    let form = s.kernel.slots.untracked(&WEILAI_AUTH).form();
    let reply = match &event {
        Event::LoginFinished { session, .. } | Event::RefreshFinished { session, .. } | Event::SignOutFinished { session, .. } => Some(*session),
        _ => None,
    };
    if reply.is_some_and(|id| form.is_none_or(|f| f.session != id)) { return; }
    // A parked server's job runs with its own checkout, even when the user is
    // looking at a different server. Do not apply it to a window-wide dialog.
    let event = if form.is_some_and(|f| !f.matches(s))
        || (reply.is_some() && crate::servers::runtime::desired(s) != *crate::servers::runtime::active(s))
    {
        Event::ServerChanged
    } else if matches!(event, Event::Submit | Event::Refresh | Event::SignOut(_)) && s.live_server_ref().is_none() {
        Event::Offline
    } else { event };
    if matches!(event, Event::Submit) && active_account(s).is_some_and(|a| !a.needs_auth) {
        return;
    }
    let effects = step(s.kernel.slots.get_mut(&WEILAI_AUTH), event);
    if s.kernel.slots.untracked(&WEILAI_AUTH).form().is_some_and(|f| matches!(f.phase, Phase::Failed(_) | Phase::Incomplete(_))) {
        tx.scroll_to_bottom_instant("weilai-auth-scroll");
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
            Effect::RunPassword { session, email, password, totp } => {
                let dir = active_dir(s);
                s.job_async(move |srv| async move {
                    let result = run_password_login(&srv, dir.as_deref(), &email, &password, &totp).await;
                    Box::new(move |s: &mut App, tx: &mut Tx| dispatch(s, Event::LoginFinished { session, result }, tx)) as Apply
                });
            }
            Effect::RunApiKey { session, key } => {
                let dir = active_dir(s);
                s.job_async(move |srv| async move {
                    let result = run_api_key_login(&srv, dir.as_deref(), &key).await;
                    Box::new(move |s: &mut App, tx: &mut Tx| dispatch(s, Event::LoginFinished { session, result }, tx)) as Apply
                });
            }
            Effect::RunRefresh { session } => {
                let dir = active_dir(s);
                s.job_async(move |srv| async move {
                    let result = run_refresh(&srv, dir.as_deref()).await;
                    Box::new(move |s: &mut App, tx: &mut Tx| dispatch(s, Event::RefreshFinished { session, result }, tx)) as Apply
                });
            }
            Effect::RunSignOut { session, credential_id } => {
                let dir = active_dir(s);
                s.job_async(move |srv| async move {
                    let result = run_sign_out(&srv, dir.as_deref(), &credential_id).await;
                    Box::new(move |s: &mut App, tx: &mut Tx| dispatch(s, Event::SignOutFinished { session, result }, tx)) as Apply
                });
            }
            Effect::ToastSuccess { title, description } => crate::status_toast::succeed(s, title, description),
            Effect::SyncCatalogs => {
                let dir = active_dir(s);
                s.sync_catalogs(None);
                if let Some(d) = dir { s.sync_catalogs(Some(d)); }
                if *s.route == crate::Route::ImageGen {
                    crate::surfaces::image_gen::source::refresh(s, tx);
                }
            }
        }
    }
}

impl App {
    pub fn open_weilai_auth(&mut self, tx: &mut Tx) {
        let endpoint = self.live_server_ref().map(|srv| (srv.project_scope().to_owned(), srv.base.clone()));
        dispatch(self, Event::Open(endpoint), tx);
    }
}

pub fn close(s: &mut App, tx: &mut Tx) { dispatch(s, Event::Close, tx); }

pub fn key(s: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if !s.kernel.slots.get(&WEILAI_AUTH).is_open() { return false; }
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
        Some(acc) if acc.needs_auth => (acc.display_name(), "WeiLai.Chat · 需重新登录", Some(p.danger)),
        Some(acc) => (acc.display_name(), "WeiLai.Chat · 已登录", Some(p.success)),
        None => ("登录 WeiLai.Chat".to_owned(), "邮箱密码 / API Key", None),
    };
    let badge = el().key("weilai-auth-badge").size(26.0, 26.0).radius(6.0).fill(p.layer2).center()
        .child(text("W").font(BADGE_STYLE).color(p.accent))
        .children(dot_color.map(|c| el().key("weilai-auth-dot").absolute(19.0, 19.0).size(7.0, 7.0).radius(3.5).fill(c)));
    let sub_color = if account.as_ref().is_some_and(|a| a.needs_auth) { p.danger } else { p.faint };
    let info = col().grow(1.0).shrink().min_w(0.0).gap(1.0)
        .child(text(title.clone()).font(TextStyle::new(13.0, 530.0).lh(16.0)).color(p.text).truncate())
        .child(text(subtitle).font(CAPTION_STYLE).color(sub_color).truncate());
    row().key("sidebar-weilai-auth").role("button").label(title).w_full().h(42.0).px(8.0).gap(10.0)
        .center_y().radius(8.0).focus_inset(p).hover(p.hover).press(p.pressed)
        .on_press(|s: &mut App, tx: &mut Tx| s.open_weilai_auth(tx))
        .child(badge).child(info).child(icon(&ic::CHEVRON_RIGHT, 14.0).color(p.icon_muted))
}

fn brand_mark(p: &Pal) -> El {
    el().key("weilai-auth-brand").size(28.0, 28.0).radius(8.0).fill(p.layer2)
        .border(1.0, p.border_muted).border_layout().center()
        .child(text("W").font(BRAND_STYLE).color(p.accent))
}

fn error_box(p: &Pal, msg: &str) -> El {
    row().key("weilai-auth-error").role("alert").w_full().px(12.0).py(10.0).radius(8.0)
        .fill(p.danger.alpha(0.08)).border(1.0, p.danger.alpha(0.45)).border_layout()
        .child(text(msg.to_owned()).font(BODY).color(p.danger).wrap())
}

fn mode_tab(p: &Pal, key: &'static str, label: &'static str, active: bool, mode: LoginMode, disabled: bool) -> El {
    let mut r = row().key(key).role("tab").label(label).grow(1.0).h(32.0).px(12.0).center().radius(6.5).focus_inset(p)
        .child(text(label).font(TAB_STYLE).color(if active { p.text } else { p.muted }));
    if active {
        r = r.fill(p.bg_base).border(1.0, p.border).border_layout();
    } else if !disabled {
        r = r.hover(p.hover).press(p.pressed).on_press(move |s: &mut App, tx: &mut Tx| dispatch(s, Event::SwitchMode(mode), tx));
    }
    r
}

fn signed_in_card(p: &Pal, acc: &AccountInfo, busy: bool, refreshing: bool) -> El {
    let k = &kit(p);
    let avatar = el().key("weilai-auth-avatar").size(36.0, 36.0).radius(18.0).fill(p.layer2)
        .border(1.0, p.border_muted).border_layout().center()
        .child(text(acc.avatar_initial()).font(AVATAR_STYLE).color(p.accent))
        .child(
            el().key("weilai-auth-avatar-dot").absolute(25.0, 25.0).size(10.0, 10.0).radius(5.0)
                .fill(p.success).border(2.0, p.layer1).border_layout(),
        );
    let tag = row().key("weilai-auth-method-tag").h(20.0).px(7.0).center().radius(10.0)
        .fill(p.layer2).border(1.0, p.border_muted).border_layout()
        .child(text(acc.method_tag()).font(TAG_STYLE).color(p.muted));
    let online = row().key("weilai-auth-online").gap(5.0).center_y()
        .child(el().size(6.0, 6.0).radius(3.0).fill(p.success))
        .child(text("已连接").font(CAPTION_STYLE).color(p.success));
    let refresh_btn = button(if refreshing { "刷新中…" } else { "刷新模型" }, ButtonVariant::Ghost)
        .disabled(busy).on_press(|s: &mut App, tx: &mut Tx| dispatch(s, Event::Refresh, tx))
        .build(k).key("weilai-auth-refresh").busy(refreshing);
    let top_row = row().w_full().gap(12.0).center_y()
        .child(avatar)
        .child(
            col().grow(1.0).shrink().min_w(0.0).gap(4.0)
                .child(text(acc.display_name()).font(ACCOUNT_TITLE_STYLE).color(p.text).truncate())
                .child(row().gap(8.0).center_y().child(tag).child(online)),
        )
        .child(refresh_btn);
    col().key("weilai-auth-account").w_full().padding(16.0).gap(12.0).radius(12.0)
        .fill(p.layer1).border(1.0, p.border_muted).border_layout()
        .child(top_row)
        .child(el().w_full().h(1.0).fill(p.border_muted))
        .child(text("可在输入框底部模型选择器直接切换分组与模型；若模型有更新，可点击右侧「刷新模型」。").font(CAPTION_STYLE).color(p.muted).wrap())
}

fn expired_banner(p: &Pal, acc: &AccountInfo, busy: bool, signing_out: bool) -> El {
    let k = &kit(p);
    let cred_id = acc.credential_id.clone();
    let signout_btn = button(if signing_out { "退出中…" } else { "退出登录" }, ButtonVariant::Ghost)
        .disabled(busy).on_press(move |s: &mut App, tx: &mut Tx| dispatch(s, Event::SignOut(cred_id.clone()), tx))
        .build(k).key("weilai-auth-signout").busy(signing_out);
    row().key("weilai-auth-expired").w_full().px(12.0).py(10.0).gap(10.0).center_y().radius(10.0)
        .fill(p.danger.alpha(0.08)).border(1.0, p.danger.alpha(0.45)).border_layout()
        .child(el().size(8.0, 8.0).radius(4.0).fill(p.danger))
        .child(
            col().grow(1.0).shrink().min_w(0.0).gap(2.0)
                .child(text(acc.display_name()).font(LABEL_STYLE).color(p.text).truncate())
                .child(text("当前登录已失效，请重新登录").font(CAPTION_STYLE).color(p.danger).truncate()),
        )
        .child(signout_btn)
}

#[allow(clippy::too_many_arguments)]
fn labeled_input(
    p: &Pal,
    key: &'static str,
    title: &'static str,
    placeholder: &'static str,
    edit: &TextEdit,
    secure: bool,
    busy: bool,
    field: fn(&mut FormState) -> &mut TextEdit,
) -> El {
    let k = &kit(p);
    let mut input = TextInput::new(edit).large().spellcheck(false).disabled(busy)
        .placeholder(placeholder).label(title).width(None)
        .on_edit_opt(move |s: &mut App| s.kernel.slots.get_mut(&WEILAI_AUTH).form_mut().map(field))
        .on_submit(|s: &mut App, tx: &mut Tx| dispatch(s, Event::Submit, tx));
    if secure { input = input.secure(); }
    col().w_full().gap(6.0).child(text(title).font(LABEL_STYLE).color(p.text)).child(input.build(k).key(key))
}

fn login_form(p: &Pal, f: &FormState, busy: bool) -> El {
    let k = &kit(p);
    let tabs = row().key("weilai-auth-tabs").w_full().padding(3.0).gap(4.0).radius(9.0).fill(p.layer2)
        .child(mode_tab(p, "weilai-tab-password", "邮箱密码登录", f.mode == LoginMode::Password, LoginMode::Password, busy))
        .child(mode_tab(p, "weilai-tab-apikey", "API Key 登录", f.mode == LoginMode::ApiKey, LoginMode::ApiKey, busy));
    let fields = match f.mode {
        LoginMode::Password => {
            let totp_toggle = button(if f.show_totp { "隐藏两步验证码" } else { "已开启两步验证？填写验证码" }, ButtonVariant::Ghost)
                .disabled(busy).on_press(|s: &mut App, tx: &mut Tx| dispatch(s, Event::ToggleTotp, tx))
                .build(k).key("weilai-totp-toggle");
            let mut body = col().key("weilai-password-form").w_full().gap(12.0)
                .child(labeled_input(p, "weilai-email", "邮箱", "name@example.com", &f.email, false, busy, |f| &mut f.email))
                .child(labeled_input(p, "weilai-password", "密码", "输入 WeiLai.Chat 账号密码", &f.password, true, busy, |f| &mut f.password));
            if f.show_totp {
                body = body.child(labeled_input(p, "weilai-totp", "两步验证码（选填）", "6 位动态验证码", &f.totp, true, busy, |f| &mut f.totp));
            }
            body.child(row().w_full().child(totp_toggle))
        }
        LoginMode::ApiKey => {
            let hint_box = row().w_full().px(12.0).py(10.0).radius(8.0).fill(p.layer1)
                .border(1.0, p.border_muted).border_layout()
                .child(text("可在 WeiLai.Chat 网页端的「API 密钥」页面创建并复制 Key。").font(CAPTION_STYLE).color(p.muted).wrap());
            col().key("weilai-apikey-form").w_full().gap(12.0)
                .child(labeled_input(p, "weilai-apikey", "API Key", "sk-...", &f.api_key, true, busy, |f| &mut f.api_key))
                .child(hint_box)
        }
    };
    col().key("weilai-auth-login-section").w_full().gap(14.0).child(tabs).child(fields)
}

pub fn view(s: &App, p: &Pal, cx: &Cx<App>) -> Vec<El> {
    let Some(f) = s.kernel.slots.get(&WEILAI_AUTH).form() else { return vec![] };
    let k = &kit(p);
    let account = active_account(s);
    let signed_in = account.as_ref().filter(|a| !a.needs_auth);
    let busy = f.phase.busy();
    let (submitting, refreshing, signing_out) = (
        matches!(f.phase, Phase::Submitting),
        matches!(f.phase, Phase::Refreshing),
        matches!(f.phase, Phase::SigningOut),
    );
    let error = match &f.phase { Phase::Failed(msg) => Some(msg.as_str()), _ => None };
    let (title_text, subtitle_text) = if signed_in.is_some() {
        ("WeiLai.Chat 账号", "已连接账号，可在底部选择器切换分组与模型")
    } else {
        ("登录 WeiLai.Chat", "使用邮箱密码获取账号分组与全部模型，或直接使用 API Key 登录")
    };

    let close_btn = dialog_close_button(p, "weilai-auth-close").on_press(|s: &mut App, tx: &mut Tx| {
        close(s, tx);
        tx.animated();
    });
    let header = row().key("weilai-auth-header").w_full().pt(18.0).px(20.0).pb(12.0).gap(12.0)
        .child(brand_mark(p))
        .child(
            col().grow(1.0).shrink().min_w(0.0).gap(2.0)
                .child(text(title_text).font(TITLE).color(p.text))
                .child(text(subtitle_text).font(BODY).color(p.muted).wrap()),
        )
        .child(close_btn.mr(-2.0));

    let mut content = col().key("weilai-auth-body").w_full().px(20.0).pt(4.0).pb(16.0).gap(14.0);
    if let Some(acc) = signed_in {
        content = content.child(signed_in_card(p, acc, busy, refreshing));
    } else {
        if let Some(acc) = &account {
            content = content.child(expired_banner(p, acc, busy, signing_out));
        }
        content = content.child(login_form(p, f, busy));
    }
    if let Some(msg) = error {
        content = content.child(error_box(p, msg));
    }
    if let Phase::Incomplete(msg) = &f.phase {
        content = content.child(text(msg.clone()).key("weilai-auth-catalog-warning").role("alert").font(BODY).color(p.warning).wrap());
        if signed_in.is_none() {
            content = content.child(button("刷新模型", ButtonVariant::Ghost).disabled(busy)
                .on_press(|s: &mut App, tx: &mut Tx| dispatch(s, Event::Refresh, tx)).build(k).key("weilai-auth-refresh"));
        }
    }

    let (site_label, site_url) = if signed_in.is_none() && f.mode == LoginMode::ApiKey {
        ("获取 API Key", WEILAI_KEYS_URL)
    } else {
        ("打开 WeiLai.Chat", WEILAI_HOME_URL)
    };
    let site_btn = button(site_label, ButtonVariant::Ghost)
        .on_press(move |_: &mut App, tx: &mut Tx| { let _ = crate::open_in::open_external(tx, site_url); })
        .build(k).key("weilai-open-site");
    let cancel_btn = button(if signed_in.is_some() { "关闭" } else { "取消" }, ButtonVariant::Ghost)
        .disabled(busy)
        .on_press(|s: &mut App, tx: &mut Tx| { close(s, tx); tx.animated(); })
        .build(k).key("weilai-cancel");
    let primary_btn = if let Some(acc) = signed_in {
        let cred_id = acc.credential_id.clone();
        button(if signing_out { "退出中…" } else { "退出登录" }, ButtonVariant::Danger)
            .disabled(busy)
            .on_press(move |s: &mut App, tx: &mut Tx| dispatch(s, Event::SignOut(cred_id.clone()), tx))
            .build(k).key("weilai-auth-signout").busy(signing_out)
    } else {
        let submit_label = match (f.mode, submitting) {
            (LoginMode::Password, true) => "正在登录…",
            (LoginMode::Password, false) => "登录",
            (LoginMode::ApiKey, true) => "正在验证…",
            (LoginMode::ApiKey, false) => "使用 API Key 登录",
        };
        button(submit_label, ButtonVariant::Submit)
            .disabled(busy)
            .on_press(|s: &mut App, tx: &mut Tx| dispatch(s, Event::Submit, tx))
            .build(k).key("weilai-submit").busy(submitting)
    };

    let footer = col().key("weilai-auth-footer-wrap").w_full()
        .child(el().w_full().h(1.0).fill(p.border_muted))
        .child(
            row().key("weilai-auth-footer").w_full().px(20.0).py(14.0).gap(8.0).center_y()
                .child(site_btn).child(spacer()).child(cancel_btn).child(primary_btn),
        );

    let card = dialog_card(p, DialogKind::Form).key("weilai-auth-card").role("dialog").label(title_text).clip_soft(0.0)
        .modal_tx(true, move |s: &mut App, tx: &mut Tx| { if !busy { close(s, tx); tx.animated(); } })
        .child(header)
        .child(opencode_ui::scroller::scroller("weilai-auth-scroll").build::<App>(p, col().w_full().min_h(0.0).shrink(), content))
        .child(footer);

    sized_modal("weilai-auth-dialog", p, DialogSize::Normal, Fit::Content, dialog_window(cx, s.effective_zoom()), card)
}

pub struct WeiLaiAuthFeature;

impl Feature<App> for WeiLaiAuthFeature {
    fn id(&self) -> &'static str { "feature.weilai_auth" }

    fn register(&self, builder: &mut KernelBuilder<App>) {
        builder.register_slot(&WEILAI_AUTH);
        builder.schedule(crate::tick::stage::REACT_STATUS, "weilai_auth.server", |s, _, tx| {
            if s.kernel.slots.untracked(&WEILAI_AUTH).form().is_none_or(|f| f.matches(s)) { return false; }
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
