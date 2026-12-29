use rune::Tx;

use super::machine::{Event, Operation, Stage};
use super::{QUEUE_TIMERS_WAKE_KEY, QueueHost, run, step_queue, sync_queue, transfer};

/// Each frame on the active server: confirmed rows' hiding expires, post-landing chrome fades
/// finish cleanly, and a change past its bound ends as it got.
pub fn poll_timers(host: &mut dyn QueueHost, tx: &mut Tx) -> bool {
    poll_timers_inner(host, tx, true)
}

/// Like [`poll_timers`] for a parked background server checkout.
pub fn poll_timers_parked(host: &mut dyn QueueHost, tx: &mut Tx) -> bool {
    poll_timers_inner(host, tx, false)
}

fn poll_timers_inner(host: &mut dyn QueueHost, tx: &mut Tx, arm_wake: bool) -> bool {
    // A plain enqueue has no rewrite operation. Its window-level flight still needs
    // the active poll, even if a different server is now in the foreground.
    if host.queue_ops().is_empty() && (!arm_wake || !host.queue_card().is_flying()) {
        if arm_wake && let Some(armed) = host.timers_wake() && armed.replace(None).is_some() {
            tx.cancel_wake(QUEUE_TIMERS_WAKE_KEY);
        }
        return false;
    }
    let now = host.clock();
    let scale = transfer::animation_scale(host);
    let mut changed = transfer::settle(host, now, tx.t(), scale, arm_wake) | transfer::expire(host);
    if arm_wake {
        changed |= transfer::settle_card(host, now, tx.t(), scale);
    }
    let due: Vec<String> = host
        .queue_ops()
        .iter()
        .filter(|(_, q)| q.due().is_some_and(|d| now + 1e-9 >= d))
        .map(|(s, _)| s.clone())
        .collect();
    changed |= !due.is_empty();
    for session in due {
        let running = host.queue_ops().get(&session).and_then(|q| q.running()).map(|(a, o)| (a, o.clone()));
        let (stage, hidden) = match &running {
            Some((_, Operation::Undo { .. })) => (Stage::Committed, Vec::new()),
            Some((attempt, _)) => host.queue_runs().progress(&session, *attempt),
            None => (Stage::Running, Vec::new()),
        };
        // A settled rewrite can finish here while its listing is still in flight.
        run::retire_cancelled(host, &session, &hidden);
        step_queue(host, &session, Event::Tick { now, stage, hidden });
        if !matches!(stage, Stage::Committed | Stage::Settled)
            && let Some((attempt, _)) = running
            && host.queue_ops().get(&session).and_then(|q| q.running()).is_none_or(|(a, _)| a != attempt)
        {
            sync_queue(host, &session, None);
            transfer::reconcile(host, &session);
        }
    }
    changed |= transfer::flush(host, tx);
    if arm_wake {
        arm_timers_wake(host, now, scale, tx);
    }
    changed
}

fn arm_timers_wake(host: &dyn QueueHost, now: f64, scale: f32, tx: &mut Tx) {
    let next = host
        .queue_ops()
        .values()
        .filter_map(|q| q.active_wake_due(now, scale))
        .chain(host.queue_card().wake_due(now, scale))
        .filter(|d| d.is_finite())
        .reduce(f64::min);
    let Some(armed) = host.timers_wake() else {
        if let Some(at) = next {
            tx.wake_at_key(QUEUE_TIMERS_WAKE_KEY, at);
        }
        return;
    };
    let Some(at) = next else {
        if armed.replace(None).is_some() {
            tx.cancel_wake(QUEUE_TIMERS_WAKE_KEY);
        }
        return;
    };
    if let Some(prev) = armed.get()
        && prev > now + 1e-9
        && (prev - at).abs() <= 1e-9
    {
        return;
    }
    armed.set(Some(at));
    tx.wake_at_key(QUEUE_TIMERS_WAKE_KEY, at);
}
