use super::{Event, Phase, SendFailedHost, Store, hand_over, release_lease_if_idle};
use super::super::{check_sends_if_idle, step_send};

/// Sends each session's oldest eligible prompt. Its Sending row commits before its write
/// leaves; an in-flight or unconfirmed prompt blocks only its own session, even when a
/// queue-first prompt was inserted ahead of it. Queue rewrites retain the same session fence.
pub fn pump_outbox(host: &mut dyn SendFailedHost) -> bool {
    crate::queue::restore::retire_restores(host);
    if host.is_reconnect_down() || matches!(host.unsent().store, Store::Reading { .. }) || !host.live_allow_send() {
        if let Some(server) = host.unsent_untracked().store.server() {
            opencode_storage::release_outbox_lease(server);
        }
        return false;
    }
    let Some(writer) = host.live_writer() else {
        if let Some(server) = host.unsent_untracked().store.server() {
            opencode_storage::release_outbox_lease(server);
        }
        return false;
    };
    check_sends_if_idle(host);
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
        return false;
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
            return false;
        }
    }
    let mut changed = false;
    for id in ready {
        if !host.allow_delivery(&id, false) { continue; }
        let Some(sent) = host.unsent().get(&id) else { continue };
        let Some(prompt) = sent.prompt.clone() else { continue };
        let (session, operation) = (sent.session.clone(), sent.operation.clone());
        changed = true;
        let by = host.peer_token();
        let now = host.clock();
        step_send(host, &id, Event::Send { by, now });
        let Some(Phase::Sending { handoff, .. }) = host.unsent().get(&id).map(|s| s.phase.clone()) else { continue };
        let write = operation.write(session, prompt);
        if host.unsent().store.is_memory() {
            if writer.send(write).is_err() {
                step_send(host, &id, Event::NotSent { why: "waiting for connection", handoff });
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
                step_send(host, &id, Event::NotSent { why: "waiting for connection", handoff });
            }
        }
    }
    if let Some(ref server) = leased_server {
        opencode_storage::release_outbox_lease(server);
    }
    changed
}
