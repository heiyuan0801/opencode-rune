//! Member rows show observed task milestones, with no time-based progress estimate.

use opencode_ui::style::single_line_title;
use rune::{El, LocalTime, Tx, col, el, row, spacer, text};

use super::{LABEL, META, button, current, leave};
use crate::App;
use crate::palette::Pal;
use crate::team::activity::{Activity, Decision, Outcome, can_archive, can_stop, has_queue};
use crate::team::create_modal::model_display;
use crate::team::queue;
use crate::team::state::TeamWorkerView;

pub(super) fn status(p: &Pal, state: Activity) -> El {
    let ink = state.color(p);
    row().h(22.0).px(7.0).gap(5.0).center_y().radius(6.0).fill(ink.alpha(0.10))
        .child(el().size(6.0, 6.0).radius(3.0).fill(ink))
        .child(text(state.label()).font(LABEL).color(ink))
}

pub(super) fn model_line(s: &App, p: &Pal, key: &str, variant: &str) -> El {
    let (group, name) = model_display(s, Some(key));
    let provider = group.as_deref().or_else(|| key.split_once(':').map(|(provider, _)| provider));
    let mut value = name;
    if !variant.is_empty() && variant != "default" {
        value.push_str(" · ");
        value.push_str(variant);
    }
    if let Some(provider) = provider.filter(|s| !s.is_empty()) {
        value.push_str("  /  ");
        value.push_str(provider);
    }
    let tip = if key.is_empty() { value.clone() } else { format!("{value}\n{key}") };
    text(value).font(META).color(p.muted).shrink().min_w(0.0).truncate().help(tip)
}

fn when(ms: i64) -> String {
    opencode_i18n::date::format(opencode_i18n::date::Style::MonthDayTime, opencode_ui::style::moment(LocalTime::at(ms)))
}

fn milestone(w: &TeamWorkerView) -> Option<String> {
    let q = &w.queue;
    let mut parts = Vec::new();
    if let Some(n) = q.progress.current {
        parts.push(format!("当前任务 #{n}"));
    }
    let evidence = match q.receipt.as_str() {
        "claimed" => "已领取，等待回执",
        "accepted" => "已接收，等待投递",
        "delivered" => "已投递",
        _ if q.phase == "external" => "会话中有其他任务在执行",
        _ => "",
    };
    if !evidence.is_empty() { parts.push(evidence.to_owned()); }
    if let Some(ms) = q.progress.started_at {
        parts.push(format!("{} 领取", when(ms)));
    }
    if w.queued_count > 0 {
        let suffix = if q.phase == "legacy" { "项待核对" } else { "项待发" };
        parts.push(format!("{} {suffix}", w.queued_count));
    }
    if let Some(n) = q.progress.next {
        parts.push(format!("下一项 #{n}"));
    }
    (!parts.is_empty()).then(|| parts.join("  ·  "))
}

fn history(p: &Pal, records: &[Decision]) -> Option<El> {
    let last = records.last()?;
    let succeeded = records.iter().filter(|d| d.outcome == Outcome::Succeeded).count();
    let caption = format!("最近 {} 条记录，完成 {succeeded} 条", records.len());
    let mut marks = row().gap(3.0).center_y().label(caption.clone());
    for task in records {
        let note = format!("任务 #{}  ·  {}  ·  {}", task.order, task.outcome.label(), when(task.at));
        marks = marks.child(el().size(10.0, 8.0).radius(2.0).fill(task.outcome.color(p)).help(note));
    }
    let last_label = format!("上次 #{}  ·  {}  ·  {}", last.order, last.outcome.label(), when(last.at));
    let mut line = row().w_full().gap(7.0).center_y().flex_wrap()
        .child(text(last_label).font(META).color(last.outcome.color(p)));
    if records.len() > 1 {
        line = line.child(spacer()).child(marks).child(text(caption).font(META).color(p.muted));
    }
    Some(line)
}

