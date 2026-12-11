//! First-launch startup splash screen and outlined WeiLai wordmark draw animation.
//!
//! Layout, animation timing, and state machine structure:
//! - `packages/desktop/src/renderer/startup/splash.tsx` (geometry, insets, wordmark placement)
//! - `packages/desktop/src/renderer/startup/splash.css` (1000 ms ease-out normalized stroke draw)
//! - `packages/desktop/src/renderer/startup/machine.ts` (`Booting -> Hydrating -> Fading -> Revealed`)
//! - `packages/desktop/src/renderer/desktop-app.tsx` (300 ms ease-out opacity fade, `pointer-events-none`)
//! - Custom 6-path `478×128` geometric WeiLai outline wordmark (`W`, `e`, `i`, `L`, `a`, `i`)

use std::cell::Cell;
use std::sync::OnceLock;
use std::time::Duration;

use opencode_kernel::Slot;
use rune::machine::Effects;
use rune::time::Instant;
use rune::{
    Anim, Color, Cx, Direction, Easing, El, LineCap, LineJoin, Path, Shape, StrokeStyle,
    Transition, Tx, canvas, el,
};

use crate::palette::Pal;
use crate::{App, Route};

/// How long the splash waits while hydrating before revealing the app anyway
/// (`packages/desktop/src/renderer/startup/machine.ts:12`).
const HYDRATION_TIMEOUT_MS: u64 = 30_000;
/// Fallback timeout for the 300 ms opacity fade (`packages/desktop/src/renderer/startup/machine.ts:15`).
const FADE_TIMEOUT_MS: u64 = 350;

const HYDRATION_TIMEOUT: Duration = Duration::from_millis(HYDRATION_TIMEOUT_MS);
const FADE_TIMEOUT: Duration = Duration::from_millis(FADE_TIMEOUT_MS);
const DRAW_DURATION_MS: f32 = 1_000.0;
const DRAW_DURATION: Duration = Duration::from_millis(1_000);
const FADE_DURATION_SECS: f32 = 0.3;
/// Animation tick cadence (~60 Hz, aligned with `crate::AMBIENT_FPS`).
const DRAW_STEP_INTERVAL: Duration = Duration::from_millis(16);

const WORDMARK_VIEW_W: f32 = 478.0;
const WORDMARK_VIEW_H: f32 = 128.0;

/// Geometric 6-path `478×128` WeiLai wordmark outline (`W`, `e`, `i`, `L`, `a`, `i`):
/// cap height `y = 12..116`, x-height `y = 36..116`, uniform 18 pt stems, 4 pt edge margin.
const WORDMARK_PATHS: [&str; 6] = [
    // W (x: 4..128, symmetric around cx = 66)
    "M4 12 H23 L38 82 L57 32 H75 L94 82 L109 12 H128 L105 116 H87 L66 56 L45 116 H27 Z",
    // e (x: 146..220, outer + upper counter)
    "M146 36 H220 V85 H164 V100 H220 V116 H146 Z M164 52 V69 H202 V52 Z",
    // i (x: 238..256, dot + stem)
    "M238 12 H256 V27 H238 Z M238 36 H256 V116 H238 Z",
    // L (x: 278..348)
    "M278 12 H296 V98 H348 V116 H278 Z",
    // a (x: 364..438, outer + lower counter)
    "M364 36 H438 V116 H364 V69 H420 V52 H364 Z M382 84 V100 H420 V84 Z",
    // i (x: 456..474, dot + stem)
    "M456 12 H474 V27 H456 Z M456 36 H474 V116 H456 Z",
];

fn wordmark_paths() -> &'static [Path; 6] {
    static PARSED: OnceLock<[Path; 6]> = OnceLock::new();
    PARSED.get_or_init(|| std::array::from_fn(|i| Path::from_svg(WORDMARK_PATHS[i])))
}

/// Stroke-draw progress sub-phase while [`State::Hydrating`] is active.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DrawPhase {
    /// Tracing the 6 WeiLai wordmark paths from `0.0 -> 1.0` over `1000 ms ease-out`.
    Drawing,
    /// Full static wordmark outline painted (`1.0`); waiting quietly for onboarding or 30 s timeout.
    Complete,
}

