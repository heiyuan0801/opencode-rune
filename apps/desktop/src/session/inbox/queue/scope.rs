//! Queue callbacks run on the originating server even while another one is
//! visible. A session ID and a queue attempt are only unique on that server.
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

pub(super) fn recover_removed(s: &mut App, key: &ServerKey, session: &str, edit: &machine::Edit) {
    let shown = s.kernel.slots.untracked(&EDITOR).as_ref().is_some_and(|(server, id)| server == key && id == session);
    let directory = s.tabs.iter().find(|t| t.is(key, session)).map(|t| t.directory.clone()).unwrap_or_default();
    if shown {
        *s.kernel.slots.get_mut(&EDITOR) = None;
    }
    let holds = shown && s.composer_holds(session);
    let draft = opencode_feature_inbox::queue::edit::removed_editor_draft(s, edit, holds);
    recover(s, QueueOrigin { server: key.clone(), directory }, draft);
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
