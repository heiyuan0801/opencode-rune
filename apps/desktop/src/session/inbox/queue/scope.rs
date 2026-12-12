//! Queue callbacks run on the originating server even while another one is
//! visible. A session ID and a queue attempt are only unique on that server.
use std::collections::HashMap;
use std::ops::{Deref, DerefMut};

use opencode_kernel::Slot;
use opencode_kit::servers::ServerKey;

use super::{QueueOrigin, machine};
use crate::servers::runtime;
use crate::{App, Route};

pub(super) static EDITOR: Slot<Option<(ServerKey, String)>> = Slot::new();

pub(super) fn mark(s: &mut App, session: &str, shown: bool) {
    let server = runtime::active(s).clone();
    if shown {
        *s.kernel.slots.get_mut(&EDITOR) = Some((server, session.to_owned()));
    } else if s.kernel.slots.untracked(&EDITOR).as_ref().is_some_and(|(key, id)| key == &server && id == session) {
        *s.kernel.slots.get_mut(&EDITOR) = None;
    }
}

/// show_draft runs after checkout. Park the visible editor against the
/// server that loaded it, even if the next page belongs to another server.
pub(super) fn park_editor(s: &mut App, session: &str) {
    let Some((key, id)) = s.kernel.slots.untracked(&EDITOR) else { return };
    if id != session { return; }
    let key = key.clone();
    runtime::with_server(s, &key, |s| super::park_edit(s, session));
}

/// When only the server changed, show_draft sees equal session IDs and skips
/// its normal park/resume. Do not let the old editor become a new prompt.
pub(super) fn check_editor(s: &mut App) -> bool {
    let Some((key, id)) = s.kernel.slots.untracked(&EDITOR) else { return false };
    if runtime::active(s) == key || !visible(s) || s.active_session_id() != Some(id.as_str()) || !s.composer_holds(id) {
        return false;
    }
    let (key, id) = (key.clone(), id.clone());
    let detached = runtime::with_server(s, &key, |s| {
        let draft = super::edit::detach_editor(s, &id)?;
        Some((origin(s, &id), draft))
    });
    let Some(Some((origin, draft))) = detached else { return false };
    recover(s, origin, draft);
    super::resume_edit(s, &id);
    true
}

/// Existing slot readers use the checked-out server, just like session data.
/// Looking at a new server doesn't allocate a lane until the first mutation.
#[derive(Default)]
pub(crate) struct Scoped<T> {
    servers: HashMap<ServerKey, T>,
    empty: T,
}

impl<T> Deref for Scoped<T> {
    type Target = T;

    fn deref(&self) -> &T {
        self.servers.get(&runtime::current()).unwrap_or(&self.empty)
    }
}

impl<T: Default> DerefMut for Scoped<T> {
    fn deref_mut(&mut self) -> &mut T {
        self.servers.entry(runtime::current()).or_default()
    }
}

impl<'a, T> IntoIterator for &'a Scoped<T>
where
    &'a T: IntoIterator,
{
    type Item = <&'a T as IntoIterator>::Item;
    type IntoIter = <&'a T as IntoIterator>::IntoIter;

    fn into_iter(self) -> Self::IntoIter {
        self.deref().into_iter()
    }
}

pub(super) fn origin(s: &App, session: &str) -> QueueOrigin {
    let server = runtime::active(s).clone();
    let directory = s.session_untracked(session).map(|i| i.directory.as_str().to_owned())
        .or_else(|| s.tabs.iter().find(|tab| tab.is(&server, session)).map(|t| t.directory.clone()))
        .unwrap_or_default();
    QueueOrigin { server, directory }
}

pub(super) fn visible(s: &App) -> bool {
    let active = runtime::active(s);
    match &*s.route {
        Route::Session { server, .. } => server == active,
        _ => runtime::desired(s) == *active,
    }
}

/// Parked composer drafts still use a bare session ID. Never address one
/// through that key while a different server might own the displayed draft.
pub(super) fn needs_tab(s: &App, session: &str) -> bool {
    !visible(s) || s.tabs.iter().any(|t| t.id == session && t.server != *runtime::active(s))
}

/// Make a real, persistent draft tab without focusing it. This leaves both the
/// visible composer and any previously parked draft intact and sends nothing.
pub(super) fn recover(s: &mut App, origin: QueueOrigin, draft: machine::Draft) {
    if draft.is_empty() && draft.context.is_empty() && draft.quotes.is_empty() {
        return;
    }
    let key = crate::tabs::draft_id();
    s.tabs.push(crate::tabs::Tab::draft(key.clone(), origin.directory).on(origin.server));
    super::park(s, key, draft);
    s.save_tabs();
    crate::status_toast::say(s, "队列内容已保存为独立草稿", "请在原服务的新草稿页核对，未自动发送。");
}
