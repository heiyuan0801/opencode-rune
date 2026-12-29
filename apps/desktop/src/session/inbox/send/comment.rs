//! Send one comment while leaving the rest of the draft untouched.
use rune::{TextEdit, Tx};

use super::{App, PromptOrigin, SubmitMode};

impl App {
    /// Desktop's `quote.send` (`composer/machine.ts` `quote`, `submit.ts:144-166`): a prompt of
    /// quote `key` alone, with its comment, in the delivery Return doesn't use.
    pub(crate) fn send_quote(&mut self, key: u64, launch_from: Option<&str>, tx: &mut Tx) -> Option<Option<String>> {
        self.send_comment(key, true, launch_from, tx)
    }

    /// Desktop's `comment.send` (`submit.ts:383-409`, `UP-137` `#65264`): sends one attached
    /// quote, browser note, or file/review line comment as its own prompt without disturbing the
    /// composer draft, other attachments, or other file/review line comments. Uses
    /// `SubmitMode::Alternate` when `alternate` is true (timeline/terminal quotes) and
    /// `SubmitMode::Default` when false (browser, file, review comments — Enter's delivery).
    pub(crate) fn send_comment(&mut self, key: u64, alternate: bool, launch_from: Option<&str>, tx: &mut Tx) -> Option<Option<String>> {
        let quote = self.kernel.slots.get(&crate::quote::QUOTE).items.iter().find(|q| q.key == key)?.clone();
        let reviewed = self.review_comment(key, alternate, launch_from)?;
        let before = self.newest_send(None);
        // What the composer holds steps aside while the comment goes on its own.
        let composer = std::mem::replace(&mut *self.composer, TextEdit::new(""));
        let saved_lc = self.active_session_id().map(str::to_owned).and_then(|sid| {
            let server = self.comment_server_for_session(&sid);
            let list = self
                .kernel
                .slots
                .get(&crate::line_comments::LINE_COMMENTS)
                .session_matching(&server, &sid, crate::servers::runtime::same_peer_key)?
                .list()
                .to_vec();
            Some((server, sid, list))
        });
        let q = self.kernel.slots.get_mut(&crate::quote::QUOTE);
        let others: Vec<_> = q.items.iter().filter(|q| q.key != key).cloned().collect();
        q.items = vec![quote.clone()];
        let comment = std::mem::take(&mut q.comment);
        let files = std::mem::take(&mut self.composer_ext.attach.files);
        let paths = std::mem::take(&mut self.composer_ext.attach.paths);
        let context = std::mem::take(&mut self.composer_ext.attach.context);
        let mode = if alternate { SubmitMode::Alternate } else { SubmitMode::Default };
        self.send_prompt(mode, PromptOrigin::Comment(launch_from), reviewed, tx);
        if let Some((server, sid, list)) = saved_lc
            && let Some(session) = self
                .kernel
                .slots
                .get_mut(&crate::line_comments::LINE_COMMENTS)
                .session_mut_matching(&server, &sid, crate::servers::runtime::same_peer_key)
        {
            session.replace_list(list);
        }
        let q = self.kernel.slots.get_mut(&crate::quote::QUOTE);
        let went = q.items.is_empty();
        q.comment = comment;
        q.items = others;
        // In its place, until its send settles.
        let at = q.items.iter().position(|q| q.key > key).unwrap_or(q.items.len());
        q.items.insert(at, quote);
        *self.composer = composer;
        self.composer_ext.attach.files = files;
        self.composer_ext.attach.paths = paths;
        self.composer_ext.attach.context = context;
        went.then(|| self.newest_send(before.as_deref()))
    }
}
