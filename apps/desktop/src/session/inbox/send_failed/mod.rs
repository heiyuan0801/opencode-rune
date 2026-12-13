//! Desktop host adapter for `opencode-feature-inbox::send_failed` (`features/inbox`).

pub use opencode_feature_inbox::send_failed::*;

#[cfg(not(target_arch = "wasm32"))]
pub(crate) mod stories;

use std::collections::HashMap;

use opencode_kit::client::{PathAttachment, Prompt, Server, Write};
use opencode_kit::model::{Attachment, Inbox, Message, ModelRef, PromptComment, Transcript};
use opencode_kit::wire_error::WireError;
use rune::task::Queue;
use rune::{TextEdit, Tx};
use session_view::composer::history::Entry;

use crate::{App, Route, Source};

impl SendFailedHost for App {
    fn allow_delivery(&mut self, id: &str, manual: bool) -> bool {
        self.authorize_delivery(id, manual)
    }

    fn unsent(&self) -> &Log {
        &self.unsent
    }

    fn unsent_untracked(&self) -> &Log {
        rune::Tracked::untracked(&self.unsent)
    }

    fn unsent_mut(&mut self) -> &mut Log {
        &mut self.unsent
    }

    fn inboxes(&self) -> &HashMap<String, Inbox> {
        &self.inboxes
    }

    fn inboxes_mut(&mut self) -> &mut HashMap<String, Inbox> {
        &mut self.inboxes
    }

    fn transcripts(&self) -> &HashMap<String, Transcript> {
        &self.transcripts
    }

    fn transcripts_mut(&mut self) -> &mut HashMap<String, Transcript> {
        &mut self.transcripts
    }

    fn window_id(&self) -> &str {
        &self.window.id
    }

    fn peer_token(&self) -> u64 {
        crate::windows::peer::token(self)
    }

    fn active_draft_document(&self) -> Option<String> {
        crate::restore::draft_key(&self.route).and_then(|k| self.draft_document_of(&k))
    }

    fn is_fixture(&self) -> bool {
        matches!(*self.source, Source::Fixture)
    }

    fn is_reconnect_down(&self) -> bool {
        crate::reconnect::down(self)
    }

    fn live_server(&self) -> Option<Server> {
        match &*self.source {
            Source::Live { server, .. } => Some(server.clone()),
            Source::Fixture => None,
        }
    }

    fn live_allow_send(&self) -> bool {
        matches!(*self.source, Source::Live { allow_send: true, .. })
    }

    fn live_writer(&self) -> Option<Queue<Write>> {
        match &*self.source {
            Source::Live { writes: Some(writer), .. } => Some(writer.clone()),
            _ => None,
        }
    }

    fn write(&mut self, write: Write) -> bool {
        App::write(self, write)
    }

    fn send_write(&self, session: &str, prompt: Prompt) -> Write {
        App::send_write(self, session, prompt)
    }

    fn is_session_here(&self, session: &str) -> bool {
        *self.route == Route::here(session.to_owned())
    }

    fn is_session_starting(&self, session: &str) -> bool {
        self.queue.starts.has(session)
    }

    fn composer(&self) -> &TextEdit {
        &self.composer
    }

    fn composer_mut(&mut self) -> &mut TextEdit {
        &mut self.composer
    }

    fn composer_files(&self) -> &[Attachment] {
        &self.composer_ext.attach.files
    }

    fn composer_paths(&self) -> &[PathAttachment] {
        &self.composer_ext.attach.paths
    }

    fn composer_has_attachments(&self) -> bool {
        self.composer_ext.attach.any() || self.has_any_draft_blobs()
    }

    fn draft_context(&self) -> &[opencode_runtime::ContextFile] {
        &self.composer_ext.attach.context
    }

    fn add_draft_context(&mut self, context: Vec<opencode_runtime::ContextFile>) {
        for file in context {
            if !self.composer_ext.attach.context.contains(&file) {
                self.composer_ext.attach.context.push(file);
            }
        }
    }

    fn draft_busy(&self) -> bool {
        !self.composer_ext.attach.uploads.is_empty() || self.has_any_draft_blobs()
            || crate::session::composer::secrets::has_open_draft(self)
            || self.active_session_id().and_then(|id| self.kernel.slots.get(&crate::queue::QUEUE_OPS).for_server(self.checkout.active_untracked()).get(id))
                .is_some_and(|q| q.editing().is_some())
    }

    fn composer_secrets(&self) -> Vec<opencode_kit::model::AttachedSecret> {
        crate::session::composer::secrets::draft_refs(self)
    }

    fn can_edit_secrets(&self, items: &[opencode_kit::model::AttachedSecret]) -> bool {
        crate::session::composer::secrets::can_edit(self, items)
    }

    fn composer_quotes(&self) -> Vec<PromptComment> {
        self.kernel.slots.get(&crate::quote::QUOTE).quotes()
    }

    fn composer_has_quotes(&self) -> bool {
        self.kernel.slots.get(&crate::quote::QUOTE).any()
    }

    fn clear_composer_attachments_and_quotes(&mut self) {
        self.composer_ext.attach.files.clear();
        self.composer_ext.attach.paths.clear();
        self.composer_ext.attach.context.clear();
        crate::session::composer::secrets::clear_attached(self);
        let _ = self.kernel.slots.get_mut(&crate::quote::QUOTE).take();
    }

    fn add_composer_file(&mut self, file: Attachment) {
        self.composer_ext.attach.add(file);
    }

    fn add_composer_path(&mut self, path: PathAttachment) {
        self.composer_ext.attach.add_path(path);
    }

    fn push_composer_quote(&mut self, quote: PromptComment) {
        self.kernel.slots.get_mut(&crate::quote::QUOTE).push(quote);
    }

