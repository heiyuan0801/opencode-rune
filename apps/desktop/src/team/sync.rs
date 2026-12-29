//! Collaboration list lifecycle. Bounded retries also cover cold workspaces where the
//! server accepts requests before plugin setup (packages/core/src/plugin/supervisor.ts).
use std::sync::Arc;
use std::time::Duration;

use opencode_kit::client::Server;
use rune::Tx;
use serde_json::json;

use super::state::{TEAM_SLOT, TeamView, parse_teams_reply};
use crate::App;
use crate::jobs::Apply;

const RETRY_MS: [i64; 5] = [1_000, 2_000, 4_000, 8_000, 16_000];
const POLL_SECONDS: f64 = 3.0;

#[derive(Clone, Copy, Debug)]
pub(super) enum Failure {
    Offline,
    Missing,
    Disabled,
}

#[derive(Clone, Debug, Default)]
pub(super) enum TeamSync {
    #[default]
    Idle,
    Loading {
        server: String,
        teams: Vec<TeamView>,
        ticket: Arc<()>,
        attempt: usize,
    },
    Ready {
        server: String,
        teams: Vec<TeamView>,
    },
    Backoff {
        server: String,
        teams: Vec<TeamView>,
        attempt: usize,
        due: i64,
    },
    Unavailable {
        server: String,
        teams: Vec<TeamView>,
        cause: Failure,
    },
}

impl TeamSync {
    pub(super) fn server(&self) -> Option<&str> {
        match self {
            Self::Idle => None,
            Self::Loading { server, .. }
            | Self::Ready { server, .. }
            | Self::Backoff { server, .. }
            | Self::Unavailable { server, .. } => Some(server),
        }
    }

    pub(super) fn teams(&self) -> &[TeamView] {
        match self {
            Self::Idle => &[],
            Self::Ready { teams, .. }
            | Self::Loading { teams, .. }
            | Self::Backoff { teams, .. }
            | Self::Unavailable { teams, .. } => teams,
        }
    }

    fn take(&mut self, current: &str) -> Vec<TeamView> {
        if self.server() != Some(current) {
            return Vec::new();
        }
        match std::mem::take(self) {
            Self::Idle => Vec::new(),
            Self::Ready { teams, .. }
            | Self::Loading { teams, .. }
            | Self::Backoff { teams, .. }
            | Self::Unavailable { teams, .. } => teams,
        }
    }

    fn notice(&self) -> Option<&'static str> {
        match self {
            Self::Loading { attempt: 1.., .. } | Self::Backoff { .. } => Some("协作暂时离线，正在重试。列表可能已过期"),
            Self::Unavailable { cause: Failure::Disabled, .. } => Some("协作插件已禁用，请在插件管理中启用后刷新"),
            Self::Unavailable { cause: Failure::Missing, .. } => Some("协作插件未加载，请检查插件后刷新"),
            Self::Unavailable { .. } => Some("协作状态更新失败，请手动刷新"),
            _ => None,
        }
    }
}

pub(super) enum SyncEvent {
    Open,
    Refresh,
    Reconnect,
    Retry,
    Finished { ticket: Arc<()>, result: Result<Vec<TeamView>, Failure>, now: i64 },
    UpsertTeam { server: String, team: TeamView },
    RemoveTeam { server: String, team_id: String },
}

enum Effect {
    None,
    Fetch(Arc<()>),
    Wake(Duration),
}

fn step(sync: &mut TeamSync, server: String, ev: SyncEvent) -> Effect {
    let same = sync.server() == Some(&server);
    match ev {
        SyncEvent::Open if same => return Effect::None,
        SyncEvent::Refresh if same && matches!(sync, TeamSync::Loading { .. }) => return Effect::None,
        SyncEvent::Finished { ticket, result, now } => {
            let TeamSync::Loading { ticket: expected, attempt, .. } = sync else { return Effect::None };
            if !same || !Arc::ptr_eq(expected, &ticket) {
                return Effect::None;
            }
            let index = *attempt;
            return match result {
                Ok(teams) => {
                    *sync = TeamSync::Ready { server, teams: teams.into_iter().filter(TeamView::is_active).collect() };
                    Effect::None
                }
                Err(cause) => {
                    let teams = sync.take(&server);
                    if !matches!(cause, Failure::Disabled)
                        && let Some(&delay) = RETRY_MS.get(index)
                    {
                        *sync = TeamSync::Backoff { server, teams, attempt: index + 1, due: now + delay };
                        Effect::Wake(Duration::from_millis(delay as u64))
                    } else {
                        *sync = TeamSync::Unavailable { server, teams, cause };
                        Effect::None
                    }
                }
            };
        }
        SyncEvent::UpsertTeam { server: source, team } => {
            if source != server {
                return Effect::None;
            }
            let mut teams = sync.take(&server);
            if !team.is_active() {
                teams.retain(|t| t.id != team.id);
            } else if let Some(old) = teams.iter_mut().find(|t| t.id == team.id) {
                if old.updated_at <= team.updated_at {
                    *old = team;
                }
            } else {
                teams.insert(0, team);
            }
            *sync = TeamSync::Ready { server, teams };
            return Effect::None;
        }
        SyncEvent::RemoveTeam { server: source, team_id } => {
            if source != server || !same {
                return Effect::None;
            }
            let mut teams = sync.take(&server);
            teams.retain(|t| t.id != team_id);
            *sync = TeamSync::Ready { server, teams };
            return Effect::None;
        }
        SyncEvent::Open | SyncEvent::Refresh | SyncEvent::Reconnect | SyncEvent::Retry => {}
    }
    let attempt = match (&ev, &*sync) {
        (SyncEvent::Retry, TeamSync::Backoff { attempt, .. }) if same => *attempt,
        _ => 0,
    };
    let ticket = Arc::new(());
    let teams = sync.take(&server);
    *sync = TeamSync::Loading { server, teams, ticket: ticket.clone(), attempt };
    Effect::Fetch(ticket)
}

