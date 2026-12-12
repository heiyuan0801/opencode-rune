//! The "Removed from queue" toast's Undo: the prompt goes back into the queue where it was, as
//! the server held it (its words, files, mentions and metadata), not into the composer. Only a
//! session that's no longer busy, where it would run at once rather than wait, gives it back to
//! the composer instead, and says so.

use opencode_kit::client::{Prompt, Server, message_id};
use opencode_kit::client::rewrite::RestoreStatus;
use opencode_kit::model::{self, Attachment, Delivery, InboxItem};
use opencode_kit::servers::ServerKey;
use opencode_kit::wire_error::WireError;
use serde_json::Value;

use super::QueueHost;
use super::machine::Effect;
use super::run::{QueueJob, QueueReply};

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

/// Off-thread re-admission of a [`Removed`] prompt, run with [`execute_restore`].
pub struct RestoreTask {
    session: String,
    id: String,
    removed: Removed,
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
    // Shown back in its place at once; the server's list replaces it once the change lands.
    let item = InboxItem { id: id.clone(), text: removed.text.clone(), delivery: removed.delivery, files: removed.files.clone() };
    model::set_user_files(&id, removed.files.clone());
    put_back(host, session, item, removed.at);
    host.on_peer_touch();
    if host.is_fixture() {
        return;
    }
    if !host.can_write() {
        apply_restored(host, session, &id, Err(None), None, removed);
        return;
    }
    host.spawn_queue_job(QueueJob::Restore(RestoreTask { session: session.to_owned(), id, removed }));
}

/// Runs a [`RestoreTask`] against `srv` off the UI thread.
pub fn execute_restore(srv: &Server, task: RestoreTask) -> QueueReply {
    let RestoreTask { session, id, removed } = task;
    let body = match &removed.payload {
        Some(payload) => opencode_kit::client::rewrite::readmission(&session, payload, removed.delivery.as_str()),
        None => {
            let prompt = Prompt { text: removed.text.clone(), files: opencode_kit::prompt::attachment_inputs(&removed.files), ..Default::default() };
            let mut body = prompt.body();
            body["delivery"] = removed.delivery.as_str().into();
            // `packages/app/src/session/composer/queue.ts:288-295, 308`: only `"queue"` sets
            // `resume: false`; `"steer"` omits `resume`, and `sessionID` goes in the URL path only.
            if removed.delivery == Delivery::Queue {
                body["resume"] = false.into();
            }
            body
        }
    };
    let result = srv.restore_queued(&session, &id, &body, removed.at);
    let listed = srv.inbox_items(&session).ok();
    QueueReply::Restored { session, id, result: result.map_err(Some), listed, removed }
}

/// The restore's answer: the queue as the server lists it now, or, refused, the words back in
/// the composer with why.
pub(super) fn apply_restored(host: &mut dyn QueueHost, session: &str, id: &str, result: Result<RestoreStatus, Option<WireError>>, listed: Option<Vec<Value>>, removed: Removed) {
    let confirmed = super::confirmed_replacement(host, session, id, listed.as_deref());
    if let Some(items) = listed {
        super::inbox_listed(host, session, &items);
    }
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
    inbox.items.insert(index, item);
}

/// The words and files go back into `session`'s composer (its saved draft when another page
/// shows), with a toast titled `title` when there is one.
fn to_composer(host: &mut dyn QueueHost, session: &str, removed: Removed, title: &str, description: &str) {
    let _ = super::edit::apply_draft_effect(host, session, Effect::MergeEdit(Box::new(removed.into_draft())));
    if !title.is_empty() {
        host.toast_say(title.into(), description.into());
    }
}
