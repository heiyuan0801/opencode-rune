//! Read the inbox BEFORE the exact message: delivery can move it between the two reads.
//! A page can omit old prompts, and a timeout/5xx is never proof of absence.

use opencode_kit::client::rewrite::{exact_user_message, inbox_rows};
use opencode_kit::model::{Message, parse_message};
use opencode_kit::wire_error::{WireError, WireKind};
use serde_json::Value;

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

/// One session per batch. An unavailable receipt stops only this session.
pub(super) fn batch(fetch: &dyn Fn(&str) -> Result<Value, WireError>, session: &str, ask: Vec<String>) -> Vec<(String, Result<Receipt, WireError>)> {
    let mut results = Vec::new();
    for id in ask {
        let result = read(fetch, session, &id);
        let unavailable = result.is_err();
        results.push((id, result));
        if unavailable { break; }
    }
    results
}