/// Explicit first-launch startup splash state machine
/// (`packages/desktop/src/renderer/startup/machine.ts`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum State {
    /// Before Frame 1 has decided whether this window displays the first-launch splash.
    #[default]
    Booting,
    /// Full-window splash is visible while sidecar startup and first-launch onboarding run.
    Hydrating {
        started: Instant,
        draw: DrawPhase,
    },
    /// Default-project draft opened; overlay fades `opacity: 1.0 -> 0.0` over `300 ms ease-out`
    /// (`FADE_TIMEOUT_MS` fallback) while passing pointer and keyboard input through.
    Fading {
        draw_started: Instant,
        started: Instant,
        /// Route + tabs fingerprint at fade start; any route or tab change aborts the fade immediately.
        target_stamp: u64,
    },
    /// Splash is dismissed and unmounted.
    Revealed,
}

#[derive(Clone, Copy, Debug)]
enum Event {
    Activate { show: bool, now: Instant, reduced_motion: bool },
    /// Immediate dismissal without fade (offline, non-local/Drive launch, restored tabs, Settings,
    /// skipped onboarding, or hydration timeout).
    RevealNow,
    /// Onboarding created and opened the default-project draft: 300 ms ease-out fade unless reduced motion.
    DraftReady { now: Instant, reduced_motion: bool, target_stamp: u64 },
    Tick { now: Instant, reduced_motion: bool },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Effect {
    WakeAfter(Duration),
    Repaint,
}

/// Pure transition function for the first-launch splash state machine.
fn step(state: &mut State, event: Event) -> Effects<Effect> {
    match (*state, event) {
        (State::Booting, Event::Activate { show: false, .. }) => {
            *state = State::Revealed;
            Effects::none()
        }
        (State::Booting, Event::Activate { show: true, now, reduced_motion }) => {
            let draw = if reduced_motion { DrawPhase::Complete } else { DrawPhase::Drawing };
            let wake = if reduced_motion { HYDRATION_TIMEOUT } else { DRAW_STEP_INTERVAL };
            *state = State::Hydrating { started: now, draw };
            Effects::one(Effect::WakeAfter(wake))
        }
        (State::Booting, Event::RevealNow | Event::DraftReady { .. }) => {
            *state = State::Revealed;
            Effects::none()
        }
        (State::Hydrating { .. } | State::Fading { .. }, Event::RevealNow) => {
            *state = State::Revealed;
            Effects::one(Effect::Repaint)
        }
        (
            State::Hydrating { started: draw_started, .. },
            Event::DraftReady { now, reduced_motion, target_stamp },
        ) => {
            if reduced_motion {
                *state = State::Revealed;
                Effects::one(Effect::Repaint)
            } else {
                *state = State::Fading { draw_started, started: now, target_stamp };
                Effects::two(Effect::Repaint, Effect::WakeAfter(DRAW_STEP_INTERVAL))
            }
        }
        (State::Hydrating { started, draw }, Event::Tick { now, reduced_motion }) => {
            let elapsed = now.saturating_duration_since(started);
            if elapsed >= HYDRATION_TIMEOUT {
                // Hydration timed out without opening the default draft: reveal immediately (no fade).
                *state = State::Revealed;
                return Effects::one(Effect::Repaint);
            }
            let remaining = HYDRATION_TIMEOUT.saturating_sub(elapsed);
            match draw {
                DrawPhase::Drawing if reduced_motion || elapsed >= DRAW_DURATION => {
                    *state = State::Hydrating { started, draw: DrawPhase::Complete };
                    Effects::two(Effect::Repaint, Effect::WakeAfter(remaining))
                }
                DrawPhase::Drawing => {
                    let next = DRAW_STEP_INTERVAL.min(DRAW_DURATION.saturating_sub(elapsed));
                    Effects::two(Effect::Repaint, Effect::WakeAfter(next))
                }
                DrawPhase::Complete => Effects::one(Effect::WakeAfter(remaining)),
            }
        }
        (State::Fading { started, .. }, Event::Tick { now, reduced_motion }) => {
            let elapsed = now.saturating_duration_since(started);
            if reduced_motion || elapsed >= FADE_TIMEOUT {
                *state = State::Revealed;
                Effects::one(Effect::Repaint)
            } else {
                let next = DRAW_STEP_INTERVAL.min(FADE_TIMEOUT.saturating_sub(elapsed));
                Effects::two(Effect::Repaint, Effect::WakeAfter(next))
            }
        }
        (State::Revealed, _)
        | (State::Booting, Event::Tick { .. })
        | (State::Hydrating { .. }, Event::Activate { .. })
        | (State::Fading { .. }, Event::Activate { .. } | Event::DraftReady { .. }) => Effects::none(),
    }
}

/// Per-window splash state stored in `opencode_kernel::StateSlots` (zero `struct App` fields).
#[derive(Default)]
pub(crate) struct Splash {
    state: Cell<State>,
}

pub(crate) static SPLASH: Slot<Splash> = Slot::new();

fn should_show(s: &App) -> bool {
    crate::launch::onboarding::eligible_for_splash(s)
        && !crate::launch::offline(s)
        && !s.settings_open()
        && crate::launch::onboarding::is_pending()
        && *rune::Tracked::untracked(&s.route) == Route::Home
        && rune::Tracked::untracked(&s.tabs).is_empty()
}

/// Conditions under which an active `Hydrating` splash reveals immediately without a 300 ms fade:
/// offline/non-local/Drive launch, in-window Settings opening, or restored tabs / route changes.
fn should_reveal_immediately(s: &App) -> bool {
    !crate::launch::onboarding::eligible_for_splash(s)
        || crate::launch::offline(s)
        || s.settings_open()
        || *rune::Tracked::untracked(&s.route) != Route::Home
        || !rune::Tracked::untracked(&s.tabs).is_empty()
}

fn fade_target_stamp(s: &App) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    let route = rune::Tracked::untracked(&s.route);
    route.hash(&mut h);
    let tabs = rune::Tracked::untracked(&s.tabs);
    tabs.hash(&mut h);
    h.finish()
}

