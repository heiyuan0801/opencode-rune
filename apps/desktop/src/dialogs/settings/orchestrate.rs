//! RPC jobs for role configuration in Settings › Models.
use super::pages;
use crate::App;
use crate::jobs::Apply;
use rune::Tx;

pub(super) static ORCHESTRATE_ROLES: opencode_kernel::Slot<pages::models_orchestrate::OrchestrateState> = opencode_kernel::Slot::new();

impl App {
    pub(super) fn dispatch_orchestrate(&mut self, ev: pages::models_orchestrate::OrchestrateEvent) -> pages::models_orchestrate::OrchestrateEffect {
        let mut state = self.kernel.slots.try_get(&ORCHESTRATE_ROLES).cloned().unwrap_or_default();
        let (changed, effect) = pages::models_orchestrate::step(&mut state, ev);
        if changed {
            self.kernel.slots.insert(&ORCHESTRATE_ROLES, state);
        }
        effect
    }

    pub(super) fn run_orchestrate_effect(&self, server: String, effect: pages::models_orchestrate::OrchestrateEffect) {
        use pages::models_orchestrate::{OrchestrateEffect, OrchestrateEvent, parse_roles};
        match effect {
            OrchestrateEffect::None => {}
            OrchestrateEffect::FetchConfig => {
                self.job_async(move |srv| async move {
                    let res = srv
                        .write("POST", "/api/rpc/rune.weilai-chat/getOrchestrateConfig", Some(serde_json::json!({ "input": {} }))).await
                        .ok()
                        .and_then(|v| parse_roles(&v));
                    Box::new(move |s: &mut App, tx: &mut Tx| {
                        let ev = match res {
                            Some(roles) => OrchestrateEvent::ConfigLoaded { server, roles },
                            None => OrchestrateEvent::ConfigFailed { server },
                        };
                        let _ = s.dispatch_orchestrate(ev);
                        tx.instant();
                    }) as Apply
                });
            }
            OrchestrateEffect::SaveRole { role, model_key } => {
                self.job_async(move |srv| async move {
                    let res = srv
                        .write(
                            "POST",
                            "/api/rpc/rune.weilai-chat/setOrchestrateRole",
                            Some(serde_json::json!({ "input": { "role": role, "modelKey": model_key } })),
                        ).await
                        .ok()
                        .and_then(|v| {
                            let ok = v.get("output").and_then(|o| o.get("ok")).and_then(serde_json::Value::as_bool).unwrap_or(true);
                            ok.then(|| parse_roles(&v)).flatten()
                        });
                    Box::new(move |s: &mut App, tx: &mut Tx| {
                        match res {
                            Some(roles) => {
                                let _ = s.dispatch_orchestrate(OrchestrateEvent::RoleSaved { server, roles });
                                s.sync_catalogs(None);
                            }
                            None => {
                                let next = s.dispatch_orchestrate(OrchestrateEvent::SaveFailed { server: server.clone() });
                                s.run_orchestrate_effect(server, next);
                            }
                        }
                        tx.instant();
                    }) as Apply
                });
            }
        }
    }

    pub(super) fn ensure_orchestrate_roles_loaded(&mut self) {
        let Some(server) = self.live_server_ref().map(|s| s.base.clone()) else { return };
        let effect = self.dispatch_orchestrate(pages::models_orchestrate::OrchestrateEvent::EnsureLoaded { server: server.clone() });
        self.run_orchestrate_effect(server, effect);
    }
}
