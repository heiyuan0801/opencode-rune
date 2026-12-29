//! One foreground intent, with a second read after confirmation. Nothing leaves the
//! composer until both the draft and the authoritative queue still match.
mod check;
mod delivery;
mod dialog;

use std::collections::{BTreeSet, HashMap};
use std::sync::{Arc, Weak};

use opencode_feature_inbox::send_failed::{self, Sent};
use opencode_kernel::{KernelBuilder, Slot};
use opencode_kit::client::Server;
use opencode_kit::model::{Delivery, InboxRead, ModelRef};
use opencode_kit::prompt::Admission;
use rune::Tx;

use self::check::{Outcome, Request};
use super::send::SubmitMode;
use crate::App;
use crate::jobs::Apply;
use crate::pickers::PickerHost as _;

const OVERLAY: &str = "dialog.queue-model-change";
static SLOT: Slot<Review> = Slot::new();

#[derive(Clone, Debug, PartialEq, Eq)]
enum Action {
    Submit(SubmitMode),
    Compact { slash: bool },
    Comment { key: u64, alternate: bool, from: Option<String> },
    Quote(u64),
    Retry(String),
    Steer(String),
    Edit { id: String, alternate: bool },
}

#[derive(Clone, Debug, PartialEq)]
struct Intent {
    action: Action,
    request: Request,
    scope: String,
    draft: crate::prompt_history::Entry,
    attach: u64,
    quotes: u64,
    agent: String,
    transport: String,
}

#[derive(Default)]
enum State {
    #[default]
    Idle,
    Checking {
        // The job owns the ticket. Closing a server's job queue releases it, so
        // an identical draft can be checked again after replacing that server.
        ticket: Weak<()>,
        intent: Box<Intent>,
        approved: Option<Box<Admission>>,
    },
    Confirm {
        intent: Box<Intent>,
        proposal: Box<Admission>,
    },
    Granted {
        intent: Box<Intent>,
        grant: Box<Admission>,
    },
}

#[derive(Default)]
struct Review {
    state: State,
    // This slot belongs to the window. Background servers pump their own outboxes.
    deliveries: HashMap<(String, String), delivery::Dispatch>,
}

