//! WeiLai multi-worker team collaboration UI (sidebar tree, session top bar, create-worker modal,
//! and kernel feature registration).

pub(crate) mod bar;
pub(crate) mod create_modal;
pub(crate) mod sidebar;
pub(crate) mod state;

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
        builder.schedule(crate::tick::stage::REACT_STATUS, "team.poll", |s, now, tx| state::poll(s, now, tx));
    }
}
