//! The "Removed from queue" toast's Undo: the prompt goes back into the queue where it was, as
//! the server held it (its words, files, mentions and metadata), not into the composer.

use std::sync::{Arc, OnceLock};

use opencode_kit::client::rewrite::{Progress, RestoreStatus};
use opencode_kit::client::{Prompt, Server, message_id};
use opencode_kit::model::{self, Attachment, Delivery, InboxItem, InboxRead};
use opencode_kit::servers::ServerKey;
use opencode_kit::wire_error::WireError;
use serde_json::Value;

use super::QueueHost;
use super::machine::Effect;
use super::run::{Listing, QueueJob, QueueReply};
use crate::send_failed::{self, SendFailedHost};

#[derive(Clone, Debug)]
pub struct QueueOrigin {
    pub server: ServerKey,
    pub directory: String,
}

/// A prompt taken out of the queue, kept for as long as its toast offers it back.
#[derive(Clone, Debug)]
pub struct Removed {
    pub origin: QueueOrigin,
    pub text: String,
    pub files: Vec<Attachment>,
    pub delivery: Delivery,
    /// Its payload as the server held it; None for one it never listed (a fixture's).
    pub payload: Option<Value>,
    /// Its place among the queued prompts.
    pub at: usize,
}

impl Removed {
    pub fn into_draft(self) -> super::edit::Draft {
        let metadata = self.payload.as_ref().and_then(|p| p.get("metadata"));
        let paths = metadata.and_then(opencode_kit::mention::path_attachments).unwrap_or_default();
        let quotes = metadata.and_then(opencode_kit::quote::parse_metadata).map(|(_, comments)| comments).unwrap_or_default();
        super::edit::Draft::returned(self.text, self.files, paths, quotes)
    }
}

/// One entry per Undo in the shared outbox, including overlapping Undos in sibling windows.
pub(crate) struct RestoreFence {
    pub(crate) session: String,
    finished: OnceLock<Vec<String>>,
}

impl RestoreFence {
    pub(crate) fn ready(&self) -> bool { self.finished.get().is_some() }
}

/// Travels from the job to its UI reply. Even if either is discarded, the outbox
/// gets every cancellation confirmed so far before it can retry this session.
pub struct RestoreGuard {
    fence: Arc<RestoreFence>,
    hidden: Vec<String>,
}

impl Drop for RestoreGuard {
    fn drop(&mut self) {
        self.fence.finished.get_or_init(|| std::mem::take(&mut self.hidden));
    }
}

pub(crate) fn retire_restores(host: &mut dyn SendFailedHost) -> bool {
    let mut changed = false;
    while let Some(index) = host.unsent_untracked().restores.iter().position(|r| r.ready()) {
        let fence = Arc::clone(&host.unsent_untracked().restores[index]);
        let Some(hidden) = fence.finished.get() else { break };
        for id in hidden {
            send_failed::drop_cancelled(host, &fence.session, id);
        }
        host.unsent_mut().restores.swap_remove(index);
        changed = true;
    }
    changed
}

/// Off-thread re-admission of a [`Removed`] prompt, run with [`execute_restore`].
pub struct RestoreTask {
    session: String,
    id: String,
    removed: Removed,
    read: InboxRead,
    guard: RestoreGuard,
}

/// Undo on a removed prompt's toast.
pub fn unwithdraw(host: &mut dyn QueueHost, session: &str, removed: Removed) {
    if host.queue_origin(session).server != removed.origin.server {
        return host.preserve_queue_copy(removed.origin.clone(), removed.into_draft());
    }
    // With no turn running a queued prompt would go now, which isn't what was removed.
    if !host.queue_can_wait(session) {
        return to_composer(host, session, removed, opencode_i18n::t!("rune.queue.restoredToComposer"), "");
    }
    let id = message_id();
    let item = InboxItem { id: id.clone(), text: removed.text.clone(), delivery: removed.delivery, files: removed.files.clone() };
    model::set_user_files(&id, removed.files.clone());
    put_back(host, session, item, removed.at);
    host.on_peer_touch();
    if host.is_fixture() {
        return;
    }
    if !host.can_write() {
        apply_restored(host, session, &id, Err(None), false, removed);
        return;
    }
    let read = host.inboxes_mut().entry(session.to_owned()).or_default().begin_background_read();
    let fence = Arc::new(RestoreFence { session: session.to_owned(), finished: OnceLock::new() });
    if let Some(sf) = host.send_failed_mut() {
        sf.unsent_mut().restores.push(Arc::clone(&fence));
    }
    host.spawn_queue_job(QueueJob::Restore(RestoreTask {
        session: session.to_owned(),
        id,
        removed,
        read,
        guard: RestoreGuard { fence, hidden: Vec::new() },
    }));
}