enum Event {
    Begin(Box<Intent>),
    Checked { ticket: Arc<()>, outcome: Result<Outcome, &'static str> },
    Confirm,
    Dismiss,
    Consumed,
}

enum Effect {
    None,
    Fetch(Arc<()>, Box<Intent>),
    Ask,
    Resume(Box<Intent>),
    Receipt(String, String, check::CheckedReceipt),
    Warn(&'static str),
}

fn step(state: &mut State, event: Event) -> Effect {
    match event {
        Event::Begin(intent) => {
            if matches!(state, State::Confirm { .. } | State::Granted { .. }) {
                return Effect::None;
            }
            if let State::Checking { intent: old, ticket, .. } = state
                && ticket.strong_count() != 0 && *old == intent
            {
                return Effect::None;
            }
            let ticket = Arc::new(());
            *state = State::Checking { ticket: Arc::downgrade(&ticket), intent: intent.clone(), approved: None };
            Effect::Fetch(ticket, intent)
        }
        Event::Confirm => {
            if !matches!(state, State::Confirm { .. }) {
                return Effect::None;
            }
            let State::Confirm { intent, proposal } = std::mem::take(state) else { return Effect::None };
            let ticket = Arc::new(());
            *state = State::Checking { ticket: Arc::downgrade(&ticket), intent: intent.clone(), approved: Some(proposal) };
            Effect::Fetch(ticket, intent)
        }
        Event::Checked { ticket, outcome } => {
            if !matches!(state, State::Checking { ticket: current, .. } if current.ptr_eq(&Arc::downgrade(&ticket))) {
                return Effect::None;
            }
            let State::Checking { intent, approved, .. } = std::mem::take(state) else { return Effect::None };
            match outcome {
                Ok(Outcome::Eligible(next)) => {
                    if approved.as_ref().is_some_and(|old| old.owner != next.owner || old.directory != next.directory) {
                        return Effect::Warn(check::CHANGED);
                    }
                    if !next.affected.is_empty() && approved.as_ref() != Some(&next) {
                        *state = State::Confirm { intent, proposal: next };
                        return Effect::Ask;
                    }
                    *state = State::Granted { intent: intent.clone(), grant: next };
                    Effect::Resume(intent)
                }
                Ok(Outcome::Accepted(receipt)) => {
                    if let (Action::Retry(id), Some(session)) = (intent.action, intent.request.session) {
                        return Effect::Receipt(id, session, receipt);
                    }
                    Effect::Warn(check::RECEIPT)
                }
                Err(reason) => Effect::Warn(reason),
            }
        }
        Event::Dismiss | Event::Consumed => {
            *state = State::Idle;
            Effect::None
        }
    }
}

pub(super) fn register(builder: &mut KernelBuilder<App>) {
    builder.register_slot(&SLOT);
    dialog::register(builder);
}

pub(crate) fn review_bytes(s: &App) -> usize {
    let review = s.kernel.slots.untracked(&SLOT);
    let request_bytes = |r: &Request| {
        r.server.capacity()
            + r.directory.capacity()
            + r.session.as_ref().map_or(0, String::capacity)
            + r.target.id.capacity()
            + r.target.provider.capacity()
            + r.target.variant.capacity()
            + r.pending.iter().map(|id| size_of::<String>() + id.capacity()).sum::<usize>()
    };
    let intent_bytes = |i: &Intent| {
        size_of::<Intent>()
            + i.scope.capacity()
            + i.draft.byte_len()
            + i.agent.capacity()
            + i.transport.capacity()
            + request_bytes(&i.request)
    };
    let mut bytes = review.deliveries.capacity() * size_of::<((String, String), delivery::Dispatch)>();
    for ((server, id), dispatch) in &review.deliveries {
        bytes += server.capacity()
            + id.capacity()
            + match dispatch {
                delivery::Dispatch::Checking { request, .. } => request_bytes(request),
                delivery::Dispatch::Ready { request, grant } => request_bytes(request) + grant.retained_bytes(),
            };
    }
    bytes
        + match &review.state {
            State::Idle => 0,
            State::Checking { intent, approved, .. } => {
                intent_bytes(intent) + approved.as_deref().map_or(0, Admission::retained_bytes)
            }
            State::Confirm { intent, proposal } | State::Granted { intent, grant: proposal } => {
                intent_bytes(intent) + proposal.retained_bytes()
            }
        }
}

fn pending(s: &App, session: &str, exclude: Option<&str>) -> BTreeSet<String> {
    // Remote rows come from the fresh inbox in check::review. A stale client snapshot
    // could otherwise keep cancelled IDs in the second confirmation indefinitely.
    s.unsent.pending_queue_ids(session).filter(|id| Some(*id) != exclude).map(str::to_owned).collect()
}

fn warn(s: &mut App, reason: &str) {
    if crate::servers::runtime::desired(s) == *crate::servers::runtime::active(s) {
        crate::status_toast::say(s, "未发送，内容已保留", reason);
    }
}

/// Prompt metadata uses modelID (`packages/app/src/composer/submit.ts`). A session
/// snapshot uses id. Never verify a queued edit against the unrelated picker default.
fn queued_model(id: &str) -> Option<ModelRef> {
    let payload = opencode_kit::model::inbox_payload(id)?;
    let model = &payload["metadata"]["model"];
    let mut target = ModelRef::parse(model);
    if let Some(id) = model["modelID"].as_str() {
        target.id = id.to_owned();
    }
    (!target.id.is_empty()).then_some(target)
}

async fn read(server: &Server, intent: &Intent, pending: Option<(Sent, InboxRead)>) -> Result<Outcome, &'static str> {
    let (sent, registration) = pending.unzip();
    let sent = sent.as_ref();
    let result = check::review(
        server,
        &intent.request,
        sent.zip(registration).map(|(s, read)| (s.id.as_str(), read)),
        sent.is_some_and(Sent::creates),
        sent.and_then(|s| s.prompt.as_ref()).is_some_and(|p| p.delivery == Some(Delivery::Queue)),
    ).await?;
    if let (Some(sent), Outcome::Eligible(next)) = (sent, &result)
        && let Some(old) = sent.prompt.as_ref().and_then(|p| p.admission.as_deref())
        && (old.server != next.server
            || old.directory != next.directory
            || (old.model.provider == next.model.provider && old.owner != next.owner))
    {
        return Err(check::CHANGED);
    }
    Ok(result)
}

impl App {
    fn intent(&self, action: Action) -> Option<Intent> {
        if crate::servers::runtime::desired(self) != *crate::servers::runtime::active(self) {
            return None;
        }
        let srv = self.live_server_ref()?;
        let mut session = self.active_session_id().map(str::to_owned);
        let picked = self.selection();
        let mut target = self.picked_choice().1.unwrap_or_else(|| picked.model.clone());
        let mut directory = self.composer_directory();
        let switch = match &action {
            Action::Submit(mode) => {
                if self.kernel.slots.get(&crate::add_menu::ADD_MENU).shell()
                    || session
                        .as_deref()
                        .and_then(|sid| self.kernel.slots.get(&crate::queue::QUEUE_OPS).for_server(self.checkout.active_untracked()).get(sid))
                        .is_some_and(|queue| queue.editing().is_some())
                {
                    return None;
                }
                let busy = session.as_deref().is_some_and(|sid| self.busy(sid));
                !busy
                    || ((*mode != SubmitMode::QueueFirst || self.slash_command(&self.composer.text).is_some())
                        && (*mode == SubmitMode::Alternate) == (self.settings.follow_up == crate::settings::FollowUp::Queue))
            }
            Action::Comment { alternate, .. } => {
                !session.as_deref().is_some_and(|sid| self.busy(sid))
                    || *alternate == (self.settings.follow_up == crate::settings::FollowUp::Queue)
            }
            Action::Quote(key) => {
                let quotes = self.kernel.slots.get(&crate::quote::QUOTE);
                if quotes.comment.key() != Some(*key) || quotes.comment.sending() {
                    return None;
                }
                !session.as_deref().is_some_and(|sid| self.busy(sid))
                    || self.settings.follow_up == crate::settings::FollowUp::Queue
            }
            Action::Compact { .. } => {
                session = Some(self.open_root_session()?);
                true
            }
            Action::Retry(id) => {
                let sent = self.unsent.get(id)?;
                let prompt = sent.prompt.as_ref()?;
                session = Some(sent.session.clone());
                directory = prompt
                    .admission
                    .as_ref()
                    .map(|grant| grant.directory.clone())
                    .or_else(|| self.session_untracked(&sent.session).map(|info| info.directory.as_str().to_owned()))
                    .unwrap_or_default();
                // A failure bubble may belong to a background tab. Only a deliberate
                // choice in that very session may redirect a proven-missing message.
                let selected = self.active_session_id() == Some(&sent.session)
                    && self.composer_ext.pickers.selections.get(&sent.session).is_some();
                target = if selected {
                    picked.model.clone()
                } else {
                    prompt
                        .admission
                        .as_ref()
                        .map(|g| g.model.clone())
                        .or_else(|| prompt.model.clone())
                        .or_else(|| self.session_untracked(&sent.session)?.model.as_deref().cloned())?
                };
                prompt.delivery != Some(Delivery::Queue) && (prompt.model.is_some() || selected)
            }
            Action::Edit { id, .. } | Action::Steer(id) => {
                let sid = session.as_deref()?;
                if matches!(action, Action::Edit { .. })
                    && self.kernel.slots.get(&crate::queue::QUEUE_OPS).for_server(self.checkout.active_untracked()).get(sid)?.editing() != Some(id.as_str())
                {
                    return None;
                }
                let waiting = self
                    .unsent
                    .get(id)
                    .filter(|s| s.session == sid && s.journaled && matches!(s.phase, send_failed::Phase::Waiting { .. }))
                    .and_then(|s| s.prompt.as_ref())
                    .filter(|p| p.delivery == Some(Delivery::Queue));
                if waiting.is_none() && !self.inbox_for(sid)?.queued().any(|row| row.id == *id) {
                    return None;
                }
                if let Some(model) = waiting
                    .and_then(|p| p.model.clone().or_else(|| p.admission.as_ref().map(|g| g.model.clone())))
                    .or_else(|| queued_model(id))
                    .or_else(|| self.session_untracked(sid)?.model.as_deref().cloned())
                {
                    target = model;
                }
                matches!(action, Action::Steer(_)) && waiting.is_some_and(|p| p.model.is_some())
            }
        };
        let exclude = match &action {
            Action::Retry(id) | Action::Steer(id) => Some(id.as_str()),
            _ => None,
        };
        let pending = session.as_deref().map(|id| pending(self, id, exclude)).unwrap_or_default();
        let request = Request { server: srv.project_scope().to_owned(), directory, session, target, switch, pending };
        Some(Intent {
            request,
            action,
            scope: self.picker_scope(),
            agent: picked.agent,
            draft: crate::prompt_history::Entry::of(&self.composer),
            attach: rune::Tracked::version(self.composer_ext.attach.queue_tracked()),
            quotes: self.kernel.slots.version(&crate::quote::QUOTE),
            transport: srv.base.clone(),
        })
    }

