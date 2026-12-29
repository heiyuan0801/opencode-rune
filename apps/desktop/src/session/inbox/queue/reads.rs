//! Window-owned inbox reads and reconnection cleanup.

use opencode_kit::model::Inbox;
use rune::Tx;

use crate::{App, Source};

impl App {
    /// Dispatches `Request::Inbox` for `session` on the active live request channel, recording an
    /// owner-scoped pending read only when `r.send(...)` succeeds (rolling back and pruning on failure).
    pub(crate) fn send_inbox_request(&mut self, session: &str) -> bool {
        let Source::Live { requests: Some(r), .. } = rune::Tracked::untracked(&self.source) else {
            return false;
        };
        let r = r.clone();
        let owner = crate::windows::peer::token(self);
        let since = self
            .inboxes
            .entry(session.to_owned())
            .or_default()
            .begin_list_read(owner);
        if r.send(opencode_kit::client::Request::Inbox { session: session.to_owned(), since }).is_ok() {
            true
        } else {
            if let Some(ib) = self.inboxes.get_mut(session) {
                ib.end_list_read(owner, since);
            }
            crate::shell::memory_reclaim::prune_settled_inbox(self, session);
            false
        }
    }

    /// Releases this window's read. Only current replies may promote a start or merge rows.
    pub(crate) fn settle_inbox_read(
        &mut self,
        session: &str,
        since: u64,
        rows: Option<&[serde_json::Value]>,
        tx: &mut Tx,
    ) -> bool {
        let owner = crate::windows::peer::token(self);
        let accepted = rune::Tracked::untracked(&self.inboxes)
            .get(session)
            .is_some_and(|ib| ib.accepts_list_read(owner, since));
        if accepted && let Some(items) = rows {
            if self.queue.starts.has(session) {
                self.promote_start(session, None, tx);
            }
            self.inbox_listed(session, items, since);
        }
        if let Some(ib) = self.inboxes.get_mut(session) {
            ib.end_list_read(owner, since);
        }
        crate::shell::memory_reclaim::prune_settled_inbox(self, session);
        accepted
    }

    /// Clears all pending `Request::Inbox` reads across `self.inboxes` on connection reset,
    /// immediately pruning any drained unkept entries.
    pub(crate) fn clear_inbox_list_reads(&mut self) {
        if !rune::Tracked::untracked(&self.inboxes)
            .values()
            .any(Inbox::has_pending_list_read)
        {
            return;
        }
        let cleared: Vec<String> = self
            .inboxes
            .iter_mut()
            .filter_map(|(sid, ib)| ib.clear_list_reads().then(|| sid.clone()))
            .collect();
        for sid in &cleared {
            crate::shell::memory_reclaim::prune_settled_inbox(self, sid);
        }
    }
}
