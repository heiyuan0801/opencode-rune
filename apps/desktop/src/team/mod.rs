//! WeiLai multi-worker team collaboration UI (sidebar tree, session top bar, create-worker modal,
//! and kernel feature registration).

mod activity;
pub(crate) mod bar;
pub(crate) mod create_modal;
mod overview;
mod queue;
pub(crate) mod sidebar;
pub(crate) mod state;
mod sync;

use opencode_kernel::{Feature, KernelBuilder, OverlayRegistration};

use crate::App;

pub(crate) use state::{OVERLAY_ID, TEAM_SLOT, slot_version};

pub struct TeamFeature;

impl Feature<App> for TeamFeature {
    fn id(&self) -> &'static str {
        "feature.weilai_team"
    }

    fn register(&self, builder: &mut KernelBuilder<App>) {
        builder.register_slot(&TEAM_SLOT);
        overview::register(builder);
        queue::register(builder);
        builder.register_overlay(
            OverlayRegistration::<App>::new(OVERLAY_ID)
                .with_render(crate::overlays::layer::DIALOG, |s, cx| {
                    let p = &crate::palette::pal(s.dark(cx));
                    create_modal::view(s, p, cx)
                })
                .above(crate::weilai_auth::OVERLAY_ID)
                .with_key(create_modal::key)
                .with_dismiss(create_modal::close),
        );
        builder.schedule(crate::tick::stage::REACT_STATUS, "team.poll", sync::poll);
    }
}

pub(crate) fn retained_bytes(s: &App) -> usize {
    let store = s.kernel.slots.untracked(&TEAM_SLOT);
    let teams = store.sync.teams();
    let mut bytes = store.sync.server().map_or(0, str::len) + size_of_val(teams) + overview::retained_bytes(s);
    for team in teams {
        bytes += team.id.capacity() + team.lead_session_id.capacity() + team.lead_title.capacity() + team.status.capacity()
            + team.workers.capacity() * size_of::<state::TeamWorkerView>();
        if let Some(m) = team.lead_model.as_deref() {
            bytes += size_of_val(m) + m.provider.capacity() + m.id.capacity() + m.variant.capacity();
        }
        for w in &team.workers {
            bytes += w.id.capacity() + w.session_id.capacity() + w.label.capacity() + w.role.capacity()
                + w.model_key.capacity() + w.variant.capacity() + w.last_summary.capacity()
                + w.worktree.as_ref().map_or(0, String::capacity) + w.last_report_id.as_ref().map_or(0, String::capacity)
                + size_of_val(w.queue.as_ref()) + w.queue.retained_bytes();
        }
    }
    bytes
}