    fn intent_event(&mut self, event: Event, tx: &mut Tx) {
        let effect = step(&mut self.kernel.slots.get_mut(&SLOT).state, event);
        match effect {
            Effect::None => return,
            Effect::Warn(reason) => warn(self, reason),
            Effect::Receipt(id, session, receipt) => check::consume_receipt(self, &id, &session, receipt),
            Effect::Ask => opencode_kernel::AppOverlays::on_overlay_opened(self, OVERLAY, tx.focused().map(str::to_owned)),
            Effect::Fetch(ticket, intent) => {
                let sent = match &intent.action {
                    Action::Retry(id) => self.unsent.get(id).cloned(),
                    _ => None,
                };
                let pending = sent.map(|s| {
                    let read = self.inboxes.entry(s.session.clone()).or_default().begin_background_read();
                    (s, read)
                });
                self.job_async(move |srv| async move {
                    let outcome = read(&srv, &intent, pending).await;
                    Box::new(move |s: &mut App, tx: &mut Tx| {
                        let current = s.intent(intent.action.clone());
                        let outcome = if current.as_ref() == Some(&intent) && !crate::reconnect::down(s) {
                            outcome
                        } else {
                            Err("草稿、会话或队列已变更，请重新操作")
                        };
                        s.intent_event(Event::Checked { ticket, outcome }, tx);
                    }) as Apply
                });
            }
            Effect::Resume(intent) => {
                match intent.action {
                    Action::Submit(mode) => self.submit_mode(mode, tx),
                    Action::Quote(_) => opencode_feature_annotations::quote::editor::send(self, tx),
                    Action::Comment { key, alternate, from } => {
                        // The original line/browser comment callback has already returned.
                        // Remove exactly its card only after its prompt was taken.
                        let line = self
                            .kernel
                            .slots
                            .get(&crate::quote::QUOTE)
                            .items
                            .iter()
                            .find(|q| q.key == key)
                            .and_then(|q| q.comment.file())
                            .and_then(|f| f.id.clone());
                        if self.send_comment(key, alternate, from.as_deref(), tx).is_some() {
                            if let (Some(session), Some(line)) = (intent.request.session, line) {
                                self.remove_line_comment(&session, &line);
                            }
                            self.kernel.slots.get_mut(&crate::quote::QUOTE).remove(key);
                        }
                    }
                    Action::Compact { slash } => self.submit_compact(slash, tx),
                    Action::Retry(id) => {
                        if self.unsent.get(&id).is_some_and(|s| s.journaled) {
                            self.outbox_action(&id, "outbox-retry");
                        } else {
                            send_failed::retry_send(self, &id);
                        }
                    }
                    Action::Steer(id) => {
                        if let Some(session) = intent.request.session {
                            self.steer_queued(&session, &id);
                        }
                    }
                    Action::Edit { alternate, .. } => self.submit(alternate, tx),
                }
                // A changed compose mode must never leak an unused grant to the next submit.
                if matches!(self.kernel.slots.untracked(&SLOT).state, State::Granted { .. }) {
                    self.intent_event(Event::Consumed, tx);
                }
            }
        }
        tx.instant();
    }

