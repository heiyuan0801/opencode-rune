//! Compact telemetry strip rendered below the composer for an active session:
//! turn input/output/reasoning/cache tokens, streaming tok/s, turn duration, and context usage.

mod progress;

use std::hash::{Hash, Hasher};

use opencode_kit::model::{Message, NoticeKind, Tokens};
use rune::{El, TextStyle, el, row, spacer, text};

use crate::App;
use crate::palette::Pal;

const STRIP_FONT: TextStyle = TextStyle::new(11.5, 440.0).lh(15.0);

fn format_compact_tokens(n: u64) -> String {
    if n >= 1_000_000 {
        format!("{:.1}M", n as f64 / 1_000_000.0)
    } else if n >= 1_000 {
        format!("{:.1}k", n as f64 / 1_000.0)
    } else {
        n.to_string()
    }
}

fn format_duration_ms(ms: i64) -> String {
    let ms = ms.max(0);
    if ms < 60_000 {
        format!("{:.1}s", ms as f64 / 1000.0)
    } else {
        let secs = (ms as f64 / 1000.0).round() as i64;
        format!("{}m {}s", secs / 60, secs % 60)
    }
}

struct TurnSummary {
    input: u64,
    output: u64,
    reasoning: u64,
    cache_read: u64,
    cache_write: u64,
    duration_ms: Option<i64>,
    tps: Option<f64>,
}

struct StripMetrics {
    context_used: u64,
    context_limit: Option<u64>,
    percent: Option<u32>,
    input: u64,
    output: u64,
    reasoning: u64,
    cache_read: u64,
    cache_write: u64,
    duration_ms: Option<i64>,
    tps: Option<f64>,
}

fn last_turn_summary(messages: &[Message]) -> Option<TurnSummary> {
    let last_ai = messages.iter().rposition(|m| matches!(m, Message::Assistant(_)))?;
    let prompt = messages[..last_ai]
        .iter()
        .rposition(|m| matches!(m, Message::User { .. } | Message::Note { .. }));
    let started = prompt.and_then(|i| match &messages[i] {
        Message::User { id, .. } => opencode_kit::model::user_created(id),
        _ => None,
    });
    let from = prompt.map_or(0, |i| i + 1);
    let first_step = messages[from..=last_ai].iter().find_map(|m| match m {
        Message::Assistant(a) if a.created > 0 => Some(a.created),
        _ => None,
    });
    let done = messages[from..=last_ai].iter().rev().find_map(|m| match m {
        Message::Assistant(a) => a.completed.get(),
        _ => None,
    });
    let duration_ms = done.zip(started.or(first_step)).map(|(done, since)| (done - since).max(0));

    let mut input = 0u64;
    let mut output = 0u64;
    let mut reasoning = 0u64;
    let mut cache_read = 0u64;
    let mut cache_write = 0u64;
    for msg in &messages[from..=last_ai] {
        if let Message::Assistant(a) = msg
            && let Some(tok) = a.tokens()
        {
            input = input.saturating_add(tok.input);
            output = output.saturating_add(tok.output);
            reasoning = reasoning.saturating_add(tok.reasoning);
            cache_read = cache_read.saturating_add(tok.cache_read);
            cache_write = cache_write.saturating_add(tok.cache_write);
        }
    }
    let tps = opencode_kit::model::turn::tokens_per_second(messages, last_ai);
    Some(TurnSummary {
        input,
        output,
        reasoning,
        cache_read,
        cache_write,
        duration_ms,
        tps,
    })
}

