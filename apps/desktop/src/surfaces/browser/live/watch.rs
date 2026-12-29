//! A single, explicitly enabled project watch. The OS subscription and debounce wait both
//! live off the UI thread. A dropped lease stops even if the worker is still starting.
use std::path::{Component, Path};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, SyncSender};
use std::time::Duration;

use notify::{Config, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use rune::Tx;

use super::{LIVE, Session};
use crate::App;

const DEBOUNCE: Duration = Duration::from_millis(550);

#[derive(Default)]
pub(super) enum Watch {
    #[default]
    Off,
    Starting(Lease),
    Ready(Lease),
    Dirty(Lease),
    Failed,
}

pub(super) struct Lease {
    token: Arc<AtomicBool>,
    stop: SyncSender<Signal>,
}

impl Drop for Lease {
    fn drop(&mut self) {
        self.token.store(false, Ordering::Release);
        let _ = self.stop.try_send(Signal::Stop);
    }
}

#[derive(Clone, Copy)]
enum Signal {
    Change,
    Stop,
    Error,
}

pub(super) enum Event {
    Start(Lease),
    Armed,
    Saved,
    Reloaded,
    Failed,
    Pause,
}

impl Watch {
    fn owns(&self, token: &Arc<AtomicBool>) -> bool {
        match self {
            Self::Starting(w) | Self::Ready(w) | Self::Dirty(w) => Arc::ptr_eq(token, &w.token),
            _ => false,
        }
    }

    pub(super) fn enabled(&self) -> bool {
        !matches!(self, Self::Off | Self::Failed)
    }

    // Moving the previous lease out lets the caller release the watcher after the transition.
    pub(super) fn step(&mut self, event: Event) -> Option<Watch> {
        let old = std::mem::take(self);
        *self = match (old, event) {
            (old, Event::Start(lease)) => {
                *self = Self::Starting(lease);
                return Some(old);
            }
            (old, Event::Pause) => return Some(old),
            (old, Event::Failed) => {
                *self = Self::Failed;
                return Some(old);
            }
            (Self::Starting(w), Event::Armed) | (Self::Dirty(w), Event::Reloaded) => Self::Ready(w),
            (Self::Ready(w), Event::Saved) => Self::Dirty(w),
            (state, _) => state,
        };
        None
    }
}

fn relevant(root: &Path, path: &Path) -> bool {
    let Ok(relative) = path.strip_prefix(root) else { return false };
    if relative.components().any(|part| match part {
        Component::Normal(name) => name
            .to_str()
            .is_none_or(|n| n.starts_with('.') || matches!(n, "node_modules" | "target" | "vendor" | "__pycache__" | "coverage")),
        _ => true,
    }) {
        return false;
    }
    let Some(ext) = path.extension().and_then(|s| s.to_str()) else { return false };
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "html"
            | "htm"
            | "css"
            | "scss"
            | "sass"
            | "less"
            | "styl"
            | "pcss"
            | "js"
            | "jsx"
            | "ts"
            | "tsx"
            | "mjs"
            | "cjs"
            | "mts"
            | "cts"
            | "vue"
            | "svelte"
            | "astro"
            | "mdx"
            | "json"
            | "svg"
            | "png"
            | "jpg"
            | "jpeg"
            | "webp"
            | "gif"
            | "avif"
            | "woff"
            | "woff2"
            | "php"
            | "erb"
            | "ejs"
            | "twig"
            | "liquid"
            | "hbs"
            | "pug"
            | "wasm"
    )
}

#[derive(Default)]
enum Debounce {
    #[default]
    Quiet,
    Pending,
}

enum Effect {
    Wait,
    Emit,
    Exit,
    Failed,
}

fn step(state: &mut Debounce, event: Result<Signal, RecvTimeoutError>) -> Effect {
    match event {
        Ok(Signal::Change) => {
            *state = Debounce::Pending;
            Effect::Wait
        }
        Err(RecvTimeoutError::Timeout) => {
            *state = Debounce::Quiet;
            Effect::Emit
        }
        Ok(Signal::Error) => Effect::Failed,
        Ok(Signal::Stop) | Err(RecvTimeoutError::Disconnected) => Effect::Exit,
    }
}

