//! Read the inbox BEFORE the exact message: delivery can move it between the two reads.
//! A page can omit old prompts, and a timeout/5xx is never proof of absence.

use opencode_kit::client::rewrite::{exact_user_message, inbox_rows};
use opencode_kit::model::{InboxRead, Message, Transcript, parse_message};
use opencode_kit::wire_error::{WireError, WireKind};
use serde_json::Value;

use super::machine::{Event, Found};
use super::{SendFailedHost, State, admitted_send, reason, step_send};

pub enum Receipt {
    /// Prompt is still in the server's inbox; carries the live inbox list just fetched.
    Admitted(Vec<Value>),
    Delivered(Box<Message>),
    Missing,
}

/// A proxy 404, a missing RPC or a bad route is not proof a prompt never arrived.
pub fn missing(error: &WireError, expected: &str) -> bool {
    matches!(&error.kind, WireKind::Status { status: 404, tag: Some(tag), .. } if tag == expected)
}

pub fn read(fetch: &dyn Fn(&str) -> Result<Value, WireError>, session: &str, id: &str) -> Result<Receipt, WireError> {
    let items = inbox_rows(fetch(&format!("/api/session/{session}/inbox"))?, session)?;
    if let Some(item) = items.iter().find(|item| item["id"] == id) {
        if item["type"] != "user" {
            return Err("Conflicting prompt receipts".into());
        }
        return Ok(Receipt::Admitted(items));
    }
    match fetch(&format!("/api/session/{session}/message/{id}")) {
        Ok(value) if exact_user_message(&value["data"], session, id) => {
            parse_message(&value["data"]).map(|m| Receipt::Delivered(Box::new(m))).ok_or_else(|| "Invalid message receipt".into())
        }
        Ok(_) => Err("Invalid message receipt identity".into()),
        Err(error) if missing(&error, "MessageNotFoundError") => Ok(Receipt::Missing),
        Err(error) => Err(error),
    }
}

pub(super) struct Batch {
    pub read: InboxRead,
    pub results: Vec<(String, u64, Result<Receipt, WireError>)>,
}

/// One registration protects the whole batch, but each GET is a separate snapshot.
pub(super) fn read_batch(
    fetch: &dyn Fn(&str) -> Result<Value, WireError>,
    session: &str,
    ids: Vec<String>,
    pending: InboxRead,
) -> Batch {
    let mut results = Vec::new();
    for id in ids {
        let since = pending.stamp();
        let result = read(fetch, session, &id);
        let unavailable = result.is_err();
        results.push((id, since, result));
        if unavailable {
            break;
        }
    }
    Batch { read: pending, results }
}

pub(super) fn apply_batch(host: &mut dyn SendFailedHost, session: &str, batch: Batch) {
    for (id, since, result) in batch.results {
        // A newer SSE receipt always wins over an older absent read.
        if !host.unsent().get(&id).is_some_and(|s| s.session == session && s.state() == State::Unconfirmed) {
            continue;
        }
        let found = match result {
            Ok(Receipt::Delivered(message)) => {
                host.transcripts_mut().entry(session.to_owned()).or_insert_with(|| Transcript::new(session.to_owned(), vec![])).merge(vec![*message]);
                if let Some(inbox) = host.inboxes_mut().get_mut(session) {
                    inbox.remove(&id);
                }
                Found::Arrived
            }
            Ok(Receipt::Admitted(items)) => {
                let Some(inbox) = host.inboxes_mut().get_mut(session) else { continue };
                if !inbox.accepts_listing(since) { continue; }
                let dropped = inbox.merge_listed(&items, since);
                let admitted = inbox.item_revision(&id) == Some(since);
                let kept = host.unsent().keep_in_inbox(session, dropped);
                if !kept.is_empty() && let Some(inbox) = host.inboxes_mut().get_mut(session) {
                    for item in kept {
                        inbox.upsert(item);
                    }
                }
                if admitted {
                    admitted_send(host, session, &id);
                }
                continue;
            }
            Ok(Receipt::Missing) if host.unsent().get(&id)
                .is_some_and(|s| s.prompt.as_ref().is_some_and(|p| p.command.is_some())) => Found::CommandUnknown,
            Ok(Receipt::Missing) => Found::Missing,
            Err(error) if missing(&error, "SessionNotFoundError") => Found::NoSession,
            Err(error) => {
                eprintln!("opencode-rune: prompt receipt unavailable: {error}");
                Found::Unknown(reason::words(&error))
            }
        };
        step_send(host, &id, Event::Checked(found));
    }
    if let Some(inbox) = host.inboxes_mut().get_mut(session) {
        inbox.end_background_read(batch.read);
    }
}
