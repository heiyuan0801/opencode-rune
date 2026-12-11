//! Compact telemetry strip rendered below the composer for an active session:
//! context usage percentage & tokens, cache read/write tokens, input/output tokens, and turn duration.

use std::hash::{Hash, Hasher};

use opencode_kit::model::{Message, Tokens, Transcript};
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
}

fn last_turn_duration_ms(t: &Transcript) -> Option<i64> {
    let last_ai = t.messages.iter().rposition(|m| matches!(m, Message::Assistant(_)))?;
    let prompt = t.messages[..last_ai]
        .iter()
        .rposition(|m| matches!(m, Message::User { .. } | Message::Note { .. }));
    let started = prompt.and_then(|i| match &t.messages[i] {
        Message::User { id, .. } => opencode_kit::model::user_created(id),
        _ => None,
    });
    let from = prompt.map_or(0, |i| i + 1);
    let first_step = t.messages[from..=last_ai].iter().find_map(|m| match m {
        Message::Assistant(a) if a.created > 0 => Some(a.created),
        _ => None,
    });
    let done = t.messages[from..=last_ai].iter().rev().find_map(|m| match m {
        Message::Assistant(a) => a.completed.get(),
        _ => None,
    })?;
    let since = started.or(first_step)?;
    Some((done - since).max(0))
}

fn collect_metrics(s: &App, session_id: &str) -> Option<StripMetrics> {
    let info = s.session_untracked(session_id)?;
    let transcript = rune::Tracked::untracked(&s.transcripts).get(session_id);
    let last = crate::plugin_host::services::session::last_usage_for(s, info, transcript);
    let (assistant, tokens): (Option<&opencode_kit::model::Assistant>, Tokens) = match last {
        Some((a, tok)) => (Some(a), tok),
        None => return None,
    };
    let context_used = tokens
        .input
        .saturating_add(tokens.output)
        .saturating_add(tokens.reasoning)
        .saturating_add(tokens.cache_read)
        .saturating_add(tokens.cache_write);
    let model_ref = assistant
        .and_then(|a| a.model.as_deref())
        .filter(|m| !m.id.is_empty())
        .or_else(|| info.model.as_deref().filter(|m| !m.id.is_empty()));
    let context_limit = model_ref.and_then(|m| {
        let key = format!("{}:{}", m.provider, m.id);
        s.composer_ext.pickers.effective_limit(&key)
    });
    let percent = context_limit.map(|lim| ((context_used as f64 / lim as f64) * 100.0).round().clamp(0.0, 100.0) as u32);
    let duration_ms = transcript.and_then(last_turn_duration_ms);
    Some(StripMetrics {
        context_used,
        context_limit,
        percent,
        input: tokens.input,
        output: tokens.output,
        reasoning: tokens.reasoning,
        cache_read: tokens.cache_read,
        cache_write: tokens.cache_write,
        duration_ms,
    })
}

/// Narrow untracked stamp for `composer_dock_hash` so token/cache/duration updates refresh the strip
/// without subscribing `composer-dock` to unrelated transcript streaming ticks.
pub(super) fn stamp(s: &App) -> u64 {
    let crate::Route::Session { id, .. } = &*s.route else { return 0 };
    let Some(m) = collect_metrics(s, id) else { return 0 };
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
    )
        .hash(&mut h);
    h.finish() | 1
}

/// Compact telemetry strip under the composer showing context usage, cache tokens, input/output
/// tokens, and elapsed seconds for the active session.
pub(super) fn view(s: &App, p: &Pal) -> Option<El> {
    let crate::Route::Session { id, .. } = &*s.route else { return None };
    let m = collect_metrics(s, id)?;
    let font = STRIP_FONT.features("\"tnum\"");

    let mut parts: Vec<El> = Vec::new();
    let push_sep = |parts: &mut Vec<El>, idx: usize| {
        if !parts.is_empty() {
            parts.push(text("\u{00b7}").key(format!("sep-{idx}")).font(font).color(p.faint));
        }
    };

    // Token breakdown: input / output (+ reasoning when present)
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
    parts.push(text(io).key("usage-io").font(font).color(p.faint));

    // Cache tokens
    if m.cache_read > 0 || m.cache_write > 0 {
        push_sep(&mut parts, 1);
        let cache = match (m.cache_read > 0, m.cache_write > 0) {
            (true, true) => format!("缓存读 {} / 写 {}", format_compact_tokens(m.cache_read), format_compact_tokens(m.cache_write)),
            (true, false) => format!("缓存命中 {}", format_compact_tokens(m.cache_read)),
            (false, true) => format!("缓存写 {}", format_compact_tokens(m.cache_write)),
            (false, false) => String::new(),
        };
        parts.push(text(cache).key("usage-cache").font(font).color(p.faint));
    }

    // Last turn elapsed seconds
    if let Some(ms) = m.duration_ms {
        push_sep(&mut parts, 2);
        parts.push(text(format!("耗时 {}", format_duration_ms(ms))).key("usage-duration").font(font).color(p.faint));
    }

    // Context window usage + mini progress bar
    push_sep(&mut parts, 3);
    let ctx_color = match m.percent {
        Some(pct) if pct >= 90 => p.danger,
        Some(pct) if pct >= 75 => p.warning,
        _ => p.muted,
    };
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
    parts.push(ctx_group);

    Some(
        row()
            .key("composer-usage-strip")
            .w_full()
            .max_w(880.0)
            .pt(6.0)
            .px(4.0)
            .gap(6.0)
            .center_y()
            .child(spacer())
            .children(parts),
    )
}
