//! A server-scoped view of the existing collaboration list. Only the selection
//! is stored here. Counts, results and available controls follow live snapshots.

mod member;

use opencode_kernel::{AppOverlays, KernelBuilder, OverlayRegistration, Slot};
use opencode_ui::dialog::{TITLE, dialog_close_button};
use opencode_ui::focus::FocusExt;
use opencode_ui::scroller::scroller;
use opencode_ui::style::single_line_title;
use opencode_ui::widgets::{DialogKind, DialogSize, Fit, dialog_card, dialog_window, sized_modal};
use rune::{Color, Cx, El, Key, TextStyle, Tx, col, el, icon, row, spacer, text};
use rune_theme_opencode::icons as ic;

use super::activity::Activity;
use super::state::{TeamView, TeamWorkerView};
use crate::App;
use crate::pickers::PickerHost as _;
use crate::palette::Pal;

const OVERLAY: &str = "dialog.weilai_team_overview";
const SCROLL: &str = "team-overview-scroll";
const META: TextStyle = TextStyle::new(11.5, 450.0).lh(16.0).features("\"tnum\"");
const LABEL: TextStyle = TextStyle::new(12.0, 530.0).lh(16.0);
static SLOT: Slot<State> = Slot::new();

#[derive(Clone, Copy, PartialEq, Eq)]
enum Filter {
    All,
    Running,
    Waiting,
    Attention,
    Done,
    Error,
}

impl Filter {
    const LIST: [Self; 6] = [Self::All, Self::Running, Self::Waiting, Self::Attention, Self::Done, Self::Error];

    fn label(self) -> &'static str {
        match self {
            Self::All => "全部",
            Self::Running => "进行中",
            Self::Waiting => "有排队",
            Self::Attention => "需确认",
            Self::Done => "已完成",
            Self::Error => "异常",
        }
    }

    fn matches(self, w: &TeamWorkerView, state: Activity) -> bool {
        match self {
            Self::All => true,
            Self::Running => state.working(),
            Self::Waiting => (w.queued_count > 0 && w.queue.phase != "legacy") || state == Activity::Queued,
            Self::Attention => state.needs_person(),
            Self::Done => state == Activity::Done,
            Self::Error => state.error() || w.queue.phase == "stopFailed",
        }
    }

    fn color(self, p: &Pal) -> Color {
        match self {
            Self::All => p.text,
            Self::Running => p.accent,
            Self::Waiting => p.info,
            Self::Attention => p.warning,
            Self::Done => p.success,
            Self::Error => p.danger,
        }
    }
}

#[derive(Default)]
enum State {
    #[default]
    Closed,
    Open { server: String, team: String, filter: Filter },
}

enum Event {
    Open { server: String, team: String },
    Filter(Filter),
    Close,
}

enum Effect {
    Open,
    Close,
    None,
}

fn step(state: &mut State, event: Event) -> Effect {
    match event {
        Event::Open { server, team } => {
            *state = State::Open { server, team, filter: Filter::All };
            Effect::Open
        }
        Event::Filter(next) => {
            if let State::Open { filter, .. } = state { *filter = next; }
            Effect::None
        }
        Event::Close if matches!(state, State::Open { .. }) => {
            *state = State::Closed;
            Effect::Close
        }
        Event::Close => Effect::None,
    }
}

fn dispatch(s: &mut App, event: Event, tx: &mut Tx) {
    match step(s.kernel.slots.get_mut(&SLOT), event) {
        Effect::Open => {
            s.close_picker(false);
            s.on_overlay_opened(OVERLAY, tx.focused().map(str::to_owned));
            s.refresh_teams();
        }
        Effect::Close => s.on_overlay_closed(OVERLAY),
        Effect::None => {}
    }
    tx.instant();
}

pub(super) fn retained_bytes(s: &App) -> usize {
    match s.kernel.slots.untracked(&SLOT) {
        State::Closed => 0,
        State::Open { server, team, .. } => server.capacity() + team.capacity(),
    }
}

pub(super) fn register(builder: &mut KernelBuilder<App>) {
    builder.register_slot(&SLOT);
    builder.register_overlay(
        OverlayRegistration::<App>::new(OVERLAY)
            .with_render(crate::overlays::layer::DIALOG, |s, cx| view(s, &crate::palette::pal(s.dark(cx)), cx))
            .with_key(|s, ev, tx| {
                if ev.key == Key::Escape && matches!(s.kernel.slots.untracked(&SLOT), State::Open { .. }) {
                    close(s, tx);
                    return true;
                }
                false
            })
            .with_dismiss(close),
    );
}

