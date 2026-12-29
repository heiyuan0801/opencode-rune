use super::{App, cell_tv};

#[derive(Clone, Copy, PartialEq, Eq)]
struct DockMorphStamp {
    route: u64,
    pending: (u64, u64),
    requests: (u64, u64),
    permission_sent: (u64, u64),
    settings: u64,
    dock: (u64, u64),
    source: (u64, u64),
}

#[derive(Default)]
pub(super) struct DockMorphStampCell(std::cell::Cell<Option<DockMorphStamp>>);

pub(super) static DOCK_MORPH_STAMP: opencode_kernel::Slot<DockMorphStampCell> = opencode_kernel::Slot::new();

fn dock_morph_stamp(s: &App) -> DockMorphStamp {
    use rune::Tracked;
    let sl = &s.kernel.slots;
    DockMorphStamp {
        route: Tracked::version(&s.route),
        pending: cell_tv(&s.pending),
        requests: cell_tv(&s.requests),
        permission_sent: (sl.cell_id(&crate::permission::PERMISSION_SENT), sl.version(&crate::permission::PERMISSION_SENT)),
        settings: Tracked::version(&s.settings),
        dock: (sl.cell_id(&crate::question::QUESTION), sl.version(&crate::question::QUESTION)),
        source: cell_tv(&s.source),
    }
}

/// Stamp-gates `permission::sync` + `dock_face_changed_since_stream` when `pending` is empty
/// so steady frames skip redundant `dock_face_str()` evaluations while non-empty pending queues
/// always reconcile `auto_accepts()` eligibility.
pub(super) fn poll_dock_morph(s: &mut App, tx: &mut rune::Tx) -> bool {
    if rune::Tracked::untracked(&s.pending).is_empty() {
        let cur = dock_morph_stamp(s);
        if s.kernel.slots.untracked(&DOCK_MORPH_STAMP).0.get() == Some(cur) {
            return false;
        }
    }
    session_view::dock::permission::sync(s);
    if let Some(id) = s.popup.tag_str().and_then(|tag| tag.strip_prefix(crate::permission::MENU_TAG))
        && s.dock_face_str() != Some(id)
    {
        crate::popup::dismiss(s, tx);
    }
    if s.dock_face_changed_since_stream() {
        s.morph(tx);
    }
    let next = rune::Tracked::untracked(&s.pending).is_empty().then(|| dock_morph_stamp(s));
    s.kernel.slots.untracked(&DOCK_MORPH_STAMP).0.set(next);
    false
}