pub(super) fn start(app: &mut App) {
    let Some(session) = app.kernel.slots.untracked(&LIVE).as_ref() else { return };
    let root = std::path::PathBuf::from(&session.root);
    let home = app.home_dir_opt().map(str::to_owned);
    let token = Arc::new(AtomicBool::new(true));
    let deliver = app.deliverer();
    let (sender, rx) = mpsc::sync_channel(1);
    let lease = Lease { token: token.clone(), stop: sender.clone() };
    let changed = move |event: Event| {
        let key = token.clone();
        deliver(Box::new(move |app: &mut App, tx: &mut Tx| {
            if !app.kernel.slots.untracked(&LIVE).as_ref().is_some_and(|s| s.watch.owns(&key)) {
                return;
            }
            if let Some(s) = app.kernel.slots.get_mut(&LIVE) {
                drop(s.watch.step(event));
            }
            tx.instant();
        }));
    };
    let active = lease.token.clone();
    let worker = std::thread::Builder::new().name("live-preview-watch".into()).spawn(move || {
        let filter_root = root.clone();
        let callback = move |res: notify::Result<notify::Event>| {
            let signal = match res {
                Ok(ev) if !matches!(ev.kind, EventKind::Access(_)) && ev.paths.iter().any(|p| relevant(&filter_root, p)) => {
                    Signal::Change
                }
                Err(_) => Signal::Error,
                _ => return,
            };
            let _ = sender.try_send(signal);
        };
        let config = Config::default().with_follow_symlinks(false);
        let Ok(mut watcher) = RecommendedWatcher::new(callback, config) else {
            changed(Event::Failed);
            return;
        };
        if !active.load(Ordering::Acquire) {
            return;
        }
        // The physical directory may have been replaced since the preview grant was pinned.
        if !root.to_str().is_some_and(|path| browser_policy::is_safe_local_workspace_root(path, home.as_deref()))
            || watcher.watch(&root, RecursiveMode::Recursive).is_err()
        {
            changed(Event::Failed);
            return;
        }
        changed(Event::Armed);
        let mut state = Debounce::Quiet;
        while active.load(Ordering::Acquire) {
            let event = match state {
                Debounce::Quiet => rx.recv().map_err(|_| RecvTimeoutError::Disconnected),
                Debounce::Pending => rx.recv_timeout(DEBOUNCE),
            };
            match step(&mut state, event) {
                Effect::Wait => {}
                Effect::Emit => changed(Event::Saved),
                Effect::Exit => break,
                Effect::Failed => {
                    changed(Event::Failed);
                    break;
                }
            }
        }
    });
    if let Some(s) = app.kernel.slots.get_mut(&LIVE) {
        drop(s.watch.step(if worker.is_ok() { Event::Start(lease) } else { Event::Failed }));
    }
}

pub(super) fn toggle(app: &mut App, tab: u64, tx: &mut Tx) {
    if !super::active(app, tab) {
        return;
    }
    let Some(s) = app.kernel.slots.get_mut(&LIVE) else { return };
    if s.watch.enabled() {
        drop(s.watch.step(Event::Pause));
    } else {
        start(app);
    }
    tx.instant();
}

pub(super) fn may_reload(app: &App, session: &Session, tx: &Tx) -> bool {
    if !matches!(session.watch, Watch::Dirty(_))
        || !session.job.idle()
        || !super::dialog::idle(app)
        || app.active_session_id() != Some(session.sid.as_str())
        || super::super::poll::is_browser_hard_hidden(app)
    {
        return false;
    }
    let browser = rune::Tracked::untracked(&app.workspace_panes.browser);
    let Some(tab) = browser.host.tab(session.tab) else { return false };
    if !browser.host.visible_tabs().contains(&session.tab)
        || tab.loading
        || tab.inspecting
        || tab.prompts.waiting_on_user()
        || browser.overlay.active_for(tab.id)
        || browser.host.popup_tab_id().is_some()
        || browser.active_app_reviews.borrow().contains_key(&tab.id)
    {
        return false;
    }
    // An editor on the page keeps its typed text until the person leaves the page or explicitly reloads.
    let ime = browser.host.surface_ime_stamp("browser-surface", tab.id);
    if tx.focused() == Some("browser-surface") && tab.prompts.doc.document_input || ime.focused && ime.rect.is_some() {
        return false;
    }
    super::active(app, session.tab)
}