pub(super) fn open(s: &mut App, id: &str, tx: &mut Tx) {
    let Some(server) = s.team_server() else { return };
    if s.active_teams().iter().any(|team| team.id == id) {
        dispatch(s, Event::Open { server, team: id.to_owned() }, tx);
    }
}

fn close(s: &mut App, tx: &mut Tx) { dispatch(s, Event::Close, tx); }

fn current(s: &App) -> Option<&TeamView> {
    let State::Open { server, team, .. } = s.kernel.slots.get(&SLOT) else { return None };
    if s.team_server().as_deref() != Some(server.as_str()) { return None; }
    s.active_teams().iter().find(|t| t.id == *team)
}

// Close the overview before handing off to existing session or queue dialogs.
// A server change cannot route an old control to a different workspace.
fn leave(s: &mut App, tx: &mut Tx, next: impl FnOnce(&mut App, &mut Tx)) {
    let available = current(s).is_some();
    close(s, tx);
    if available { next(s, tx); }
}

fn button(p: &Pal, key: String, label: &'static str, ink: Color) -> El {
    row().key(key).role("button").label_static(label).h(26.0).px(8.0).center().radius(6.0)
        .fill(p.layer2).hover(p.hover).press(p.pressed).focus_inset(p)
        .child(text(label).font(LABEL).color(ink))
}

fn header(p: &Pal, stale: bool) -> El {
    let mut head = row().w_full().px(16.0).pt(14.0).pb(10.0).gap(8.0).center_y()
        .child(icon(&ic::OUTLINE_BRAIN, 17.0).color(p.accent))
        .child(text("协作概览").font(TITLE).color(p.text))
        .child(spacer());
    if !stale {
        head = head.child(
            row().key("team-overview-refresh").role("button").label("刷新协作状态").help("刷新协作状态")
                .size(26.0, 26.0).radius(6.0).center().hover(p.hover).press(p.pressed).focus_inset(p)
                .on_press(|s: &mut App, tx: &mut Tx| { s.refresh_teams(); tx.instant(); })
                .child(icon(&ic::REFRESH, 14.0).color(p.icon_muted)),
        );
    }
    head.child(dialog_close_button(p, "team-overview-close").on_press(close))
}

fn lead(s: &App, p: &Pal, team: &TeamView, narrow: bool) -> El {
    let sid = team.lead_session_id.clone();
    let title = single_line_title(&team.lead_title, "主控会话").into_owned();
    let model = s.session_untracked(&sid).and_then(|i| i.model.as_deref()).filter(|m| !m.id.is_empty())
        .or(team.lead_model.as_deref());
    let mut info = col().grow(1.0).shrink().min_w(0.0).gap(4.0)
        .child(row().w_full().center_y().gap(7.0)
            .child(text("主控").font(LABEL).color(p.accent))
            .child(text(title.clone()).font(LABEL).color(p.text).shrink().min_w(0.0).truncate().help(title)))
        .child(match model {
            Some(m) => member::model_line(s, p, &m.key(), &m.variant),
            None => text("模型信息暂不可用").font(META).color(p.muted),
        });
    let activity = Activity::lead(s, team);
    if narrow { info = info.child(member::status(p, activity)); }
    row().key("team-overview-lead").role("button").label("打开主控会话")
        .w_full().px(12.0).py(10.0).gap(10.0).center_y().radius(9.0).fill(p.accent.alpha(0.07))
        .hover(p.hover).press(p.pressed).focus_inset(p)
        .on_press(move |s: &mut App, tx: &mut Tx| leave(s, tx, |s, tx| s.open_session_by_id(&sid, tx)))
        .child(info)
        .children((!narrow).then(|| member::status(p, activity)))
        .child(icon(&ic::CHEVRON_RIGHT, 14.0).color(p.icon_muted))
}