fn should_abort_fade(s: &App, target_stamp: u64) -> bool {
    !crate::launch::onboarding::eligible_for_splash(s)
        || crate::launch::offline(s)
        || s.settings_open()
        || fade_target_stamp(s) != target_stamp
}

/// Arms the first animation or timeout wake right after Frame 1 presents (`launch::ready`).
pub(crate) fn on_ready(s: &mut App, tx: &mut Tx) {
    let Some(state) = s.kernel.slots.try_untracked(&SPLASH).map(|slot| slot.state.get()) else {
        return;
    };
    let now = Instant::now();
    let reduced_motion = s.effective_reduced_motion_now();
    let delay = match state {
        State::Hydrating { started, draw } => {
            let elapsed = now.saturating_duration_since(started);
            if elapsed >= HYDRATION_TIMEOUT {
                Some(Duration::ZERO)
            } else if !reduced_motion && draw == DrawPhase::Drawing && elapsed < DRAW_DURATION {
                Some(DRAW_STEP_INTERVAL.min(DRAW_DURATION.saturating_sub(elapsed)))
            } else {
                Some(HYDRATION_TIMEOUT.saturating_sub(elapsed))
            }
        }
        State::Fading { started, .. } => {
            let elapsed = now.saturating_duration_since(started);
            if reduced_motion || elapsed >= FADE_TIMEOUT {
                Some(Duration::ZERO)
            } else {
                Some(DRAW_STEP_INTERVAL.min(FADE_TIMEOUT.saturating_sub(elapsed)))
            }
        }
        State::Booting | State::Revealed => None,
    };
    if let Some(delay) = delay {
        tx.wake_after(delay);
    }
}

