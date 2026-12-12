//! Sidebar multi-worker team tree mounted between `sidebar-actions` and `sidebar-list`.

use opencode_feature_settings::SettingsHost as _;
use opencode_ui::focus::FocusExt;
use rune::{Color, El, TextStyle, Tx, col, el, icon, row, spacer, text};
use rune_theme_opencode::icons as ic;

use super::state::{TeamView, TeamWorkerView, WorkerStatus};
use crate::App;
use crate::palette::Pal;

const SECTION_TITLE: TextStyle = TextStyle::new(11.5, 600.0).lh(14.0);
const COUNT_FONT: TextStyle = TextStyle::new(10.5, 550.0).lh(12.0).features("\"tnum\"");
const ROW_LABEL: TextStyle = TextStyle::new(12.5, 500.0).lh(16.0);
const ROW_META: TextStyle = TextStyle::new(11.0, 440.0).lh(14.0);
const ACTION_BTN: TextStyle = TextStyle::new(11.0, 530.0).lh(14.0);

pub(crate) fn status_color(p: &Pal, status: WorkerStatus) -> Color {
    match status {
        WorkerStatus::Busy | WorkerStatus::Stopping | WorkerStatus::Paused => p.warning,
        WorkerStatus::Idle => p.success,
        WorkerStatus::Queued => p.info,
        WorkerStatus::Error | WorkerStatus::Review => p.danger,
        WorkerStatus::Archived => p.faint,
    }
}

pub(crate) fn status_dot(p: &Pal, status: WorkerStatus) -> El {
    el().size(6.0, 6.0).radius(3.0).fill(status_color(p, status))
}

pub(crate) fn short_worker_meta(s: &App, w: &TeamWorkerView) -> String {
    if matches!(w.status, WorkerStatus::Paused | WorkerStatus::Review | WorkerStatus::Stopping) {
        return w.status.label().to_owned();
    }
    if !w.role.trim().is_empty() {
        return w.role.trim().to_owned();
    }
    if w.model_key.is_empty() {
        return String::new();
    }
    if let Some(m) = s.models().iter().find(|m| m.key.as_ref() == w.model_key.as_str()) {
        return m.name.to_string();
    }
    w.model_key.split_once(':').map_or(w.model_key.as_str(), |(_, id)| id).to_owned()
}

fn lead_row(p: &Pal, team: &TeamView, active_sid: Option<&str>) -> El {
    let selected = active_sid == Some(team.lead_session_id.as_str());
    let title = if team.lead_title.trim().is_empty() {
        "主控 Lead".to_owned()
    } else {
        team.lead_title.trim().to_owned()
    };
    let count = team.visible_worker_count();
    let sid = team.lead_session_id.clone();
    let badge = row()
        .h(16.0)
        .px(5.0)
        .center()
        .radius(8.0)
        .fill(if selected { p.layer3 } else { p.layer2 })
        .child(text(count.to_string()).font(COUNT_FONT).color(p.muted));

    let mut r = row()
        .key(format!("sidebar-team-lead-{}", team.id))
        .role("button")
        .label(format!("主控: {title}"))
        .w_full()
        .h(26.0)
        .px(8.0)
        .gap(6.0)
        .center_y()
        .radius(6.0)
        .focus_inset(p)
        .on_press(move |s: &mut App, tx: &mut Tx| s.open_session_by_id(&sid, tx))
        .child(icon(&ic::OUTLINE_BRAIN, 14.0).color(if selected { p.accent } else { p.icon_muted }))
        .child(text(title).font(ROW_LABEL).color(p.text).grow(1.0).shrink().min_w(0.0).truncate())
        .child(badge);
    r = if selected { r.fill(p.row_active) } else { r.hover(p.hover).press(p.pressed) };
    r
}

fn worker_row(s: &App, p: &Pal, w: &TeamWorkerView, active_sid: Option<&str>) -> El {
    let selected = active_sid == Some(w.session_id.as_str());
    let meta = short_worker_meta(s, w);
    let sid = w.session_id.clone();
    let mut r = row()
        .key(format!("sidebar-team-worker-{}", w.id))
        .role("button")
        .label(format!("Worker {} ({})", w.label, w.status.label()))
        .w_full()
        .h(24.0)
        .pl(18.0)
        .pr(6.0)
        .gap(6.0)
        .center_y()
        .radius(5.0)
        .focus_inset(p)
        .on_press(move |s: &mut App, tx: &mut Tx| s.open_session_by_id(&sid, tx))
        .child(status_dot(p, w.status))
        .child(text(w.label.clone()).font(ROW_LABEL).color(if selected { p.text } else { p.muted }).shrink().truncate());
    if let Some(note) = w.queue.help() { r = r.help(note); }
    if !meta.is_empty() {
        r = r.child(text(meta).font(ROW_META).color(p.faint).grow(1.0).shrink().min_w(0.0).truncate());
    } else {
        r = r.child(spacer());
    }
    if w.queued_count > 0 {
        r = r.child(
            row()
                .h(15.0)
                .px(4.0)
                .center()
                .radius(7.5)
                .fill(p.info.alpha(0.16))
                .child(text(format!("+{}", w.queued_count)).font(COUNT_FONT).color(p.info)),
        );
    }
    if selected { r.fill(p.row_active) } else { r.hover(p.hover).press(p.pressed) }
}

