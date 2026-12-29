//! WeiLai's local preview uses the same session-owned Chromium surface as
//! packages/gui-plugins/src/browser/panel.tsx. Users can subscribe to local file changes
//! and freeze real frames for editing.
mod capture;
mod dialog;
mod view;
mod watch;

use std::cell::Cell;

use browser_pane::{BrowserTab, ContextKind, PreviewSpec};
use browser_policy::preview::is_html_path;
use opencode_kernel::{KernelBuilder, Slot};
use opencode_servers::ServerKey;
use rune::{Tracked, Tx};
use url::{Host, Url};

use super::preview::PreviewTarget;
use crate::App;
use crate::panels::SessionPane;

pub(crate) use view::{toolbar, trigger};

/// Only one live project per window. Starting a different preview releases both the
/// subscription and the previous baseline, leaving the ordinary browser tab intact.
pub(crate) static LIVE: Slot<Option<Box<Session>>> = Slot::new();

pub(crate) struct Session {
    sid: String,
    server: ServerKey,
    root: String,
    tab: u64,
    source: Source,
    watch: watch::Watch,
    job: capture::Job,
    before: Option<Box<capture::Shot>>,
    checked: Cell<(u64, u64)>,
}

#[derive(PartialEq)]
enum Source {
    Html(String),
    Dev(url::Origin),
}

impl Source {
    fn of(tab: &BrowserTab, root: &str) -> Option<Self> {
        if let Some(PreviewSpec::Local { root: scope, document }) = &tab.preview_spec {
            return (scope == root && is_html_path(document) && browser_policy::is_file_scheme(&tab.url))
                .then(|| Self::Html(document.clone()));
        }
        if tab.preview.is_some() || !matches!(tab.context, ContextKind::Default) {
            return None;
        }
        dev_url(&tab.url).map(|url| Self::Dev(url.origin()))
    }
}

fn dev_url(raw: &str) -> Option<Url> {
    let url = Url::parse(raw).ok()?;
    if !matches!(url.scheme(), "http" | "https") || !url.username().is_empty() || url.password().is_some() {
        return None;
    }
    let loopback = match url.host()? {
        Host::Domain(name) => name == "localhost",
        Host::Ipv4(ip) => ip.is_loopback(),
        Host::Ipv6(ip) => ip.is_loopback(),
    };
    loopback.then_some(url)
}

/// Never let a remote, private, artifact or plugin-controlled page opt into a local watch.
fn candidate(tab: &BrowserTab) -> bool {
    !tab.prompts.agent_driven
        && (matches!(&tab.preview_spec, Some(PreviewSpec::Local { document, .. })
        if is_html_path(document) && browser_policy::is_file_scheme(&tab.url))
            || matches!(tab.context, ContextKind::Default) && tab.preview.is_none() && dev_url(&tab.url).is_some())
}

fn register_poll(app: &mut App, _: f64, tx: &mut Tx) -> bool {
    if dialog::reconcile(app) {
        return true;
    }
    let Some(session) = app.kernel.slots.untracked(&LIVE).as_deref() else { return false };
    let stamp = super::poll_fast::effective_browser_cell(app);
    let tab = session.tab;
    if session.checked.get() != stamp {
        if !bound(app, session) {
            close(app, tab);
            return true;
        }
        session.checked.set(stamp);
    }
    if !session.job.idle() {
        return capture::poll(app, tx);
    }
    if watch::may_reload(app, session, tx) {
        app.reload_browser_tab(tab, true, false);
        return true;
    }
    false
}

pub(super) fn register(builder: &mut KernelBuilder<App>) {
    builder.register_slot(&LIVE);
    dialog::register(builder);
    builder.schedule(crate::tick::stage::REACT_PANELS, "browser.live_preview", register_poll).after("browser.poll");
}

fn bound(app: &App, session: &Session) -> bool {
    let browser = Tracked::untracked(&app.workspace_panes.browser);
    browser.session_tabs.iter().any(|((server, sid), ids)| server == &session.server && sid == &session.sid && ids.contains(&session.tab))
        && browser
            .host
            .tab(session.tab)
            .is_some_and(|t| !t.prompts.agent_driven && Source::of(t, &session.root).as_ref() == Some(&session.source))
}

fn showing(app: &App, session: &Session) -> bool {
    app.active_session_id() == Some(session.sid.as_str())
        && crate::servers::runtime::active(app) == &session.server
        && !super::poll::is_browser_hard_hidden(app)
        && Tracked::untracked(&app.workspace_panes.browser).host.visible_tabs().contains(&session.tab)
        && app.side_tab_visible(&crate::panels::panel_key(super::PLUGIN, &session.tab.to_string()))
}

fn active(app: &App, tab: u64) -> bool {
    app.kernel.slots.untracked(&LIVE).as_deref().is_some_and(|session| {
        session.tab == tab
            && showing(app, session)
            && bound(app, session)
            && app.browser_file_roots(Some(&session.sid)).first() == Some(&session.root)
    })
}