    fn restore_composer_secrets(&mut self, secrets: Vec<opencode_kit::model::AttachedSecret>) {
        crate::session::composer::secrets::restore(self, secrets);
    }

    fn retain_echoes_without(&mut self, id: &str) {
        self.composer_ext.attach.echoes.retain(|e| e.1 != id);
    }

    fn remove_prompt_history(&mut self, entry: &Entry) {
        self.kernel.slots.get_mut(&crate::prompt_history::PROMPTS).remove(entry, false);
    }

    fn restore_inactive_draft(&mut self, sent: Sent) -> bool {
        // Parked servers run the same callback. A same-ID composer belongs to the
        // visible route and must not receive another server's text or secret refs.
        if self.composer_holds(&sent.session) && crate::servers::runtime::desired(self) != *crate::servers::runtime::active(self) {
            return false;
        }
        let draft = self.capture_draft(&sent.session);
        if !draft.is_empty() || !draft.entry.text.is_empty() { return false; }
        let (quotes, secrets) = sent.prompt.map(|p| (p.comments, p.secrets)).unwrap_or_default();
        if !crate::session::composer::secrets::restore_inactive(self, &sent.session, secrets) { return false; }
        let caret = sent.draft.text.len();
        self.apply_draft(&sent.session, crate::rewind::SavedDraft {
            entry: sent.draft, caret, files: sent.files, dehydrated: Vec::new(), paths: sent.paths, context: sent.context, quotes,
        });
        true
    }

    fn clear_inactive_draft(&mut self, sent: Sent) {
        let Some(prompt) = sent.prompt else { return };
        if self.composer_holds(&sent.session) { return; }
        let draft = self.capture_draft(&sent.session);
        if draft.entry != sent.draft || draft.files != sent.files || !draft.dehydrated.is_empty()
            || draft.paths != sent.paths || draft.context != sent.context || draft.quotes != prompt.comments
        {
            return;
        }
        let scope = crate::session::composer::secrets::session_scope(self, &sent.session);
        if crate::session::composer::secrets::clear_sent(self, &scope, &prompt.secrets) {
            self.apply_draft(&sent.session, crate::rewind::SavedDraft::default());
        }
    }

    fn picked_choice(&self) -> (Option<String>, Option<ModelRef>) {
        crate::pickers::PickerHost::picked_choice(self)
    }

    fn on_send_result(&mut self, id: &str, result: SendResult) {
        crate::quote::send_result(self, id, result);
    }

    fn is_session_busy(&self, session: &str) -> bool {
        self.busy(session)
    }

    fn is_queue_busy(&self, session: &str) -> bool {
        crate::queue::QueueHost::queue_ops(self).get(session).is_some_and(crate::queue::machine::Queue::busy)
    }

    fn on_admitted_first(&mut self, session: &str, id: &str, after: Vec<String>, force: bool) {
        self.first_queued(session, id, after, force);
    }
}

impl App {
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn step_send(&mut self, id: &str, event: machine::Event) -> bool {
        step_send(self, id, event)
    }

    pub(crate) fn send_result(&self, id: &str) -> Option<SendResult> {
        send_result(self, id)
    }

    pub(crate) fn newest_send(&self, before: Option<&str>) -> Option<String> {
        newest_send(self, before)
    }

    pub fn send_failed(&mut self, id: &str, error: &WireError) -> bool {
        if error.is_auth_or_redirect() {
            crate::reconnect::call_failed(self, error, &mut Tx::default());
        }
        if self.fail_pending_exec(id, error) {
            return true;
        }
        send_failed(self, id, error)
    }

    pub fn check_sends(&mut self) {
        check_sends(self);
    }

    pub(crate) fn poll_sends(&mut self) -> bool {
        let changed = poll_sends(self);
        if changed {
            crate::windows::peer::touch(self);
        }
        changed
    }

    pub fn judge_sends_by_page(&mut self, session: &str, messages: &[Message]) -> bool {
        judge_sends_by_page(self, session, messages)
    }

    pub fn judge_sends_by_inbox(&mut self, session: &str, ids: &[String]) -> bool {
        judge_sends_by_inbox(self, session, ids)
    }

    pub(crate) fn admitted_send(&mut self, session: &str, id: &str) -> bool {
        let confirmed = self.confirm_pending_exec(id);
        admitted_send(self, session, id) || confirmed
    }

    pub(crate) fn open_outbox(&mut self) {
        open_outbox(self);
    }

    pub(crate) fn listen_outbox(&self) {
        listen_outbox(self);
    }

    pub(crate) fn show_outbox(&mut self) {
        show_outbox(self);
    }

    pub(crate) fn enqueue_prepared(&mut self, sent: Sent, write: Write) -> bool {
        enqueue_prepared(self, sent, write)
    }

    pub(crate) fn release_prepared(&mut self, id: &str, directory: Option<String>) {
        release_prepared(self, id, directory);
    }

    pub(crate) fn enqueue_prompt(&mut self, sent: Sent, write: Write) -> bool {
        enqueue_prompt(self, sent, write)
    }

    pub(crate) fn tick_outbox(&mut self, tx: &mut Tx) -> bool {
        let changed = tick_outbox(self, tx);
        if changed {
            crate::windows::peer::touch(self);
        }
        changed
    }

    pub(crate) fn pump_outbox(&mut self) -> bool {
        pump_outbox(self)
    }

    pub(crate) fn restore_draft(&mut self, sent: Sent) {
        restore_draft(self, sent);
    }

    pub(crate) fn retry_restored(&mut self) -> bool {
        retry_restored(self)
    }

    pub(crate) fn outbox_action(&mut self, id: &str, action: &str) {
        outbox_action(self, id, action);
    }
}
