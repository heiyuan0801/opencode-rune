use super::{Event, Phase, Retry, SendFailedHost, Store, hand_over, release_lease_if_idle};

#[derive(Clone, Copy)]
pub(super) enum PumpOutcome { Dispatched, AwaitingAsync, Blocked }

/// Sends each session's oldest eligible prompt. Its Sending row commits before its write
/// leaves; an in-flight or unconfirmed prompt blocks only its own session, even when a
/// queue-first prompt was inserted ahead of it. Queue rewrites retain the same session fence.
pub fn pump_outbox(host: &mut dyn SendFailedHost) -> bool {
    let out = pump_outbox_inner(host);
    if matches!(out, PumpOutcome::AwaitingAsync) && host.unsent_untracked().retry != Retry::Ready {
        host.unsent_mut().retry = Retry::Ready;
    }
    matches!(out, PumpOutcome::Dispatched)
}

pub(super) fn pump_outbox_inner(host: &mut dyn SendFailedHost) -> PumpOutcome {
    crate::queue::restore::retire_restores(host);
    let writer = if host.is_reconnect_down() || !host.live_allow_send() { None } else { host.live_writer() };
    let reading = writer.is_some() && matches!(host.unsent().store, Store::Reading { .. });
    let writer = match writer {
        Some(writer) if !reading => writer,
        _ => {
            if let Some(server) = host.unsent_untracked().store.server() {
                opencode_storage::release_outbox_lease(server);
            }
            return if reading { PumpOutcome::AwaitingAsync } else { PumpOutcome::Blocked };
        }
    };
    super::super::check_sends_if_idle(host);
    let log = host.unsent();
    let sent = &log.sent;
    let mut blocked: std::collections::HashSet<&str> = sent.iter()
        .filter(|s| s.journaled && matches!(s.phase, Phase::Sending { .. } | Phase::Unconfirmed { .. } | Phase::Held { .. }))
        .map(|s| s.session.as_str()).chain(log.restores.iter().map(|r| r.session.as_str())).collect();
    let ready: Vec<_> = sent.iter().filter(|s| {
        s.journaled && matches!(s.phase, Phase::Waiting { .. })
            && !host.is_queue_busy(&s.session) && blocked.insert(&s.session)
    }).map(|s| s.id.clone()).collect();
    if ready.is_empty() {
        release_lease_if_idle(host);
        return PumpOutcome::Blocked;
    }
    // Serialize per-server outbox claim passes across duplicate browser tabs (`navigator.locks`
    // with atomic IDB fencing-token fallback); the lock releases once the claim transactions commit.
    let leased_server = if !host.unsent().store.is_memory() {
        host.unsent().store.server().map(str::to_owned)
    } else {
        None
    };
    if let Some(ref server) = leased_server {
        let wake = host.waker().map(|w| Box::new(move || w()) as Box<dyn FnOnce() + Send>);
        if opencode_storage::acquire_outbox_lease(server, wake) != opencode_storage::OutboxLease::Held {
            return PumpOutcome::AwaitingAsync;
        }
    }
    let mut outcome = PumpOutcome::AwaitingAsync;
    for id in ready {
        if !host.allow_delivery(&id, false) { continue; }
        let Some(sent) = host.unsent().get(&id) else { continue };
        let Some(prompt) = sent.prompt.clone() else { continue };
        let (session, operation) = (sent.session.clone(), sent.operation.clone());
        outcome = PumpOutcome::Dispatched;
        let by = host.peer_token();
        let now = host.clock();
        super::super::step_send(host, &id, Event::Send { by, now });
        let Some(Phase::Sending { handoff, .. }) = host.unsent().get(&id).map(|s| s.phase.clone()) else { continue };
        let write = operation.write(session, prompt);
        if host.unsent().store.is_memory() {
            if writer.send(write).is_err() {
                super::super::step_send(host, &id, Event::NotSent { why: super::super::reason::WAITING_FOR_CONNECTION, handoff });
            }
            continue;
        }
        match hand_over(&writer, write, handoff) {
            Some(forward) => {
                if let Some(op) = host.unsent_mut().persist_op(&id, Some(forward)) {
                    host.with_storage(op);
                }
            }
            None => {
                super::super::step_send(host, &id, Event::NotSent { why: super::super::reason::WAITING_FOR_CONNECTION, handoff });
            }
        }
    }
    if let Some(ref server) = leased_server {
        opencode_storage::release_outbox_lease(server);
    }
    outcome
}
