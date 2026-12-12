//! A compact live counterpart to the completed turn's token strip. Preserve
//! packages/session-ui/src/timeline-next/status.ts's blocking-state priority
//! and packages/app/src/composer/prompt-status-machine.ts's run ownership.
//! Only real streamed content or a first-token event indicates generation.

use opencode_kit::model::{Assistant, Message};
use rune::{El, TextStyle, Tracked, el, row, text};
use session_view::run_state::{LiveActivity, StepActivity, foreground_tool};
use crate::{App, palette::Pal};

#[derive(Clone, Copy, Hash)]
enum Stage<'a> {
    Label(&'static str),
    Model,
    Thinking,
    Generating,
    Tool(&'a str),
    External(&'a str),
    Delegating(usize),
    Retry(u32, u64),
    Confirm(&'static str),
    Stopping,
}

#[derive(Clone, Copy, Hash)]
pub(super) struct Progress<'a> {
    stage: Stage<'a>,
    seconds: u64,
}

pub(super) fn current<'a>(s: &'a App, id: &str) -> Option<Progress<'a>> {
    let working = Tracked::untracked(&s.timeline_fx.working);
    let since = working.since(id)?;
    let activity = working.settling_activity(id)?;
    let seconds = (working.poll_clock() - since).max(0.0) as u64;
    // Ignore an earlier answer when the new user message has arrived but its
    // first assistant step has not. Never step across a staged revert.
    let step = Tracked::untracked(&s.transcripts).get(id).and_then(|t| {
        let cutoff = s.session_untracked(id).and_then(|session| session.revert());
        let tail = &t.messages[..t.visible_len(cutoff)];
        match tail.iter().rev().find(|m| !matches!(m, Message::Notice(_))) {
            Some(Message::Assistant(a)) if a.completed.is_none() => Some(a),
            _ => None,
        }
    });
    let stage = if Tracked::untracked(&s.stops).pending(id) {
        Stage::Stopping
    } else {
        match activity {
            LiveActivity::Preparing(label) => Stage::Label(label),
            LiveActivity::WaitingUser(_) => Stage::Confirm(activity.words()),
            LiveActivity::Retrying => step.and_then(Assistant::retry)
                .map_or(Stage::Label("请求异常，正在重试"), |r| {
                    // Match the existing timeline's half-second rounding.
                    let now = session_view::TimelineHost::now_ms_untracked(s);
                    let left = r.at.saturating_sub(now).max(0) as u64;
                    Stage::Retry(r.attempt, (left + 500) / 1000)
                }),
            LiveActivity::WaitingShell => Stage::Tool("shell"),
            LiveActivity::WaitingScript => Stage::Tool("execute"),
            LiveActivity::WaitingSubagents { count } => Stage::Delegating(count),
            LiveActivity::Thinking => Stage::Thinking,
            LiveActivity::Progress(StepActivity::AwaitingModel) => Stage::Model,
            LiveActivity::Progress(StepActivity::Generating) => Stage::Generating,
            LiveActivity::Progress(StepActivity::ExecutingTool) => Stage::Tool(step.and_then(foreground_tool).unwrap_or_default()),
            LiveActivity::Progress(StepActivity::WaitingExternal) => Stage::External(step.and_then(foreground_tool).unwrap_or_default()),
            LiveActivity::Progress(StepActivity::Processing) => Stage::Label(activity.words()),
            LiveActivity::Working if step.is_none() && s.inbox_busy(id) && !s.session_executing(id) => Stage::Label("任务正在排队"),
            LiveActivity::Working => Stage::Label("正在准备请求"),
        }
    };
    Some(Progress { stage, seconds })
}

impl Progress<'_> {
    fn description(self) -> String {
        match self.stage {
            Stage::Label(t) | Stage::Confirm(t) => t.into(),
            Stage::Model => "等待模型服务响应".into(),
            Stage::Thinking => "模型正在思考".into(),
            Stage::Generating => "正在生成回复".into(),
            Stage::Tool("") => "正在执行工具".into(),
            Stage::Tool(name) => format!("正在执行工具 · {}", name.chars().take(48).collect::<String>()),
            Stage::External("") => "等待外部服务".into(),
            Stage::External(name) => format!("等待外部服务 · {}", name.chars().take(48).collect::<String>()),
            Stage::Delegating(n) => format!("等待 {n} 个子智能体"),
            Stage::Retry(n, 0) => format!("请求异常，正在第 {n} 次重试"),
            Stage::Retry(n, wait) => format!("请求异常，{wait} 秒后第 {n} 次重试"),
            Stage::Stopping => "正在停止".into(),
        }
    }

    pub(super) fn view(self, p: &Pal, font: TextStyle) -> El {
        let color = match self.stage {
            Stage::Confirm(_) | Stage::Retry(..) => p.warning,
            Stage::Model | Stage::Stopping | Stage::External(_) | Stage::Delegating(_) => p.muted,
            _ => p.success,
        };
        let secs = self.seconds;
        let elapsed = if secs < 60 { format!("已耗时 {secs} 秒") }
            else { format!("已耗时 {} 分 {:02} 秒", secs / 60, secs % 60) };
        row().key("run-progress").role("status").center_y().gap(7.0).min_w(0.0).shrink()
            .child(el().size(6.0, 6.0).radius(3.0).fill(color))
            .child(text(self.description()).font(font).color(p.text).min_w(0.0).shrink().truncate_fade())
            .child(text(elapsed).font(font).color(p.muted))
    }
}