/// Renders the sidebar multi-worker collaboration section when at least one team is active.
pub(crate) fn view(s: &App, p: &Pal) -> Option<El> {
    if !s.live() {
        return None;
    }
    let teams = s.active_teams();
    let active_sid = s.active_session_id();

    let notice = s.team_sync_notice();
    if teams.is_empty() && notice.is_none() {
        return None;
    }

    let target_lead = active_sid
        .and_then(|sid| teams.iter().find(|t| t.contains_session(sid)))
        .or_else(|| teams.first())
        .map(|t| t.lead_session_id.clone())
        .unwrap_or_default();

    let refresh_btn = row()
        .key("sidebar-team-refresh")
        .role("button")
        .label("刷新团队状态")
        .help("刷新团队状态")
        .help_above()
        .size(20.0, 20.0)
        .center()
        .radius(4.0)
        .focus_inset(p)
        .hover(p.hover)
        .press(p.pressed)
        .on_press(|s: &mut App, tx: &mut Tx| {
            s.refresh_teams();
            tx.instant();
        })
        .child(icon(&ic::REFRESH, 12.0).color(p.icon_muted));

    let add_btn = row()
        .key("sidebar-team-add")
        .role("button")
        .label("添加 Worker")
        .h(20.0)
        .px(6.0)
        .gap(3.0)
        .center_y()
        .radius(5.0)
        .fill(p.layer2)
        .hover(p.hover)
        .press(p.pressed)
        .focus_inset(p)
        .on_press(move |s: &mut App, tx: &mut Tx| {
            if !target_lead.is_empty() {
                s.open_create_worker_modal(target_lead.clone(), tx);
            }
        })
        .child(icon(&ic::PLUS, 11.0).color(p.icon_muted))
        .child(text("Worker").font(ACTION_BTN).color(p.text));

    let mut header = row()
        .key("sidebar-team-header")
        .w_full()
        .h(22.0)
        .px(6.0)
        .gap(5.0)
        .center_y()
        .child(icon(&ic::OUTLINE_BRAIN, 13.0).color(p.accent))
        .child(text("团队协作").font(SECTION_TITLE).color(p.text))
        .child(
            row()
                .h(15.0)
                .px(5.0)
                .center()
                .radius(7.5)
                .fill(p.layer2)
                .child(text(teams.len().to_string()).font(COUNT_FONT).color(p.muted)),
        )
        .child(spacer())
        .child(refresh_btn);
    if !teams.is_empty() && notice.is_none() {
        header = header.child(add_btn);
    }

    let mut tree = col().key("sidebar-team-tree").w_full().gap(2.0);
    if let Some(label) = notice {
        tree = tree.child(text(label).key("sidebar-team-status").role("status").font(ROW_META).color(p.warning).wrap());
    }
    for team in &teams {
        tree = tree.child(lead_row(p, team, active_sid));
        let workers: Vec<El> = team.visible_workers().map(|w| worker_row(s, p, w, active_sid)).collect();
        if !workers.is_empty() {
            tree = tree.child(col().key(format!("sidebar-team-workers-{}", team.id)).w_full().gap(1.0).children(workers));
        } else {
            let lead_sid = team.lead_session_id.clone();
            tree = tree.child(
                row()
                    .key(format!("sidebar-team-empty-{}", team.id))
                    .role("button")
                    .label("用 /orchestration 拆解任务")
                    .w_full()
                    .h(24.0)
                    .pl(18.0)
                    .pr(6.0)
                    .gap(5.0)
                    .center_y()
                    .radius(5.0)
                    .focus_inset(p)
                    .hover(p.hover)
                    .press(p.pressed)
                    .on_press(move |s: &mut App, tx: &mut Tx| {
                        s.open_session_by_id(&lead_sid, tx);
                        s.prefill_orchestration(tx);
                    })
                    .child(text("输入 /orchestration 自动拆解派工").font(ROW_META).color(p.faint).truncate()),
            );
        }
    }

    Some(
        col()
            .key("sidebar-team-section")
            .w_full()
            .mt(8.0)
            .padding(6.0)
            .gap(6.0)
            .radius(8.0)
            .fill(p.layer1)
            .border(0.5, p.border_muted)
            .child(header)
            .child(tree),
    )
}
