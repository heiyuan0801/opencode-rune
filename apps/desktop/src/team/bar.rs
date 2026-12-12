//! Horizontal team switcher bar mounted at the top of a session participating in an active team.

use opencode_ui::focus::FocusExt;
use rune::{Color, El, TextStyle, Tx, icon, row, spacer, text};
use rune_theme_opencode::icons as ic;

use super::sidebar::{short_worker_meta, status_dot};
use super::state::{TeamView, TeamWorkerView, WorkerStatus};
use crate::App;
use crate::palette::Pal;

pub(crate) const BAR_H: f32 = 38.0;

const PILL_LABEL: TextStyle = TextStyle::new(12.0, 530.0).lh(15.0);
const PILL_META: TextStyle = TextStyle::new(11.0, 440.0).lh(14.0);
const BADGE_FONT: TextStyle = TextStyle::new(10.5, 550.0).lh(12.0).features("\"tnum\"");

fn lead_pill(p: &Pal, team: &TeamView, active: bool) -> El {
    let sid = team.lead_session_id.clone();
    let title = if team.lead_title.trim().is_empty() {
        "Lead".to_owned()
    } else {
        team.lead_title.trim().to_owned()
    };
    let mut pill = row()
        .key(format!("team-bar-lead-{}", team.id))
        .role("button")
        .label(format!("主控: {title}"))
        .h(26.0)
        .px(8.0)
        .gap(5.0)
        .center_y()
        .shrink()
        .min_w(0.0)
        .max_w(180.0)
        .radius(6.0)
        .focus_inset(p)
        .on_press(move |s: &mut App, tx: &mut Tx| s.open_session_by_id(&sid, tx))
        .child(icon(&ic::OUTLINE_BRAIN, 13.0).color(if active { p.accent } else { p.icon_muted }))
        .child(text("主控").font(PILL_LABEL).color(if active { p.accent } else { p.text }))
        .child(text(title).font(PILL_META).color(p.muted).shrink().truncate());
    if active {
        pill = pill.fill(p.layer2).border(1.0, p.accent.alpha(0.5)).border_layout();
    } else {
        pill = pill.fill(p.layer1).border(0.5, p.border_muted).border_layout().hover(p.hover).press(p.pressed);
    }
    pill
}

fn worker_pill(s: &App, p: &Pal, w: &TeamWorkerView, active: bool) -> El {
    let sid = w.session_id.clone();
    let meta = short_worker_meta(s, w);
    let mut pill = row()
        .key(format!("team-bar-worker-{}", w.id))
        .role("button")
        .label(format!("Worker {} ({})", w.label, w.status.label()))
        .h(26.0)
        .px(8.0)
        .gap(5.0)
        .center_y()
        .shrink()
        .min_w(0.0)
        .max_w(190.0)
        .radius(6.0)
        .focus_inset(p)
        .on_press(move |s: &mut App, tx: &mut Tx| s.open_session_by_id(&sid, tx))
        .child(status_dot(p, w.status))
        .child(text(w.label.clone()).font(PILL_LABEL).color(if active { p.text } else { p.muted }).shrink().truncate());
    if let Some(note) = w.queue.help() { pill = pill.help(note); }
    if !meta.is_empty() {
        pill = pill.child(text(meta).font(PILL_META).color(p.faint).shrink().truncate());
    }
    if w.queued_count > 0 {
        pill = pill.child(
            row()
                .h(15.0)
                .px(4.0)
                .center()
                .radius(7.5)
                .fill(p.info.alpha(0.16))
                .child(text(format!("+{}", w.queued_count)).font(BADGE_FONT).color(p.info)),
        );
    }
    if active {
        pill = pill.fill(p.layer2).border(1.0, p.accent.alpha(0.5)).border_layout();
    } else {
        pill = pill.fill(p.layer1).border(0.5, p.border_muted).border_layout().hover(p.hover).press(p.pressed);
    }
    pill
}

fn action_pill(
    p: &Pal,
    key: &str,
    glyph: &'static rune::Icon,
    label: &str,
    ink: Color,
    fill: Color,
    press: impl Fn(&mut App, &mut Tx) + 'static,
) -> El {
    row()
        .key(key.to_owned())
        .role("button")
        .label(label.to_owned())
        .h(24.0)
        .px(7.0)
        .gap(4.0)
        .center_y()
        .radius(5.0)
        .fill(fill)
        .hover(p.hover)
        .press(p.pressed)
        .focus_inset(p)
        .on_press(press)
        .child(icon(glyph, 12.0).color(ink))
        .child(text(label.to_owned()).font(PILL_META).color(ink))
}

