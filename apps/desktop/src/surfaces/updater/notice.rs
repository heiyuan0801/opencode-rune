use super::{App, StateView, UPDATER_NOTICE};

/// Per-window deduplication for the two independent update notices.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct NoticeState {
    announced_installed: Option<String>,
    announced_available: Option<String>,
}

pub(super) enum NoticeEvent<'a> {
    StateChanged { view: &'a StateView, visible: bool, manual: bool },
    ManualAvailable(&'a str),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum NoticeEffect {
    None,
    Wake,
    NotifyAndWake,
}

pub(super) fn step_notice(state: &mut NoticeState, event: NoticeEvent<'_>) -> NoticeEffect {
    let (view, visible, manual) = match event {
        NoticeEvent::ManualAvailable(version) => {
            state.announced_available = Some(version.to_owned());
            return NoticeEffect::None;
        }
        NoticeEvent::StateChanged { view, visible, manual } => (view, visible, manual),
    };
    let version = view.version.as_deref().filter(|v| !v.trim().is_empty());
    match view.phase {
        "ready" | "download-required" | "installing" => {
            if state.announced_installed.as_deref() != version {
                state.announced_installed = None;
            }
            if view.phase != "installing"
                && let Some(version) = version
                && state.announced_available.as_deref() != Some(version)
            {
                if manual {
                    state.announced_available = Some(version.to_owned());
                } else if visible {
                    state.announced_available = Some(version.to_owned());
                    return NoticeEffect::NotifyAndWake;
                }
            }
            NoticeEffect::Wake
        }
        "installed" => {
            let Some(version) = version else { return NoticeEffect::None };
            if state.announced_installed.as_deref() == Some(version) {
                return NoticeEffect::None;
            }
            state.announced_installed = Some(version.to_owned());
            NoticeEffect::Wake
        }
        "disabled" | "up-to-date" | "downloading" => {
            state.announced_installed = None;
            NoticeEffect::None
        }
        _ => NoticeEffect::None,
    }
}

pub(super) fn mark_available_announced(s: &mut App, version: &str) {
    if !version.trim().is_empty() {
        step_notice(s.kernel.slots.get_mut(&UPDATER_NOTICE), NoticeEvent::ManualAvailable(version));
    }
}
