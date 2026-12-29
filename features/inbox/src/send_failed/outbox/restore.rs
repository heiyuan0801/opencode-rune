//! Restoring failed or rejected prompts back into the composer and matching them on retry.

use opencode_ui::prompt_history::Entry;

use super::{outbox_action, persist_ids};
use super::super::{Event, Phase, SendFailedHost, Sent, step_send};

/// An edit or file upload also counts as user input
/// (`packages/app/src/composer/submit.ts`, restoreSubmission).
/// True when `restore_draft` can put a failed prompt back without overwriting input.
pub fn draft_empty(host: &dyn SendFailedHost) -> bool {
    host.composer().text.is_empty() && !host.composer_has_attachments() && !host.composer_has_quotes()
        && host.draft_context().is_empty() && !host.draft_busy()
}

/// Puts a prompt that never went back in the composer, when that's empty.
pub fn restore_draft(host: &mut dyn SendFailedHost, sent: Sent) {
    host.retain_echoes_without(&sent.id);
    host.remove_prompt_history(&sent.draft);
    if draft_empty(host) {
        let caret = sent.draft.text.len();
        sent.draft.put(host.composer_mut(), caret);
        for f in sent.files {
            host.add_composer_file(f);
        }
        for p in sent.paths {
            host.add_composer_path(p);
        }
        host.add_draft_context(sent.context);
        if let Some(prompt) = sent.prompt {
            for quote in prompt.comments {
                host.push_composer_quote(quote);
            }
        }
    }
}

pub(crate) fn restore_rejection(host: &mut dyn SendFailedHost, id: &str) {
    let Some(s) = host.unsent().get(id).cloned() else { return };
    let session = s.session.clone();
    let restored = if host.is_session_here(&session) {
        let empty = draft_empty(host);
        restore_draft(host, s);
        empty
    } else {
        host.remove_prompt_history(&s.draft);
        host.restore_inactive_draft(s)
    };
    if !restored { return; }
    let mut replaced = Vec::new();
    for entry in host.unsent_mut().sent.iter_mut().filter(|entry| entry.session == session && entry.id != id) {
        if let Phase::Failed { restored, .. } = &mut entry.phase && *restored {
            *restored = false;
            replaced.push(entry.id.clone());
        }
    }
    persist_ids(host, replaced);
    step_send(host, id, Event::Restored);
}

fn matches_restored(host: &dyn SendFailedHost, s: &Sent) -> bool {
    host.is_session_here(&s.session)
        && Entry::of(host.composer()) == s.draft
        && host.composer_files() == s.files.as_slice()
        && host.composer_paths() == s.paths.as_slice()
        && host.draft_context() == s.context.as_slice()
        && !host.draft_busy()
        && s.prompt.as_ref().is_some_and(|p| p.comments == host.composer_quotes())
}

pub(crate) fn clear_restored(host: &mut dyn SendFailedHost, id: &str) {
    let Some(sent) = host.unsent().get(id) else { return };
    if !host.is_session_here(&sent.session) {
        let sent = sent.clone();
        host.clear_inactive_draft(sent);
    } else if matches_restored(host, sent) {
        host.composer_mut().clear();
        host.clear_composer_attachments_and_quotes();
    }
}

/// Enter on the untouched restored draft is Retry, not a second independently retryable bubble.
pub fn retry_restored(host: &mut dyn SendFailedHost) -> bool {
    let Some((id, journaled)) = host
        .unsent()
        .sent
        .iter()
        .rev()
        .find(|s| {
            matches!(s.phase, Phase::Failed { restored: true, .. })
                && matches_restored(host, s)
                && s.prompt.is_some()
        })
        .map(|s| (s.id.clone(), s.journaled))
    else {
        return false;
    };
    if !journaled {
        if let Some(sent) = host.unsent_mut().take(&id) {
            host.remove_transcript_echo(&sent.session, &id);
        }
        return false;
    }
    outbox_action(host, &id, "outbox-retry");
    true
}

pub(super) fn edit_in_composer(host: &mut dyn SendFailedHost, s: Sent) {
    let mut draft = Entry::of(host.composer());
    if draft != s.draft {
        if !draft.text.is_empty() {
            draft.text.push_str("\n\n");
        }
        let offset = draft.text.len();
        draft.text.push_str(&s.draft.text);
        draft.pills.extend(s.draft.pills.into_iter().map(|(r, p)| (r.start + offset..r.end + offset, p)));
    }
    let caret = draft.text.len();
    draft.put(host.composer_mut(), caret);
    for f in s.files {
        host.add_composer_file(f);
    }
    for p in s.paths {
        host.add_composer_path(p);
    }
    host.add_draft_context(s.context);
    if let Some(prompt) = s.prompt {
        for quote in prompt.comments {
            if !host.composer_quotes().contains(&quote) {
                host.push_composer_quote(quote);
            }
        }
    }
    if !opencode_ui::style::touch_controls() {
        host.composer_mut().focused = true;
    }
}
