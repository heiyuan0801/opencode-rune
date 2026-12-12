//! What a session's run is doing, read in one place: the turn's tail (Working's words, Move to
//! background, Copy and Interrupted) asks [`TimelineHost::run_state`] rather than each part
//! keeping its own busy, stopped and blocking predicates, so they never disagree. A stopped run
//! can't show Move to background, and a finished one can't show Working.

use opencode_kit::model::{Assistant, Message, Part, Retry, ToolStatus, Transcript};

use crate::TimelineHost;
use crate::working::Waiting;

/// A session's run, as its turn's tail shows it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SessionRunState {
    /// Nothing runs, and the last turn ended as it should.
    Idle,
    /// The run is active with this activity.
    Running(LiveActivity),
    /// The user pressed Stop and the server hasn't confirmed it yet: the turn reads as
    /// interrupted, and what the server still sends about the run changes nothing in its tail.
    Stopping,
    /// The run was stopped.
    Interrupted,
}

/// What a running turn is doing, as its status line says.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum LiveActivity {
    Working,
    Progress(StepActivity),
    /// The host's words while it starts the session ("Creating worktree", Desktop's
    /// `PreparingSession` status line).
    Preparing(&'static str),
    /// The turn ends in the thoughts the model is writing (`working::thinking`): the live
    /// thought row stands at the end of the turn in place of the status line wherever thinking
    /// shows (`turns::live_thinking_shows`).
    Thinking,
    /// The step's last call is a running shell command.
    WaitingShell,
    /// The step's last call is a running Code Mode script the run can move to the background.
    WaitingScript,
    /// The run waits on its foreground subagents: the step's last calls, or those still
    /// running once the session's own run is over. A `background: true` launch never counts.
    WaitingSubagents { count: usize },
    /// The run waits on the user (a permission or a question).
    WaitingUser(Waiting),
    /// The server will try the failed step again (`open_retry`).
    Retrying,
}

/// Refine the generic Working state without changing the priority of
/// approvals, retry, shell and subagent waits in packages/session-ui/src/timeline-next/status.ts.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum StepActivity {
    AwaitingModel,
    Generating,
    ExecutingTool,
    WaitingExternal,
    Processing,
}

/// The name is borrowed for rendering only. Never retain arguments, results
/// or an unbounded tool name in the activity state.
pub fn foreground_tool(step: &Assistant) -> Option<&str> {
    step.parts.iter().rev().find_map(|p| {
        let Part::Tool(t) = p else { return None };
        running(p).map(|_| crate::activity::rules::current_name(t.name.as_str()))
    })
}

fn progress(step: &Assistant) -> StepActivity {
    if let Some(name) = foreground_tool(step) {
        return match name {
            "websearch" | "webfetch" | "codesearch" => StepActivity::WaitingExternal,
            _ => StepActivity::ExecutingTool,
        };
    }
    if step.streamed.is_some() || matches!(step.parts.last(), Some(Part::Tool(_))) {
        return StepActivity::Processing;
    }
    if step.first_token.is_some() || matches!(step.parts.last(), Some(Part::Text { text }) if !text.is_empty()) {
        return StepActivity::Generating;
    }
    StepActivity::AwaitingModel
}