fn filters(p: &Pal, workers: &[(&TeamWorkerView, Activity)], active: Filter) -> El {
    let mut choices = row().key("team-overview-filters").w_full().gap(5.0).flex_wrap();
    for filter in Filter::LIST {
        let count = workers.iter().filter(|(w, a)| filter.matches(w, *a)).count();
        let name = format!("{}  {count}", filter.label());
        let selected = active == filter;
        let ink = if count == 0 { p.muted } else { filter.color(p) };
        choices = choices.child(
            row().key(format!("team-filter-{}", filter.label())).role("button").label(name.clone())
                .h(26.0).px(8.0).center_y().radius(6.0).focus_inset(p)
                .fill(if selected { p.layer3 } else { p.layer1 })
                .border(1.0, if selected { p.accent } else { p.border_muted }).border_layout()
                .hover(p.hover).press(p.pressed)
                .on_press(move |s: &mut App, tx: &mut Tx| dispatch(s, Event::Filter(filter), tx))
                .child(el().size(6.0, 6.0).radius(3.0).fill(ink).mr(5.0))
                .child(text(name).font(LABEL).color(if selected { p.text } else { ink })),
        );
    }
    choices
}

fn actions(p: &Pal, team: &TeamView) -> El {
    let lead = team.lead_session_id.clone();
    let add = lead.clone();
    let id = team.id.clone();
    row().w_full().gap(6.0).flex_wrap()
        .child(button(p, "team-overview-orchestrate".into(), "自动派工", p.accent)
            .help("在主控输入框中填入 /orchestration")
            .on_press(move |s: &mut App, tx: &mut Tx| leave(s, tx, |s, tx| {
                if s.active_session_id() != Some(lead.as_str()) { s.open_session_by_id(&lead, tx); }
                s.prefill_orchestration(tx);
            })))
        .child(button(p, "team-overview-add".into(), "添加智能体", p.text)
            .on_press(move |s: &mut App, tx: &mut Tx| leave(s, tx, |s, tx| s.open_create_worker_modal(add.clone(), tx))))
        .child(spacer())
        .child(button(p, "team-overview-end".into(), "结束团队", p.muted)
            .on_press(move |s: &mut App, tx: &mut Tx| leave(s, tx, |s, tx| s.end_team(id.clone(), tx))))
}

fn contents(s: &App, p: &Pal, team: &TeamView, filter: Filter, narrow: bool) -> El {
    let workers: Vec<_> = team.visible_workers().map(|w| (w, Activity::worker(s, w))).collect();
    let notice = s.team_sync_notice();
    let mut body = col().key("team-overview-body").w_full().px(16.0).pb(16.0).gap(10.0);
    if let Some(msg) = notice {
        body = body.child(text(msg).role("status").font(LABEL).color(p.warning).wrap());
    }
    body = body.child(lead(s, p, team, narrow));
    if notice.is_none() {
        body = body.child(actions(p, team));
    }
    if workers.is_empty() {
        return body.child(text("还没有智能体。可在主控输入框用 /orchestration 拆分任务，或手动添加。")
            .font(LABEL).color(p.muted).wrap());
    }
    let queued: u64 = workers.iter().filter(|(w, _)| w.queue.phase != "legacy").map(|(w, _)| u64::from(w.queued_count)).sum();
    let count = format!("{} 个智能体  ·  {} 项待发", workers.len(), queued);
    body = body.child(text(count).font(META).color(p.muted)).child(filters(p, &workers, filter));
    let mut found = false;
    for (worker, state) in workers {
        if !filter.matches(worker, state) { continue; }
        found = true;
        body = body.child(member::view(s, p, worker, state, narrow, notice.is_none()));
    }
    if !found {
        body = body.child(text(format!("暂无“{}”的智能体", filter.label())).font(META).color(p.muted));
    }
    body
}

fn view(s: &App, p: &Pal, cx: &Cx<App>) -> Vec<El> {
    let State::Open { filter, .. } = s.kernel.slots.get(&SLOT) else { return Vec::new() };
    let win = dialog_window(cx, s.effective_zoom());
    let size = DialogSize::Large;
    let team = current(s);
    let content = match team {
        Some(team) => contents(s, p, team, *filter, size.width(win[0]) < 510.0),
        None => col().w_full().px(16.0).pb(16.0)
            .child(text("当前服务中已找不到这个团队，请关闭后重新选择。").font(LABEL).color(p.muted).wrap()),
    };
    let viewport = col().w_full().min_h(0.0).shrink();
    let card = dialog_card(p, DialogKind::List).key("team-overview").label("协作概览")
        .modal_tx(true, close)
        .child(header(p, team.is_none()))
        .child(scroller(SCROLL).build::<App>(p, viewport, content));
    sized_modal(OVERLAY, p, size, Fit::Content, win, card)
}