fn collect_metrics(s: &App, session_id: &str, live: bool) -> Option<StripMetrics> {
    let info = s.session_untracked(session_id)?;
    let transcript = rune::Tracked::untracked(&s.transcripts).get(session_id)?;
    let last = crate::plugin_host::services::session::last_usage_for(s, info, Some(transcript))?;
    let (assistant, tokens): (&opencode_kit::model::Assistant, Tokens) = last;
    let messages = &transcript.messages[..transcript.visible_len(info.revert())];
    // A new prompt can arrive before the server reports a single token.
    // Never attribute the previous reply's counters to the new turn.
    let visible = if live {
        let start = messages.iter().rposition(|m| match m {
            Message::User { .. } | Message::Note { .. } | Message::Compaction(_) => true,
            Message::Notice(n) => matches!(n.kind, NoticeKind::Idle(_) | NoticeKind::Restart),
            Message::Assistant(_) => false,
        }).map_or(0, |i| i + 1);
        &messages[start..]
    } else {
        messages
    };
    let turn = last_turn_summary(visible);
    let has_turn_tokens = turn.as_ref().is_some_and(|u| {
        u.input > 0 || u.output > 0 || u.reasoning > 0 || u.cache_read > 0 || u.cache_write > 0
    });
    if live && !has_turn_tokens { return None; }
    let context_used = tokens
        .input
        .saturating_add(tokens.output)
        .saturating_add(tokens.reasoning)
        .saturating_add(tokens.cache_read)
        .saturating_add(tokens.cache_write);
    let model_ref = assistant.model.as_deref()
        .filter(|m| !m.id.is_empty())
        .or_else(|| info.model.as_deref().filter(|m| !m.id.is_empty()));
    let context_limit = model_ref.and_then(|m| {
        let key = format!("{}:{}", m.provider, m.id);
        s.composer_ext.pickers.effective_limit(&key)
    });
    let percent = context_limit.map(|lim| ((context_used as f64 / lim as f64) * 100.0).round().clamp(0.0, 100.0) as u32);
    let (input, output, reasoning, cache_read, cache_write) = match (&turn, has_turn_tokens) {
        (Some(u), true) => (u.input, u.output, u.reasoning, u.cache_read, u.cache_write),
        _ => (tokens.input, tokens.output, tokens.reasoning, tokens.cache_read, tokens.cache_write),
    };
    let duration_ms = turn.as_ref().and_then(|u| u.duration_ms);
    let tps = turn.as_ref().and_then(|u| u.tps);
    Some(StripMetrics {
        context_used,
        context_limit,
        percent,
        input,
        output,
        reasoning,
        cache_read,
        cache_write,
        duration_ms,
        tps,
    })
}

/// Narrow untracked stamp for `composer_dock_hash` so token/cache/speed/duration updates refresh
/// the strip without subscribing `composer-dock` to unrelated transcript streaming ticks.
pub(super) fn stamp(s: &App) -> u64 {
    let crate::Route::Session { id, .. } = &*s.route else { return 0 };
    // No full turn scan on streaming frames. Live token counters refresh on
    // the next second or activity transition. Idle stats stay exact.
    if let Some(active) = progress::current(s, id) {
        // Subscribe only to the coarse UI clock while this dock is visible.
        let _ = s.now_second_ms();
        let mut h = rustc_hash::FxHasher::default();
        active.hash(&mut h);
        return h.finish() | 1;
    }
    let Some(m) = collect_metrics(s, id, false) else { return 0 };
    let mut h = rustc_hash::FxHasher::default();
    (
        m.context_used,
        m.context_limit,
        m.input,
        m.output,
        m.reasoning,
        m.cache_read,
        m.cache_write,
        m.duration_ms,
        m.tps.map(|v| (v * 10.0).round() as i64),
    )
        .hash(&mut h);
    h.finish() | 1
}