impl LiveActivity {
    /// The turn tail and the composer share the same stage. The existing retry
    /// note beside the label still supplies the countdown and provider error.
    pub fn words(self) -> &'static str {
        match self {
            LiveActivity::Preparing(words) => words,
            LiveActivity::Progress(StepActivity::AwaitingModel) => opencode_i18n::t!("rune.session.status.awaitingModel"),
            LiveActivity::Progress(StepActivity::Generating) => opencode_i18n::t!("rune.session.status.generating"),
            LiveActivity::Progress(StepActivity::WaitingExternal) => opencode_i18n::t!("rune.session.status.waitingExternal"),
            LiveActivity::Progress(StepActivity::Processing) => opencode_i18n::t!("rune.session.status.processing"),
            LiveActivity::Progress(StepActivity::ExecutingTool) | LiveActivity::WaitingScript => opencode_i18n::t!("rune.session.status.executingTool"),
            LiveActivity::Retrying => opencode_i18n::t!("rune.session.status.retrying"),
            LiveActivity::Thinking => opencode_i18n::t!("ui.sessionTurn.status.thinking"),
            LiveActivity::WaitingUser(Waiting::Approval) => opencode_i18n::t!("session.timeline.status.waitingApproval"),
            LiveActivity::WaitingUser(Waiting::Answer) => opencode_i18n::t!("session.timeline.status.waitingAnswer"),
            LiveActivity::WaitingShell => opencode_i18n::t!("session.timeline.status.waitingShell"),
            LiveActivity::WaitingSubagents { count: 1 } => opencode_i18n::t!("rune.session.status.waitingSubagent"),
            LiveActivity::WaitingSubagents { count: 2.. } => opencode_i18n::t!("rune.session.status.waitingSubagents"),
            LiveActivity::Working | LiveActivity::WaitingSubagents { count: 0 } => {
                opencode_i18n::t!("session.timeline.status.working")
            }
        }
    }
}

impl SessionRunState {
    pub fn is_running(self) -> bool {
        matches!(self, SessionRunState::Running(_))
    }
    pub fn activity(self) -> Option<LiveActivity> {
        match self {
            SessionRunState::Running(activity) => Some(activity),
            _ => None,
        }
    }
    /// The user stopped the run, confirmed or not.
    pub fn stopped(self) -> bool {
        matches!(self, SessionRunState::Stopping | SessionRunState::Interrupted)
    }
}

/// What the last turn's tail shows: the status line while the run works, then the reply's
/// footer, Copy and its meta, with Interrupted after it when the run was stopped.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TurnTailState {
    Live(LiveActivity),
    Completed,
    Interrupted,
}

impl TurnTailState {
    /// The tail of a turn whose anchor message is `message`: `busy`, the lane is the run's.
    /// An aborted turn or a stop on record wins over `busy`: inbox work waiting for the resumed
    /// run keeps the session busy, but the stopped turn stays interrupted until the new turn opens.
    pub fn of(run: SessionRunState, busy: bool, message: &Message) -> TurnTailState {
        if aborted(message) || run.stopped() {
            return TurnTailState::Interrupted;
        }
        if busy {
            return TurnTailState::Live(run.activity().unwrap_or(LiveActivity::Working));
        }
        TurnTailState::Completed
    }
    /// The status line's activity while it shows: `None` while a live thought row stands in for
    /// it (`LiveActivity::Thinking` is only produced when thinking isn't hidden).
    pub fn status(self) -> Option<LiveActivity> {
        match self {
            TurnTailState::Live(a) => Some(a),
            _ => None,
        }
    }
}

/// Whether `message` is a step the user stopped (`timeline::interrupted`).
pub fn aborted(message: &Message) -> bool {
    matches!(message, Message::Assistant(a) if a.failure().is_some_and(|f| crate::timeline::interrupted(&f.kind)))
}

/// The retry the server waits on: the last step shown before a staged revert (`revert`), still
/// open, and waiting to try again.
pub fn open_retry<'a>(t: &'a Transcript, revert: Option<&str>) -> Option<&'a Retry> {
    let visible = &t.messages[..t.visible_len(revert)];
    visible.iter().rev().find_map(|m| match m {
        Message::Assistant(a) => Some(a),
        _ => None,
    }).filter(|a| a.completed.is_none()).and_then(|a| a.retry())
}