/// The engine's normal reload can leave an isolated local document unchanged.
/// Reopen only the verified preview in its existing tab with a fresh grant.
/// HTTP dev servers keep their browsing context and ordinary reload behavior.
pub(super) fn reload(app: &mut App, tab: u64, in_place: bool) -> bool {
    let Some(session) = app.kernel.slots.untracked(&LIVE).as_ref().filter(|s| s.tab == tab) else { return false };
    let local = in_place && matches!(session.source, Source::Html(_)) && active(app, tab);
    if matches!(session.watch, watch::Watch::Dirty(_)) && let Some(s) = app.kernel.slots.get_mut(&LIVE) {
        drop(s.watch.step(watch::Event::Reloaded));
    }
    if !local { return false; }
    let Some(page) = app.workspace_panes.browser.host.tab(tab) else { return false };
    let Some(spec @ PreviewSpec::Local { root, document }) = &page.preview_spec else { return false };
    if page.residency().is_hibernated()
        || browser_policy::local_file_path(&page.url)
            .and_then(|path| browser_policy::preview::relative_to_root(&path, root))
            .as_deref() != Some(document.trim_start_matches('/'))
    {
        return false;
    }
    let (url, spec) = (page.url.clone(), spec.clone());
    let owner = app.active_session_id().map(str::to_owned);
    app.reopen_resolved_preview_tab(tab, owner.as_deref(), &url, spec);
    true
}

pub(super) fn close(app: &mut App, tab: u64) {
    if !app.kernel.slots.try_untracked(&LIVE).and_then(Option::as_ref).is_some_and(|s| s.tab == tab) {
        return;
    }
    if let Some(session) = app.kernel.slots.get_mut(&LIVE).take()
        && let Some(req) = session.job.pending_request()
    {
        app.workspace_panes.browser.host.cancel_cdp(req);
    }
    dialog::release(app);
}

fn bind(app: &mut App, tab: u64) -> Result<(), &'static str> {
    let sid = app.active_session_id().ok_or("请在已有会话中打开预览")?.to_owned();
    if app.browser_tab_owner(tab) != Some((crate::servers::runtime::active(app), sid.as_str())) {
        return Err("请在打开此页面的会话里启用预览");
    }
    let root = app.browser_file_roots(Some(&sid)).into_iter().next().ok_or("请先打开本地项目文件夹")?;
    let source = app
        .workspace_panes
        .browser
        .host
        .tab(tab)
        .filter(|tab| candidate(tab))
        .and_then(|tab| Source::of(tab, &root))
        .ok_or("仅支持当前项目的 HTML 或本机开发服务")?;
    if let Some(old) = app.kernel.slots.untracked(&LIVE).as_ref().map(|s| s.tab) {
        close(app, old);
    }
    let server = crate::servers::runtime::active(app).clone();
    *app.kernel.slots.get_mut(&LIVE) = Some(Box::new(Session {
        sid,
        server,
        root,
        tab,
        source,
        watch: watch::Watch::Off,
        job: capture::Job::default(),
        before: None,
        checked: Cell::default(),
    }));
    watch::start(app);
    Ok(())
}

fn open(app: &mut App, sid: &str, input: &str, tx: &mut Tx) -> Result<(), &'static str> {
    if app.active_session_id() != Some(sid) || app.browser_file_roots(Some(sid)).is_empty() {
        return Err("仅可预览当前会话所在的本地项目");
    }
    if !app.browser_plugin_ready() {
        return Err("请启用内置浏览器并展开窗口");
    }
    let raw = input.trim();
    if raw.is_empty() || raw.len() > 4096 || raw.chars().any(char::is_control) {
        return Err("请输入项目内的 HTML 文件路径或本机开发地址");
    }
    let address = if raw.starts_with("localhost:") || raw.starts_with("127.") || raw.starts_with("[::1]") {
        format!("http://{raw}")
    } else {
        raw.to_owned()
    };
    let pane = Some(SessionPane::Side);
    let tab = if let Some(url) = dev_url(&address) {
        app.show_pane_tab(tx, |s| s.open_new_browser_tab_for_session(Some(sid), url.as_str(), pane, false))
    } else {
        let target = if browser_policy::is_file_scheme(raw) {
            app.resolve_preview_target(Some(sid), raw, false)
        } else if std::path::Path::new(raw).is_absolute() {
            let file = Url::from_file_path(raw).map_err(|_| "请选择项目内的 HTML 文件")?;
            app.resolve_preview_target(Some(sid), file.as_str(), false)
        } else if is_html_path(raw) && !raw.contains("://") && !raw.starts_with(['/', '\\']) {
            app.resolve_workspace_file_target(sid, raw.strip_prefix("./").unwrap_or(raw), false)
        } else {
            return Err("仅支持项目 HTML 文件和 localhost、127.0.0.1 或 [::1] 地址");
        };
        let PreviewTarget::Preview { display_url, spec: spec @ PreviewSpec::Local { .. } } = target else {
            return Err("文件必须位于当前项目内，请检查路径");
        };
        if !matches!(&spec, PreviewSpec::Local { document, .. } if is_html_path(document)) {
            return Err("请选择 .html 或 .htm 文件");
        }
        if !app.browser_preview_supported() {
            return Err("当前浏览器引擎不支持隔离式 HTML 预览");
        }
        app.show_pane_tab(tx, |s| s.open_resolved_preview_tab(Some(sid), &display_url, spec, pane, false, None))
    };
    bind(app, tab)
}

pub(crate) fn estimated_bytes(app: &App) -> usize {
    let saved = app.kernel.slots.try_untracked(&LIVE).and_then(Option::as_deref).map_or(0, |s| {
        size_of::<Session>() + s.sid.capacity() + s.root.capacity() + s.before.as_ref().map_or(0, |frame| frame.bytes())
    });
    saved.saturating_add(dialog::estimated_bytes(app))
}