    fn authorize(&mut self, action: Action) -> Option<Option<Box<Admission>>> {
        if !self.live() || self.fixture_run.stage.is_some() {
            return Some(None);
        }
        let Some(intent) = self.intent(action) else {
            warn(self, "原消息、模型或附件不可用，请检查后重试");
            return None;
        };
        let state = &self.kernel.slots.untracked(&SLOT).state;
        if let State::Granted { intent: expected, grant } = state
            && **expected == intent
        {
            let grant = grant.clone();
            step(&mut self.kernel.slots.get_mut(&SLOT).state, Event::Consumed);
            return Some(Some(grant));
        }
        if crate::reconnect::down(self) {
            warn(self, check::UNKNOWN);
            return None;
        }
        if intent.request.target.id.is_empty() || intent.request.target.provider.is_empty() {
            warn(self, check::UNAVAILABLE);
            return None;
        }
        self.later(Box::new(move |s: &mut App, tx: &mut Tx| {
            if s.intent(intent.action.clone()).as_ref() == Some(&intent) {
                s.intent_event(Event::Begin(Box::new(intent)), tx);
            }
        }));
        None
    }

    pub(super) fn review_prompt(&mut self, mode: SubmitMode) -> Option<Option<Box<Admission>>> {
        self.authorize(Action::Submit(mode))
    }