/// [`TimelineHost::run_state`] from what any host knows: whether the session is live and
/// stopped, and its transcript. A running session's activity is the one its status line shows,
/// held steady over a quick back-and-forth (`working::Steady`).
pub fn derive<S: TimelineHost>(s: &S, session: &str) -> SessionRunState {
    match derive_raw(s, session) {
        SessionRunState::Running(raw) => {
            let detail = s.timeline_detail();
            let separate = detail.placement(crate::detail::Category::Thinking) == crate::detail::Placement::Separate;
            let holds = s.working_state().steady.borrow().holds_thinking(session, raw, separate);
            let thought_folded = holds && thought_folded_in_group(s, session, &detail);
            SessionRunState::Running(s.working_state().steady.borrow().read(session, raw, separate, thought_folded))
        }
        run => run,
    }
}

/// Whether the active unended run's latest thought folded into a mixed activity group
/// (`Explored ...`) rather than settling onto its own visible `Thought` row (`turns::view::group`).
pub(crate) fn thought_folded_in_group<S: TimelineHost>(s: &S, session: &str, detail: &crate::detail::Detail) -> bool {
    use crate::detail::{Category, Placement, notice_placement};
    use crate::turns::{Block, Entry, Step, all_thoughts, fold_with_flags, step_halted};
    use opencode_kit::model::NoticeKind;
    if detail.placement(Category::Thinking) != Placement::Grouped || s.session_revert(session).is_some() || s.subagents_awaited(session) > 0 {
        return false;
    }
    let executing = s.is_session_executing(session);
    s.with_transcript(session, |t| {
        let start = t.messages.iter().enumerate().rposition(|(i, m)| match m {
            Message::User { .. } | Message::Note { .. } | Message::Compaction(_) => true,
            Message::Notice(n) if n.kind == NoticeKind::Idle => s.turn_diffs() && t.messages[..i].iter().rev()
                .take_while(|m| !matches!(m, Message::Notice(n) if n.kind == NoticeKind::Idle))
                .any(|m| matches!(m, Message::Assistant(a) if !a.changed().is_empty())),
            Message::Notice(n) => !crate::timeline::echoes_user_shell(n, &t.messages) && !crate::detail::notice_folds(n, detail) && notice_placement(n, detail) != Placement::Hidden,
            Message::Assistant(_) => aborted(m) && matches!(t.messages.get(i + 1), Some(Message::Assistant(_))),
        }).map_or(0, |i| i + 1);
        let turn = &t.messages[start..];
        if !turn.iter().any(|m| matches!(m, Message::Assistant(a) if a.parts.iter().any(|p| matches!(p, Part::Reasoning { .. })))) {
            return false;
        }
        let entries = crate::timeline::entries_in(&t.messages, turn, detail);
        let live = entries.iter().rev().find_map(|e| match e {
            Entry::Step(a) => Some(!step_halted(a) && (a.completed.is_none() || executing)),
            Entry::Idle => Some(false),
            Entry::Notice(_) | Entry::Skip => None,
        }).unwrap_or(false);
        let blocks = fold_with_flags((session, start), &entries, live, detail, s.full_codemode(session), s.flatten_code_mode());
        blocks.iter().rev().find_map(|b| match b {
            Block::Group { steps, .. } if steps.iter().any(|st| matches!(st, Step::Thought { .. })) => Some(!all_thoughts(steps)),
            Block::Thought { .. } => Some(false),
            _ => None,
        }).unwrap_or(true)
    }) == Some(true)
}

/// [`derive`] as the run reads this instant, before the status line holds it steady.
pub fn derive_raw<S: TimelineHost>(s: &S, session: &str) -> SessionRunState {
    // A stop on record wins over a run the server still reports: what it sends about the run
    // until it confirms changes nothing in the tail. A new run or prompt forgets the stop.
    if s.is_session_stopped(session) {
        return SessionRunState::Interrupted;
    }
    if s.is_session_live(session) || s.with_transcript(session, |t| s.timeline_busy(t)) == Some(true) {
        return SessionRunState::Running(activity(s, session));
    }
    let revert = s.session_revert(session);
    let stopped = s.with_transcript(session, |t| {
        let visible = &t.messages[..t.visible_len(revert)];
        visible.iter().rev().find(|m| !matches!(m, Message::Notice(_))).is_some_and(aborted)
    });
    if stopped == Some(true) { SessionRunState::Interrupted } else { SessionRunState::Idle }
}

