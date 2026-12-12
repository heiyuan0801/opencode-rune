//! Read-only team presentation. A delivery receipt, an idle session and a
//! worker report are all distinct from a successful terminal task decision.

use opencode_kit::model::Pending;
use rune::Color;
use serde_json::Value;

use super::state::{TeamView, TeamWorkerView, WorkerStatus};
use crate::App;
use crate::palette::Pal;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Outcome {
    Succeeded,
    Failed,
    Interrupted,
    Cancelled,
    Reviewed,
    Unknown,
}

impl Outcome {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Succeeded => "已完成",
            Self::Failed => "失败",
            Self::Interrupted => "已中断",
            Self::Cancelled => "已撤回",
            Self::Reviewed => "已核对",
            Self::Unknown => "结果未知",
        }
    }

    pub(super) fn color(self, p: &Pal) -> Color {
        match self {
            Self::Succeeded => p.success,
            Self::Failed => p.danger,
            Self::Interrupted | Self::Cancelled => p.warning,
            Self::Reviewed => p.info,
            Self::Unknown => p.faint,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Decision {
    pub order: u64,
    pub at: i64,
    pub outcome: Outcome,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Progress {
    pub current: Option<u64>,
    pub started_at: Option<i64>,
    pub next: Option<u64>,
    pub recent: Box<[Decision]>,
}

impl Progress {
    pub(super) fn parse(v: &Value) -> Self {
        let positive = |key: &str| v[key].as_u64().filter(|&n| n > 0);
        let records = v["recent"].as_array().map_or(&[][..], Vec::as_slice);
        let recent = records[records.len().saturating_sub(8)..].iter().filter_map(|entry| {
            let outcome = match entry["outcome"].as_str()? {
                "succeeded" => Outcome::Succeeded,
                "failed" => Outcome::Failed,
                "interrupted" => Outcome::Interrupted,
                "cancelled" => Outcome::Cancelled,
                "reviewed" => Outcome::Reviewed,
                "cleared" => return None,
                _ => Outcome::Unknown,
            };
            Some(Decision { order: entry["order"].as_u64()?, at: entry["at"].as_i64()?, outcome })
        }).collect();
        Self {
            current: positive("currentOrder"),
            started_at: v["startedAt"].as_i64().filter(|&at| at > 0),
            next: positive("nextOrder"),
            recent,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Activity {
    Idle,
    Sending,
    Running,
    Queued,
    Stopping,
    Paused,
    Review,
    Approval,
    Answer,
    Model,
    Failed,
    Done,
    Interrupted,
    Reported,
    Archived,
}

// pending_for() includes the whole session family. Attribute each direct request
// to its own worker, never to siblings or to every member of the group
// (packages/app/src/session/requests/model.ts, session-permission-dock.tsx).
fn waiting(s: &App, sid: &str, children: bool) -> Option<Activity> {
    s.pending.iter().find_map(|request| {
        let source = request.session();
        if source == "global" || !(source == sid || (children && s.descends(source, sid))) {
            return None;
        }
        Some(match request {
            Pending::Permission { .. } => Activity::Approval,
            Pending::Form { .. } => Activity::Answer,
        })
    })
}

impl Activity {
    pub(super) fn lead(s: &App, team: &TeamView) -> Self {
        let id = &team.lead_session_id;
        if let Some(a) = waiting(s, id, false) { return a; }
        if s.session_executing(id) { return Self::Running; }
        if s.inbox_busy(id) { return Self::Queued; }
        match s.session_untracked(id).and_then(|i| i.outcome_str()) {
            Some("failed") => Self::Failed,
            Some("interrupted") => Self::Interrupted,
            _ => Self::Idle,
        }
    }

    pub(super) fn worker(s: &App, w: &TeamWorkerView) -> Self {
        if w.status.is_archived() { return Self::Archived; }
        if let Some(a) = waiting(s, &w.session_id, true) { return a; }
        // The compatibility status is "queued" while *also* executing a turn.
        match w.queue.phase.as_str() {
            "manual" => return Self::Paused,
            "failed" => return Self::Failed,
            "model" => return Self::Model,
            "stopFailed" | "unknown" | "legacy" => return Self::Review,
            "stopping" => return Self::Stopping,
            "external" => return Self::Running,
            "active" if matches!(w.queue.receipt.as_str(), "claimed" | "accepted") => return Self::Sending,
            "active" => return Self::Running,
            _ => {}
        }
        match w.status {
            WorkerStatus::Busy => Self::Running,
            WorkerStatus::Queued => Self::Queued,
            WorkerStatus::Stopping => Self::Stopping,
            WorkerStatus::Paused => Self::Paused,
            WorkerStatus::Review => Self::Review,
            WorkerStatus::Error => Self::Failed,
            WorkerStatus::Archived => Self::Archived,
            WorkerStatus::Idle if s.session_executing(&w.session_id) => Self::Running,
            WorkerStatus::Idle if w.queued_count != 0 => Self::Queued,
            WorkerStatus::Idle => match w.queue.progress.recent.last().map(|d| d.outcome) {
                Some(Outcome::Succeeded) => Self::Done,
                Some(Outcome::Failed) => Self::Failed,
                Some(Outcome::Interrupted) => Self::Interrupted,
                _ if w.last_report_id.is_some() => Self::Reported,
                _ => Self::Idle,
            },
        }
    }

    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Idle => "空闲",
            Self::Sending => "派发中",
            Self::Running => "进行中",
            Self::Queued => "排队中",
            Self::Stopping => "停止中",
            Self::Paused => "已暂停",
            Self::Review => "需核对",
            Self::Approval => "待授权",
            Self::Answer => "待回答",
            Self::Model => "核对模型",
            Self::Failed => "异常",
            Self::Done => "已完成",
            Self::Interrupted => "已中断",
            Self::Reported => "已回报",
            Self::Archived => "已归档",
        }
    }

    pub(super) fn color(self, p: &Pal) -> Color {
        match self {
            Self::Running | Self::Sending => p.accent,
            Self::Queued => p.info,
            Self::Stopping | Self::Paused | Self::Review | Self::Approval | Self::Answer | Self::Interrupted => p.warning,
            Self::Model | Self::Failed => p.danger,
            Self::Done => p.success,
            Self::Idle | Self::Reported | Self::Archived => p.muted,
        }
    }

    pub(super) fn needs_person(self) -> bool {
        matches!(self, Self::Paused | Self::Review | Self::Approval | Self::Answer | Self::Model)
    }

    pub(super) fn working(self) -> bool {
        matches!(self, Self::Running | Self::Sending | Self::Stopping)
    }

    pub(super) fn error(self) -> bool {
        matches!(self, Self::Model | Self::Failed | Self::Interrupted)
    }
}

pub(super) fn has_queue(w: &TeamWorkerView) -> bool {
    !w.status.is_archived() && (w.status != WorkerStatus::Idle || w.queued_count > 0)
}

pub(super) fn can_stop(w: &TeamWorkerView) -> bool {
    matches!(w.status, WorkerStatus::Busy | WorkerStatus::Queued)
        || (w.status == WorkerStatus::Review && w.queue.phase != "legacy")
}

pub(super) fn can_archive(w: &TeamWorkerView) -> bool {
    w.status == WorkerStatus::Idle && w.queued_count == 0
}
