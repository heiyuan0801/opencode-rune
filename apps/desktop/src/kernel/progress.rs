use crate::App;

pub(super) fn poll(s: &App, tx: &mut rune::Tx, last: &std::cell::Cell<Option<i64>>) {
    // One keyed wake for the visible run, even in reduced-motion mode or
    // while a provider is silent. No periodic wake for idle/background tabs.
    const PROGRESS: rune::WakeKey = rune::WakeKey::new(0x776c_7072_6f67_7265);
    let working = rune::Tracked::untracked(&s.timeline_fx.working);
    let visible = s.active_session_id().is_some_and(|id| working.since(id).is_some()
        && s.session_untracked(id).is_none_or(|se| se.parent.is_none()));
    if visible {
        let now = *s.now_ms;
        let second = now.div_euclid(1000);
        if last.replace(Some(second)) != Some(second) {
            let delay = (1001 - now.rem_euclid(1000)) as u64;
            tx.wake_after_key(PROGRESS, std::time::Duration::from_millis(delay));
        }
    } else if last.take().is_some() {
        tx.cancel_wake(PROGRESS);
    }
}