/// What a live session's turn is doing.
fn activity<S: TimelineHost>(s: &S, session: &str) -> LiveActivity {
    if let Some(words) = s.working_label_for(session) {
        return LiveActivity::Preparing(words);
    }
    if let Some(w) = s.session_waiting(session) {
        return LiveActivity::WaitingUser(w);
    }
    let revert = s.session_revert(session);
    // Rate-limit / provider retries beat Thinking so a reasoning step waiting to retry always
    // shows its countdown beside the retry label.
    if s.with_transcript(session, |t| open_retry(t, revert).is_some()) == Some(true) {
        return LiveActivity::Retrying;
    }
    // Once the session's own run has ended and only background subagents keep the subtree busy,
    // its own steps are settled (`TimelineHost::subagents_awaited`).
    let awaited = s.subagents_awaited(session);
    if awaited > 0 {
        return LiveActivity::WaitingSubagents { count: awaited };
    }
    if crate::working::thinking(s, session) {
        return LiveActivity::Thinking;
    }
    // The call the turn's last step ends on while it runs, and how many foreground subagents
    // run there: a foreground subagent holds its turn as a shell command does. A subagent
    // launched with `background: true` returns at once and never holds it.
    let step = s.with_transcript(session, |t| {
        let visible = &t.messages[..t.visible_len(revert)];
        // A freshly admitted prompt must not inherit the prior answer's tools or text.
        let Some(Message::Assistant(a)) = visible.iter().rev().find(|m| !matches!(m, Message::Notice(_))) else { return None };
        if a.completed.is_some() { return None; }
        // Match `timelineStatus` (`packages/session-ui/src/timeline-next/status.ts:31-38`, `opencode#67350`):
        // report `WaitingShell` if any active tool part is a shell or a running `execute` with an active inner shell.
        if a.parts.iter().any(is_waiting_shell) {
            return Some(LiveActivity::WaitingShell);
        }
        Some(match a.parts.last().and_then(running) {
            Some(Call::Shell) => LiveActivity::WaitingShell,
            Some(Call::Script) => LiveActivity::WaitingScript,
            Some(Call::Subagent) => {
                let count = a.parts.iter().filter(|p| matches!(running(p), Some(Call::Subagent))).count();
                LiveActivity::WaitingSubagents { count }
            }
            Some(Call::Other) | None => LiveActivity::Progress(progress(a)),
        })
    }).flatten();
    step.unwrap_or_else(|| if s.is_session_executing(session) {
        LiveActivity::Progress(StepActivity::AwaitingModel)
    } else {
        LiveActivity::Working
    })
}

/// A running call, by what it holds its turn on.
enum Call {
    Shell,
    Script,
    Subagent,
    Other,
}

/// Matches `isWaitingShell` (`packages/session-ui/src/timeline-next/status.ts:10-16`, `opencode#67350`).
fn is_waiting_shell(p: &Part) -> bool {
    let Part::Tool(t) = p else { return false };
    if !matches!(t.status, ToolStatus::Running | ToolStatus::Pending) {
        return false;
    }
    if crate::activity::rules::current_name(&t.name) == "shell" {
        return true;
    }
    t.name == "execute"
        && t.status == ToolStatus::Running
        && t.payload.summary().execute().is_some_and(|e| e.has_running_shell)
}

fn running(p: &Part) -> Option<Call> {
    let Part::Tool(t) = p else { return None };
    if !matches!(t.status, ToolStatus::Running | ToolStatus::Pending) {
        return None;
    }
    let sum = t.payload.summary();
    Some(match crate::activity::rules::current_name(&t.name) {
        "shell" => Call::Shell,
        "subagent" if sum.input.input_background == Some(true) => return None,
        "subagent" => Call::Subagent,
        "execute" if sum.meta_background == Some(true) => Call::Script,
        _ => Call::Other,
    })
}