/// Compact telemetry strip under the composer showing turn tokens, cache, streaming speed,
/// elapsed duration, and context usage, aligned to the composer's exact width (`dock_w()`).
pub(super) fn view(s: &App, p: &Pal) -> Option<El> {
    let crate::Route::Session { id, .. } = &*s.route else { return None };
    let font = STRIP_FONT.features("\"tnum\"");
    let active = progress::current(s, id);
    let mut strip = row().key("composer-usage-strip").w_full().max_w(session_view::style::dock_w())
        .pt(6.0).px(4.0).gap(12.0).center_y();
    if let Some(status) = active {
        strip = strip.child(status.view(p, font));
        if s.narrow() || s.layout.narrow.sm() { return Some(strip); }
    }
    let Some(m) = collect_metrics(s, id, active.is_some()) else { return active.map(|_| strip); };
    let ctx_color = match m.percent {
        Some(pct) if pct >= 90 => p.danger,
        Some(pct) if pct >= 75 => p.warning,
        _ => p.muted,
    };
    if active.is_some() {
        // The flexible column gives up space first in a split preview. A
        // decode rate only appears when the server supplied timing data.
        use std::fmt::Write as _;
        let mut summary = String::with_capacity(96);
        if let Some(tps) = m.tps { let _ = write!(summary, "{tps:.1} tok/s · "); }
        let _ = write!(summary, "输出 {} · 输入 {}", format_compact_tokens(m.output), format_compact_tokens(m.input));
        if m.reasoning > 0 { let _ = write!(summary, " · 思考 {}", format_compact_tokens(m.reasoning)); }
        if m.cache_read > 0 { let _ = write!(summary, " · 缓存 {}", format_compact_tokens(m.cache_read)); }
        if m.cache_write > 0 { let _ = write!(summary, " · 写 {}", format_compact_tokens(m.cache_write)); }
        strip = strip.child(text(summary).key("usage-live").font(font).color(p.faint)
            .grow(1.0).w(0.0).min_w(0.0).truncate_fade());
        if let Some(pct) = m.percent {
            strip = strip.child(text(format!("上下文 {pct}%")).font(font).color(ctx_color));
        }
        return Some(strip);
    }

    let mut left_parts: Vec<String> = Vec::new();
    let io = if m.reasoning > 0 {
        format!(
            "输入 {} · 输出 {} · 思考 {}",
            format_compact_tokens(m.input),
            format_compact_tokens(m.output),
            format_compact_tokens(m.reasoning)
        )
    } else {
        format!("输入 {} · 输出 {}", format_compact_tokens(m.input), format_compact_tokens(m.output))
    };
    left_parts.push(io);

    if m.cache_read > 0 || m.cache_write > 0 {
        let cache = match (m.cache_read > 0, m.cache_write > 0) {
            (true, true) => format!("缓存 {} / 写 {}", format_compact_tokens(m.cache_read), format_compact_tokens(m.cache_write)),
            (true, false) => format!("缓存 {}", format_compact_tokens(m.cache_read)),
            (false, true) => format!("缓存写 {}", format_compact_tokens(m.cache_write)),
            (false, false) => String::new(),
        };
        left_parts.push(cache);
    }

    if let Some(tps) = m.tps {
        left_parts.push(format!("{tps:.1} tok/s"));
    }

    if let Some(ms) = m.duration_ms {
        left_parts.push(format!("耗时 {}", format_duration_ms(ms)));
    }

    let left_summary = text(left_parts.join(" \u{00b7} "))
        .key("usage-summary")
        .font(font)
        .color(p.faint)
        .truncate()
        .shrink()
        .min_w(0.0);

    let ctx_label = match (m.context_limit, m.percent) {
        (Some(lim), Some(pct)) => format!("上下文 {} / {} ({pct}%)", format_compact_tokens(m.context_used), format_compact_tokens(lim)),
        _ => format!("上下文 {}", format_compact_tokens(m.context_used)),
    };
    let mut ctx_group = row().key("usage-context").gap(6.0).center_y();
    if let Some(pct) = m.percent {
        let fill_w = ((pct.min(100) as f32 / 100.0) * 32.0).max(if pct > 0 { 2.0 } else { 0.0 });
        let bar = el()
            .key("usage-ctx-bar")
            .size(32.0, 5.0)
            .radius(2.5)
            .fill(p.layer2)
            .clip_rounded(2.5)
            .child(el().w(fill_w).h(5.0).fill(ctx_color));
        ctx_group = ctx_group.child(bar);
    }
    ctx_group = ctx_group.child(text(ctx_label).font(font).color(ctx_color));

    Some(strip.child(left_summary).child(spacer()).child(ctx_group))
}