fn controls(p: &Pal, w: &TeamWorkerView, state: Activity, mutable: bool) -> El {
    let sid = w.session_id.clone();
    let caption = match state {
        Activity::Approval => "查看授权",
        Activity::Answer => "查看问题",
        _ => "打开会话",
    };
    let mut actions = row().w_full().center_y().gap(5.0).flex_wrap().pt(2.0);
    if !sid.is_empty() {
        actions = actions.child(button(p, format!("team-jump-{}", w.id), caption, p.accent)
            .on_press(move |s: &mut App, tx: &mut Tx| leave(s, tx, |s, tx| s.open_session_by_id(&sid, tx))));
    }
    if !mutable { return actions; }
    if has_queue(w) {
        let wid = w.id.clone();
        let name = if state.needs_person() { "核对队列" } else { "任务队列" };
        actions = actions.child(button(p, format!("team-queue-{}", w.id), name, p.text)
            .on_press(move |s: &mut App, tx: &mut Tx| leave(s, tx, |s, tx| queue::open(s, &wid, false, tx))));
    }
    if can_stop(w) {
        let wid = w.id.clone();
        actions = actions.child(button(p, format!("team-stop-{}", w.id), "中断", p.danger)
            .help("中断当前任务并保留待发队列")
            .on_press(move |s: &mut App, tx: &mut Tx| leave(s, tx, |s, tx| queue::open(s, &wid, true, tx))));
    } else if can_archive(w) && !state.needs_person() && !state.working() {
        let wid = w.id.clone();
        let sid = w.session_id.clone();
        actions = actions.child(button(p, format!("team-archive-{}", w.id), "归档", p.muted)
            .on_press(move |s: &mut App, tx: &mut Tx| {
                let lead = current(s).filter(|_| s.active_session_id() == Some(sid.as_str())).map(|t| t.lead_session_id.clone());
                leave(s, tx, |s, tx| s.archive_worker(wid.clone(), lead, tx));
            }));
    }
    actions
}

pub(super) fn view(s: &App, p: &Pal, w: &TeamWorkerView, state: Activity, narrow: bool, mutable: bool) -> El {
    let role = single_line_title(&w.role, "未指定角色");
    let name = single_line_title(&w.label, "智能体");
    let selected = s.active_session_id() == Some(w.session_id.as_str());
    let mut title = row().w_full().center_y().gap(7.0)
        .child(text(name.to_string()).font(LABEL).color(p.text).shrink().min_w(0.0).truncate().help(name.into_owned()));
    if !narrow {
        title = title.child(text(role.to_string()).font(META).color(p.muted).shrink().min_w(0.0).truncate().help(role.to_string()));
    }
    title = title.child(spacer()).child(status(p, state));
    let mut card = col().key(format!("team-overview-worker-{}", w.id))
        .w_full().padding(12.0).gap(6.0).radius(9.0).fill(p.layer1)
        .border(1.0, if selected { p.accent.alpha(0.55) } else { p.border_muted }).border_layout()
        .child(title);
    if narrow {
        card = card.child(text(role.into_owned()).font(META).color(p.muted).wrap());
    }
    let mut model = row().w_full().gap(6.0).center_y()
        .child(model_line(s, p, &w.model_key, &w.variant));
    if let Some(path) = &w.worktree {
        model = model.child(text("独立工作区").font(META).color(p.muted).help(path.clone()));
    }
    card = card.child(model);
    if let Some(detail) = milestone(w) {
        card = card.child(text(detail).font(META).color(p.text).wrap());
    }
    if let Some(note) = w.queue.help() {
        card = card.child(text(note).font(META).color(p.warning).wrap());
    }
    card = card.children(history(p, &w.queue.progress.recent));
    if !w.last_summary.trim().is_empty() {
        let label = if w.last_report_id.is_some() { "最近回报" } else { "说明" };
        let summary = single_line_title(&w.last_summary, "");
        card = card.child(text(format!("{label}　{summary}")).font(META).color(p.muted).wrap());
    }
    card.child(controls(p, w, state, mutable))
}