fn apply_event(s: &mut App, event: Event, tx: &mut Tx) {
    let Some(current) = s.kernel.slots.try_untracked(&SPLASH).map(|slot| slot.state.get()) else {
        return;
    };
    if current == State::Revealed {
        return;
    }
    let mut state = current;
    let effects = step(&mut state, event);
    if let Some(slot) = s.kernel.slots.try_untracked(&SPLASH) {
        slot.state.set(state);
    }
    let mut armed = false;
    let mut repaint = false;
    for effect in effects {
        match effect {
            Effect::WakeAfter(dur) => {
                tx.wake_after(dur);
                armed = true;
            }
            Effect::Repaint => repaint = true,
        }
    }
    if repaint && !armed {
        tx.wake_after(Duration::ZERO);
    }
}

/// Immediately reveals the app without a 300 ms fade (for bypassed/ineligible launches, offline
/// fallback, deferred Desktop seeds, restored tabs, or in-window Settings).
pub(crate) fn reveal_now(s: &mut App, tx: &mut Tx) {
    apply_event(s, Event::RevealNow, tx);
}

/// Notifies the splash that first-launch onboarding created and opened the default-project draft
/// (transitions to the 300 ms ease-out fade into New Session, or skips straight to `Revealed`
/// under reduced motion or open Settings).
pub(crate) fn onboarding_settled(s: &mut App, tx: &mut Tx) {
    if s.settings_open() {
        reveal_now(s, tx);
        return;
    }
    apply_event(
        s,
        Event::DraftReady {
            now: Instant::now(),
            reduced_motion: s.effective_reduced_motion_now(),
            target_stamp: fade_target_stamp(s),
        },
        tx,
    );
}

/// Per-frame poll advancing the stroke draw, 30 s hydration cap, instant reveals, and 350 ms fade.
pub(crate) fn poll(s: &mut App, tx: &mut Tx) -> bool {
    let Some(current) = s.kernel.slots.try_untracked(&SPLASH).map(|slot| slot.state.get()) else {
        return false;
    };
    if current == State::Revealed {
        return false;
    }
    let now = Instant::now();
    let reduced_motion = s.effective_reduced_motion_now();
    let event = match current {
        State::Booting => Event::Activate { show: should_show(s), now, reduced_motion },
        State::Hydrating { .. }
            if should_reveal_immediately(s) || !crate::launch::onboarding::is_pending() =>
        {
            Event::RevealNow
        }
        State::Hydrating { .. } => Event::Tick { now, reduced_motion },
        State::Fading { target_stamp, .. } if should_abort_fade(s, target_stamp) => Event::RevealNow,
        State::Fading { .. } => Event::Tick { now, reduced_motion },
        State::Revealed => return false,
    };
    let mut state = current;
    let effects = step(&mut state, event);
    if let Some(slot) = s.kernel.slots.try_untracked(&SPLASH) {
        slot.state.set(state);
    }
    let mut changed = false;
    for effect in effects {
        match effect {
            Effect::WakeAfter(dur) => tx.wake_after(dur),
            Effect::Repaint => changed = true,
        }
    }
    changed
}

/// Top padding matching Official Electron's `first-launch-splash` (`splash.tsx:31-59`) and Rune's
/// draft panel inset (`shell/view/chrome.rs`, `shell/view/draft.rs:59`).
fn pad_top(zoom: f32) -> f32 {
    let z = zoom.max(0.25);
    if cfg!(target_os = "macos") {
        36.0_f32.max(36.0 / z) + 8.0
    } else if cfg!(target_os = "windows") {
        36.0_f32.max(44.0 / z.min(1.0)) + 1.0
    } else {
        let c = super::chrome();
        if c.caption_row { c.row_h + 1.0 } else { 36.0 + 8.0 }
    }
}

/// Builds the 6-path `478×128` outlined WeiLai wordmark trimmed to normalized `progress` (`0..=1`),
/// matching SVG `pathLength="1"` (`splash.css:1-14`) with a non-scaling `1.0` stroke
/// (`Shape::view_box` preserves point stroke width).
fn wordmark_shape(color: Color, progress: f32) -> Shape {
    let paths = wordmark_paths();
    let style = StrokeStyle::new().with_cap(LineCap::Butt).with_join(LineJoin::Miter);
    let p = progress.clamp(0.0, 1.0);
    if p <= 0.0 {
        return Shape::new().view_box(WORDMARK_VIEW_W, WORDMARK_VIEW_H);
    }
    if p >= 1.0 {
        let mut shape = Shape::with_capacity(WORDMARK_PATHS.len() * 2).view_box(WORDMARK_VIEW_W, WORDMARK_VIEW_H);
        for path in paths {
            shape = shape.stroke_path_styled(path, 1.0, &style, color);
        }
        return shape;
    }
    let mut combined = Shape::with_capacity(WORDMARK_PATHS.len() * 2).view_box(WORDMARK_VIEW_W, WORDMARK_VIEW_H);
    for path in paths {
        let letter = Shape::new().stroke_path_styled(path, 1.0, &style, color).drawn(p);
        combined.ops.extend(letter.ops);
    }
    combined
}