async fn fetch(srv: &Server) -> Result<Vec<TeamView>, Failure> {
    let result = srv.write("POST", "/api/rpc/rune.weilai-team/listTeams", Some(json!({ "input": { "includeEnded": false } }))).await;
    match result {
        Ok(value) => parse_teams_reply(&value).ok_or(Failure::Offline),
        Err(error) if error.to_string().to_lowercase().contains("rpc is unavailable") => {
            let list = srv.write("POST", "/api/rpc/rune.weilai-plugins/listPlugins", Some(json!({ "input": {} }))).await;
            let disabled = list.as_ref().ok().and_then(|v| v["output"]["plugins"].as_array()).is_some_and(|items| {
                items.iter().any(|p| p["filename"] == "weilai-team.ts" && p["builtin"] == true && p["enabled"] == false)
            });
            Err(if disabled { Failure::Disabled } else { Failure::Missing })
        }
        Err(_) => Err(Failure::Offline),
    }
}

pub(crate) fn poll(s: &mut App, now: f64, tx: &mut Tx) -> bool {
    if !s.live() || !crate::attended() {
        return false;
    }
    let store = s.kernel.slots.untracked(&TEAM_SLOT);
    match &store.sync {
        TeamSync::Backoff { due, .. } => {
            let wait = *due - *s.now_ms;
            if wait > 0 {
                tx.wake_after(Duration::from_millis(wait as u64));
            } else {
                s.dispatch_team_sync(SyncEvent::Retry);
            }
        }
        TeamSync::Ready { teams, .. }
            if teams.iter().any(TeamView::has_running_worker)
                || s.active_session_id().is_some_and(|id| s.session_executing(id)) =>
        {
            if now - store.last_poll_s.get() >= POLL_SECONDS {
                store.last_poll_s.set(now);
                s.refresh_teams();
            }
            tx.wake_after(Duration::from_secs_f64(POLL_SECONDS));
        }
        _ => {}
    }
    false
}

impl App {
    pub(super) fn team_server(&self) -> Option<String> {
        self.live_server_ref().map(|srv| format!("{}\0{}", srv.project_scope(), srv.base))
    }

    pub(super) fn dispatch_team_sync(&mut self, ev: SyncEvent) {
        let Some(server) = self.team_server() else { return };
        let effect = step(&mut self.kernel.slots.get_mut(&TEAM_SLOT).sync, server, ev);
        match effect {
            Effect::None => {}
            Effect::Wake(delay) => self.later(Box::new(move |_, tx| tx.wake_after(delay))),
            Effect::Fetch(ticket) => self.job_async(move |srv| async move {
                let result = fetch(&srv).await;
                Box::new(move |s: &mut App, tx: &mut Tx| {
                    s.dispatch_team_sync(SyncEvent::Finished { ticket, result, now: *s.now_ms });
                    tx.instant();
                }) as Apply
            }),
        }
    }

    fn current_team_sync(&self) -> Option<&TeamSync> {
        let server = self.team_server()?;
        let store = self.kernel.slots.get(&TEAM_SLOT);
        if store.sync.server() == Some(&server) {
            return Some(&store.sync);
        }
        let mut queued = store.load_queued_for.borrow_mut();
        if queued.as_deref() != Some(&server) {
            *queued = Some(server);
            self.later(Box::new(|s: &mut App, _: &mut Tx| {
                s.kernel.slots.untracked(&TEAM_SLOT).load_queued_for.borrow_mut().take();
                s.dispatch_team_sync(SyncEvent::Open);
            }));
        }
        None
    }

    pub(crate) fn refresh_teams(&mut self) {
        self.dispatch_team_sync(SyncEvent::Refresh);
    }

    pub(crate) fn reconnect_teams(&mut self) {
        self.dispatch_team_sync(SyncEvent::Reconnect);
    }

    pub(crate) fn active_teams(&self) -> &[TeamView] {
        self.current_team_sync().map(TeamSync::teams).unwrap_or_default()
    }

    pub(super) fn team_sync_notice(&self) -> Option<&'static str> {
        self.current_team_sync()?.notice()
    }

    // Child metadata can arrive one frame after the team list. The picker must
    // never show another session's fallback during that interval.
    pub(crate) fn team_model(&self, session_id: &str) -> Option<opencode_kit::model::ModelRef> {
        let sync = &self.kernel.slots.untracked(&TEAM_SLOT).sync;
        if sync.server()? != self.team_server()? {
            return None;
        }
        let worker = sync.teams().iter().flat_map(TeamView::visible_workers).find(|w| w.session_id == session_id)?;
        let (provider, id) = worker.model_key.split_once(':')?;
        Some(opencode_kit::model::ModelRef { provider: provider.to_owned(), id: id.to_owned(), variant: worker.variant.clone() })
    }

    pub(crate) fn team_for_session(&self, session_id: &str) -> Option<&TeamView> {
        self.active_teams().iter().find(|team| team.contains_session(session_id))
    }
}