/// Renders the session top team switcher bar when `session_id` belongs to an active team.
pub(crate) fn view(s: &App, p: &Pal, session_id: &str) -> Option<El> {
    if !s.live() {
        return None;
    }
    let team = s.team_for_session(session_id)?;
    let viewing_worker = team.workers.iter().find(|w| w.session_id == session_id);

    let mut pills = row()
        .key("team-bar-pills")
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .gap(6.0)
        .center_y()
        .child(lead_pill(p, &team, session_id == team.lead_session_id));

    for w in team.visible_workers() {
        pills = pills.child(worker_pill(s, p, w, session_id == w.session_id));
    }

    let mut actions = row().key("team-bar-actions").gap(4.0).center_y();
    if let Some(w) = viewing_worker {
        if !w.status.is_archived() && (w.status != WorkerStatus::Idle || w.queued_count > 0) {
            let wid = w.id.clone();
            let label = match w.status {
                WorkerStatus::Stopping => "停止中",
                WorkerStatus::Review => "待核对",
                WorkerStatus::Paused => "已暂停",
                _ => "队列",
            };
            actions = actions.child(action_pill(
                p, "team-bar-queue", &ic::MENU, label, p.accent, p.accent.alpha(0.10),
                move |s: &mut App, tx: &mut Tx| super::queue::open(s, &wid, false, tx),
            ));
        }
        if matches!(w.status, WorkerStatus::Busy | WorkerStatus::Queued)
            || (w.status == WorkerStatus::Review && w.queue.phase != "legacy")
        {
            let wid = w.id.clone();
            actions = actions.child(action_pill(
                p,
                "team-bar-interrupt",
                &ic::STOP,
                "中断",
                p.danger,
                p.danger.alpha(0.12),
                move |s: &mut App, tx: &mut Tx| super::queue::open(s, &wid, true, tx),
            ));
        } else if w.status == WorkerStatus::Idle && w.queued_count == 0 {
            let wid = w.id.clone();
            let lead_sid = team.lead_session_id.clone();
            actions = actions.child(action_pill(
                p,
                "team-bar-archive",
                &ic::ARCHIVE,
                "归档",
                p.muted,
                Color::TRANSPARENT,
                move |s: &mut App, tx: &mut Tx| s.archive_worker(wid.clone(), Some(lead_sid.clone()), tx),
            ));
        }
    }

    let lead_for_orch = team.lead_session_id.clone();
    actions = actions.child(action_pill(
        p,
        "team-bar-orchestrate",
        &ic::OUTLINE_BRAIN,
        "/orchestration",
        p.accent,
        p.accent.alpha(0.10),
        move |s: &mut App, tx: &mut Tx| {
            if s.active_session_id() != Some(lead_for_orch.as_str()) {
                s.open_session_by_id(&lead_for_orch, tx);
            }
            s.prefill_orchestration(tx);
        },
    ));

    let lead_for_add = team.lead_session_id.clone();
    actions = actions.child(action_pill(
        p,
        "team-bar-add-worker",
        &ic::PLUS,
        "添加 Worker",
        p.text,
        p.layer2,
        move |s: &mut App, tx: &mut Tx| s.open_create_worker_modal(lead_for_add.clone(), tx),
    ));

    actions = actions.child(
        row()
            .key("team-bar-refresh")
            .role("button")
            .label("刷新团队")
            .help("刷新团队状态")
            .help_above()
            .size(24.0, 24.0)
            .center()
            .radius(5.0)
            .hover(p.hover)
            .press(p.pressed)
            .focus_inset(p)
            .on_press(|s: &mut App, tx: &mut Tx| {
                s.refresh_teams();
                tx.instant();
            })
            .child(icon(&ic::REFRESH, 13.0).color(p.icon_muted)),
    );

    let team_id = team.id.clone();
    actions = actions.child(action_pill(
        p,
        "team-bar-end",
        &ic::CLOSE_SMALL,
        "结束团队",
        p.muted,
        Color::TRANSPARENT,
        move |s: &mut App, tx: &mut Tx| s.end_team(team_id.clone(), tx),
    ));

    Some(
        row()
            .key("session-team-bar")
            .w_full()
            .h(BAR_H)
            .min_h(BAR_H)
            .px(12.0)
            .gap(8.0)
            .center_y()
            .fill(p.bg_base)
            .border_sides([0.0, 0.0, 1.0, 0.0], p.border_muted)
            .child(pills)
            .child(spacer())
            .child(actions),
    )
}