/// Renders the full-window first-launch splash overlay while `Hydrating` or `Fading`; returns `None`
/// once revealed so returning users incur zero layout or paint overhead.
pub(super) fn view(s: &App, p: &Pal, cx: &Cx<App>, zoom: f32, reduced_motion: bool) -> Option<El> {
    let slot = s.kernel.slots.try_untracked(&SPLASH)?;
    let now = Instant::now();
    let mut state = slot.state.get();
    if state == State::Booting {
        for _ in step(&mut state, Event::Activate { show: should_show(s), now, reduced_motion }) {}
        slot.state.set(state);
    }
    let (draw_started, opacity, fading) = match state {
        State::Booting | State::Revealed => return None,
        State::Hydrating { started, .. } => {
            if should_reveal_immediately(s) {
                for _ in step(&mut state, Event::RevealNow) {}
                slot.state.set(state);
                return None;
            }
            (started, 1.0, false)
        }
        State::Fading { draw_started, started, target_stamp } => {
            if should_abort_fade(s, target_stamp) || reduced_motion {
                for _ in step(&mut state, Event::RevealNow) {}
                slot.state.set(state);
                return None;
            }
            let t = (now.saturating_duration_since(started).as_secs_f32() / FADE_DURATION_SECS).clamp(0.0, 1.0);
            let opacity = (1.0 - Easing::EASE_OUT.eval(t)).clamp(0.0, 1.0);
            (draw_started, opacity, true)
        }
    };

    let progress = if reduced_motion {
        1.0
    } else {
        let t = (now.saturating_duration_since(draw_started).as_secs_f32() * 1000.0 / DRAW_DURATION_MS)
            .clamp(0.0, 1.0);
        Easing::EASE_OUT.eval(t)
    };

    let (raw_w, raw_h) = cx.window_size();
    let win_w = if raw_w > 0.0 { raw_w } else { 1280.0 };
    let win_h = if raw_h > 0.0 { raw_h } else { 800.0 };
    let top_pad = pad_top(zoom);
    let inner_w = (win_w - 64.0).max(0.0);
    let inner_h = (win_h - top_pad - 8.0).max(0.0);
    let top_offset = top_pad + inner_h * 0.25375;
    let mark_w = inner_w.min(WORDMARK_VIEW_W) * 0.8;
    let mark_h = mark_w * (WORDMARK_VIEW_H / WORDMARK_VIEW_W);
    let mark_x = (win_w - mark_w) * 0.5;

    let stroke = p.icon_faint.alpha(p.icon_faint.a * 0.5);
    let mark = (mark_w > 0.0 && mark_h > 0.0).then(|| {
        canvas(wordmark_shape(stroke, progress))
            .key("first-launch-splash-mark")
            .absolute(mark_x, top_offset)
            .size(mark_w, mark_h)
            .dir(Direction::Ltr)
    });

    let mut overlay = el()
        .key("first-launch-splash")
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .paint_order(100)
        .fill(p.bg_base)
        .opacity(opacity)
        .opacity_motion(Anim::INSTANT)
        .transition(Transition::none())
        .a11y_hidden()
        .children((!fading).then(|| {
            el().key("first-launch-splash-drag")
                .pin(Some(0.0), Some(0.0), Some(super::chrome().caption_w), None)
                .h(top_pad)
                .window_drag()
                .unmirrored()
        }))
        .children(mark);
    if fading {
        overlay = overlay.inert();
    }
    Some(overlay)
}
