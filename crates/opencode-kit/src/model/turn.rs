//! A turn's measurements, as OpenCode's `SessionTurn` takes them
//! (`packages/util/src/session-turn.ts`), the TUI's and Desktop's reply footers read them.

use super::{Message, Notice, NoticeKind};

/// Output and reasoning tokens per second while the provider streamed them, over the steps of
/// the turn up to message `index`; `None` until every one of those steps has streamed
/// (`SessionTurn.tokensPerSecond`, `session-turn.ts:43-56`).
///
/// Each step counts from its first streamed token (`time.firstToken`, else its start for steps
/// recorded before that existed) to the end of its response body (`time.streamed`), so neither
/// the wait for the first token nor tool time is divided in. Tokens and time are summed before
/// dividing, so each step weighs by how long it streamed.
pub fn tokens_per_second(messages: &[Message], index: usize) -> Option<f64> {
    let end = (index + 1).min(messages.len());
    let start = input_index(messages, end, legacy(messages)).map_or(0, |i| i + 1);
    let mut steps = 0;
    let mut output = 0;
    let mut total = 0;
    for m in &messages[start.min(end)..end] {
        let Message::Assistant(a) = m else { continue };
        let step_end = match a.streamed.get() {
            Some(t) => Some(t),
            None => match a.completed.get() {
                // Step is still streaming: wait until every step in the turn finishes.
                None => return None,
                // Without `time.streamed`, only fall back to `completed` when no tool waited in this step.
                Some(c) if !a.parts.iter().any(|p| matches!(p, super::Part::Tool(_))) => Some(c),
                Some(_) => None,
            },
        };
        let Some(step_end) = step_end else { continue };
        let step_out = a.tokens().map_or(0, |t| t.output + t.reasoning);
        if step_out == 0 {
            continue;
        }
        // Prefer pure decode time (`first_token..step_end`); if a buffered proxy flushes in <50ms,
        // fall back to `created..step_end` so burst delivery doesn't report fake 10k+ tok/s spikes.
        let mut step_ms = a.first_token.get().map_or(0, |ft| (step_end - ft).max(0));
        if step_ms < 50 && a.created > 0 && step_end > a.created {
            step_ms = step_end - a.created;
        }
        if step_ms <= 0 {
            continue;
        }
        steps += 1;
        total += step_ms;
        output += step_out;
    }
    if steps == 0 || output == 0 || total <= 0 {
        return None;
    }
    Some(output as f64 / (total as f64 / 1000.0))
}

/// Whether the session has no idle markers, so a turn starts at its nearest prompt
/// (`SessionTurn.legacy`).
fn legacy(messages: &[Message]) -> bool {
    !messages.iter().any(idle)
}

/// Where the turn ending before `end` starts (`inputIndex`, `session-turn.ts:69-82`): the nearest
/// input in legacy sessions, otherwise the first input after the previous idle marker.
///
/// The transcript drops synthetic messages Desktop shows nothing for (a quiet shell's report),
/// so a turn one of those started finds no input after its idle marker: the marker bounds it
/// instead, where the dropped message sat, rather than reaching back over the whole session.
fn input_index(messages: &[Message], end: usize, legacy: bool) -> Option<usize> {
    let mut found = None;
    for i in (0..end).rev() {
        let m = &messages[i];
        if idle(m) {
            return found.or(Some(i));
        }
        if !input(m) {
            continue;
        }
        if legacy {
            return Some(i);
        }
        found = Some(i);
    }
    found
}

fn idle(m: &Message) -> bool {
    matches!(m, Message::Notice(Notice { kind: NoticeKind::Idle, .. }))
}

/// A `user` or `synthetic` message: a prompt, or what a run started from without one (a
/// restart, a background shell or subagent's report, a job's).
fn input(m: &Message) -> bool {
    matches!(m, Message::User { .. } | Message::Notice(Notice { kind: NoticeKind::Restart | NoticeKind::Finished(_) | NoticeKind::Job { .. }, .. }))
}