    pub(super) fn review_comment(&mut self, key: u64, alternate: bool, from: Option<&str>) -> Option<Option<Box<Admission>>> {
        // The editor synchronously applies the saved comment between approval and
        // this callback (packages/app/src/composer/submit.ts, quote.send).
        if alternate
            && let State::Granted { intent, grant } = &self.kernel.slots.untracked(&SLOT).state
            && intent.action == Action::Quote(key)
        {
            let grant = grant.clone();
            step(&mut self.kernel.slots.get_mut(&SLOT).state, Event::Consumed);
            return Some(Some(grant));
        }
        self.authorize(Action::Comment { key, alternate, from: from.map(str::to_owned) })
    }

    pub(crate) fn review_quote_editor(&mut self, key: u64) -> bool {
        if !self.live() || self.fixture_run.stage.is_some() {
            return false;
        }
        let action = Action::Quote(key);
        if matches!(&self.kernel.slots.untracked(&SLOT).state, State::Granted { intent, .. } if intent.action == action) {
            return false;
        }
        let _ = self.authorize(action);
        true
    }

    pub(super) fn review_queue(&mut self, session: &str, id: &str, edit: Option<bool>) -> bool {
        if self.active_session_id() != Some(session) {
            return false;
        }
        if edit.is_some() {
            if self.composer_ext.attach.has_pending_uploads_for(crate::servers::runtime::active(self), Some(session)) {
                crate::status_toast::say(
                    self,
                    opencode_i18n::t!("rune.send.uploading.title"),
                    opencode_i18n::t!("rune.send.uploading.description"),
                );
                return false;
            }
            if self.has_pending_draft_blobs() || self.retry_unhydrated_draft_blobs(session, true) {
                crate::status_toast::say(
                    self,
                    opencode_i18n::t!("rune.send.loadingAttachments.title"),
                    opencode_i18n::t!("rune.send.loadingAttachments.description"),
                );
                return false;
            }
        }
        let action = match edit {
            Some(alternate) => Action::Edit { id: id.to_owned(), alternate },
            None => Action::Steer(id.to_owned()),
        };
        let Some(grant) = self.authorize(action) else { return false };
        if let Some(grant) = grant
            && edit.is_none()
            && let Some(sent) = self
                .unsent
                .get(id)
                .filter(|s| s.session == session && s.journaled && matches!(s.phase, send_failed::Phase::Waiting { .. }))
        {
            if let Some(old) = sent.prompt.as_ref().and_then(|p| p.admission.as_deref())
                && (old.owner != grant.owner || old.server != grant.server || old.directory != grant.directory)
            {
                warn(self, check::CHANGED);
                return false;
            }
            self.unsent.reviewed(id, grant, false);
        }
        true
    }

    pub(crate) fn submit_compact(&mut self, slash: bool, tx: &mut Tx) {
        let Some(session) = self.open_root_session() else { return };
        let Some(grant) = self.authorize(Action::Compact { slash }) else { return };
        let model = match grant {
            Some(g) if g.previous.as_ref().is_some_and(|m| opencode_pickers::same_model(m, &g.model)) => None,
            Some(g) => Some(g.model),
            None => self.picked_choice().1,
        };
        let id = opencode_kit::client::message_id();
        if self.write(opencode_kit::client::Write::Compact { session: session.clone(), id, model: model.clone() }) {
            if let Some(m) = model {
                self.composer_ext.pickers.note_switched(&session, m);
            }
            if slash {
                self.composer.clear();
            }
            tx.instant();
        }
    }

    pub(crate) fn reset_send_reviews(&mut self, tx: &mut Tx) {
        // Stream events are polled for parked servers too. Only the reconnecting
        // service loses its delivery checks, and only the visible service owns a dialog.
        let server = crate::servers::runtime::active(self).clone();
        self.kernel.slots.get_mut(&SLOT).deliveries.retain(|(scope, _), _| scope != server.as_str());
        if crate::servers::runtime::desired(self) != server {
            return;
        }
        let state = &self.kernel.slots.untracked(&SLOT).state;
        let intent = match state {
            State::Idle => return,
            State::Checking { intent, .. } | State::Confirm { intent, .. } | State::Granted { intent, .. } => intent,
        };
        if intent.request.server != server.as_str() {
            return;
        }
        if matches!(state, State::Confirm { .. }) {
            opencode_kernel::AppOverlays::on_overlay_closed(self, OVERLAY);
        }
        self.intent_event(Event::Dismiss, tx);
    }
}