/// Runs a [`RestoreTask`] against `srv` off the UI thread.
pub fn execute_restore(srv: &Server, task: RestoreTask) -> QueueReply {
    let RestoreTask { session, id, removed, read, mut guard } = task;
    let body = match &removed.payload {
        Some(payload) => opencode_kit::client::rewrite::readmission(&session, payload, removed.delivery.as_str()),
        None => {
            let prompt = Prompt { text: removed.text.clone(), files: opencode_kit::prompt::attachment_inputs(&removed.files), ..Default::default() };
            let mut body = prompt.body();
            body["delivery"] = removed.delivery.as_str().into();
            if removed.delivery == Delivery::Queue {
                body["resume"] = false.into();
            }
            body
        }
    };
    let result = srv.restore_queued_with_progress(&session, &id, &body, removed.at, &mut |progress| {
        if let Progress::Hidden(id) = progress {
            guard.hidden.push(id);
        }
    });
    let listed = Listing::fetch(srv, &session, read);
    QueueReply::Restored { session, id, result: result.map_err(Some), guard, listed, removed }
}

/// The restore's answer: the queue as the server lists it now, or, refused, the words back in
/// the composer with why.
pub(super) fn apply_restored(
    host: &mut dyn QueueHost,
    session: &str,
    id: &str,
    result: Result<RestoreStatus, Option<WireError>>,
    confirmed: bool,
    removed: Removed,
) {
    let why = match result {
        Ok(RestoreStatus::Restored) => return,
        Ok(RestoreStatus::CheckOrder) => {
            host.toast_say("消息已接收，队列位置待核对".into(), "请刷新队列并核对顺序和重复项，勿再次发送。".into());
            return;
        }
        _ if confirmed => return,
        Ok(RestoreStatus::CheckDelivery) => {
            host.preserve_queue_copy(removed.origin.clone(), removed.into_draft());
            host.toast_say("无法确认恢复结果".into(), "请先检查原会话和队列，再决定是否使用保留的草稿。".into());
            return;
        }
        Err(why) => why,
    };
    if let Some(inbox) = host.inboxes_mut().get_mut(session) {
        inbox.remove(id);
    }
    model::set_user_files(id, Vec::new());
    host.on_peer_touch();
    let title = opencode_i18n::t!("rune.queue.restoreFailed");
    match why {
        Some(e) => {
            to_composer(host, session, removed, "", "");
            host.toast_failed_wire(title, &e);
        }
        None => to_composer(host, session, removed, title, opencode_i18n::t!("rune.send.disconnected")),
    }
}

/// `item` back at index `at` among `session`'s queued prompts (after its steers otherwise).
fn put_back(host: &mut dyn QueueHost, session: &str, item: InboxItem, at: usize) {
    let inbox = host.inboxes_mut().entry(session.to_owned()).or_default();
    let queued: Vec<usize> = inbox.items.iter().enumerate().filter(|(_, i)| i.delivery == Delivery::Queue).map(|(k, _)| k).collect();
    let index = match (item.delivery, queued.get(at)) {
        (Delivery::Queue, Some(&k)) => k,
        _ => inbox.items.len(),
    };
    inbox.insert_at(index, item);
}

/// The words and files go back into `session`'s composer.
fn to_composer(host: &mut dyn QueueHost, session: &str, removed: Removed, title: &str, description: &str) {
    let _ = super::edit::apply_draft_effect(host, session, Effect::MergeEdit(Box::new(removed.into_draft())));
    if !title.is_empty() {
        host.toast_say(title.into(), description.into());
    }
}
