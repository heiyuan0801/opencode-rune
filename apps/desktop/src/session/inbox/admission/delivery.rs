//! A separate check for each queued ID, so a stalled service response never blocks
//! another session. Every retry consults the same inbox and exact-message receipts.
use std::sync::{Arc, Weak};

use opencode_feature_inbox::send_failed::{Phase, Sent};
use opencode_kit::model::Delivery;
use opencode_kit::prompt::Admission;
use rune::Tx;

use super::{Action, Outcome, Request, SLOT, check, pending, warn};
use crate::App;
use crate::jobs::Apply;

pub(super) enum Dispatch {
    Checking { ticket: Weak<()>, request: Request },
    Ready { request: Request, grant: Box<Admission> },
}

enum Event {
    Start(Request),
    Allow(Request, Box<Admission>),
    Take,
}

fn step(state: &mut Option<Dispatch>, event: Event) -> Option<Arc<()>> {
    *state = match event {
        Event::Start(request) => {
            let ticket = Arc::new(());
            *state = Some(Dispatch::Checking { ticket: Arc::downgrade(&ticket), request });
            return Some(ticket);
        }
        Event::Allow(request, grant) => Some(Dispatch::Ready { request, grant }),
        Event::Take => None,
    };
    None
}

fn inspect(s: &App, sent: &Sent) -> Option<Request> {
    let prompt = sent.prompt.as_ref()?;
    let info = s.session_untracked(&sent.session);
    let target = prompt
        .admission
        .as_ref()
        .map(|g| g.model.clone())
        .or_else(|| prompt.model.clone())
        .or_else(|| info?.model.as_deref().cloned())
        .unwrap_or_default();
    let directory = prompt
        .admission
        .as_ref()
        .map(|g| g.directory.clone())
        .or_else(|| info.map(|x| x.directory.as_str().to_owned()))
        .unwrap_or_default();
    Some(Request {
        server: s.live_server_ref()?.project_scope().to_owned(),
        directory,
        session: Some(sent.session.clone()),
        target,
        switch: prompt.delivery != Some(Delivery::Queue) && prompt.model.is_some(),
        pending: pending(s, &sent.session, Some(&sent.id)),
    })
}

fn valid(previous: Option<&Admission>, next: &Admission) -> Result<(), &'static str> {
    if let Some(old) = previous {
        if old.server != next.server
            || (old.owner.is_empty() && !old.unbound_once)
            || old.owner != next.owner
            || old.model != next.model
            || old.directory != next.directory
        {
            return Err(check::CHANGED);
        }
    } else if next.model.provider.starts_with("custom-openai-") || next.model.provider.starts_with("weilai-chat") {
        return Err("旧版消息缺少账号凭据记录，请核对后手动重试");
    }
    if !next.affected.is_empty() && previous.is_none_or(|old| old.previous != next.previous || old.affected != next.affected) {
        return Err(check::QUEUE);
    }
    Ok(())
}

impl App {
    fn dispatch_transition(&mut self, key: &(String, String), event: Event) -> Option<Arc<()>> {
        let map = &mut self.kernel.slots.get_mut(&SLOT).deliveries;
        // A replaced server can discard an in-flight callback. Reclaim its entries
        // before tracking the next read and never reuse a discarded authorization.
        if matches!(event, Event::Start(_)) {
            map.retain(|_, value| !matches!(value, Dispatch::Checking { ticket, .. } if ticket.strong_count() == 0));
        }
        let mut state = map.remove(key);
        let ticket = step(&mut state, event);
        if let Some(next) = state {
            map.insert(key.clone(), next);
        } else if map.capacity() > 32 && map.len() < map.capacity() / 4 {
            map.shrink_to(16);
        }
        ticket
    }

    pub(in crate::session::inbox) fn authorize_delivery(&mut self, id: &str, manual: bool) -> bool {
        if !self.live() || self.fixture_run.stage.is_some() {
            return true;
        }
        let Some(sent) = self.unsent.get(id) else { return false };
        let Some(request) = inspect(self, sent) else {
            if manual {
                warn(self, "附件或正文缺失，无法安全重发");
            }
            return false;
        };
        let key = (request.server.clone(), id.to_owned());
        if manual {
            let switch = matches!(&self.kernel.slots.untracked(&SLOT).state, super::State::Granted { intent, .. } if intent.request.switch);
            let Some(grant) = self.authorize(Action::Retry(id.to_owned())) else { return false };
            // The prompt can still be behind another write. Persist the new approval,
            // then re-read the receipts and exact queue when its own turn arrives.
            self.dispatch_transition(&key, Event::Take);
            if let Some(grant) = grant {
                self.unsent.reviewed(id, grant, switch);
            }
            return true;
        }
        match self.kernel.slots.untracked(&SLOT).deliveries.get(&key) {
            Some(Dispatch::Checking { request: prior, ticket }) if prior == &request && ticket.strong_count() != 0 => return false,
            Some(Dispatch::Ready { request: prior, grant }) if prior == &request => {
                let mut grant = grant.clone();
                grant.unbound_once = false;
                self.dispatch_transition(&key, Event::Take);
                self.unsent.reviewed(id, grant, request.switch);
                return true;
            }
            _ => {}
        }
        let original = sent.prompt.as_ref().and_then(|p| p.admission.clone());
        let creating = sent.creates();
        let queued = sent.prompt.as_ref().is_some_and(|p| p.delivery == Some(Delivery::Queue));
        let session = sent.session.clone();
        let id = id.to_owned();
        let Some(ticket) = self.dispatch_transition(&key, Event::Start(request.clone())) else { return false };
        let read = self.inboxes.entry(session).or_default().begin_background_read();
        self.job_async(move |server| async move {
            let result = check::review(&server, &request, Some((&id, read)), creating, queued).await.and_then(|outcome| {
                if let Outcome::Eligible(grant) = &outcome {
                    valid(original.as_deref(), grant)?;
                }
                Ok(outcome)
            });
            Box::new(move |s: &mut App, tx: &mut Tx| {
                let state = s.kernel.slots.untracked(&SLOT).deliveries.get(&key);
                if !matches!(state, Some(Dispatch::Checking { ticket: live, .. }) if live.ptr_eq(&Arc::downgrade(&ticket))) {
                    return;
                }
                s.dispatch_transition(&key, Event::Take);
                let Some(sent) = s.unsent.get(&id).filter(|sent| matches!(sent.phase, Phase::Waiting { .. })) else { return };
                if inspect(s, sent).as_ref() != Some(&request) || crate::reconnect::down(s) {
                    return;
                }
                match result {
                    Ok(Outcome::Accepted(receipt)) => {
                        let session = sent.session.clone();
                        check::consume_receipt(s, &id, &session, receipt);
                    }
                    Ok(Outcome::Eligible(grant)) => {
                        s.dispatch_transition(&key, Event::Allow(request, grant));
                        s.pump_outbox();
                        // A concurrent write can fence this session during the read.
                        // Never leave an unused authorization in the map for a later pump.
                        if matches!(s.kernel.slots.untracked(&SLOT).deliveries.get(&key), Some(Dispatch::Ready { .. })) {
                            s.dispatch_transition(&key, Event::Take);
                        }
                    }
                    Err(reason) => {
                        use opencode_feature_inbox::send_failed::{machine, step_send};
                        step_send(s, &id, machine::Event::Hold(reason));
                        warn(s, reason);
                    }
                }
                tx.instant();
            }) as Apply
        });
        false
    }
}
