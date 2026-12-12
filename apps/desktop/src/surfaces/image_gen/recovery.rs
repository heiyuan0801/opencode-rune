//! Image conversations belong to the window, but a replaced server drops its job receiver.

use opencode_kit::servers::ServerKey;
use rune::Tracked;

use super::{CatalogState, GenPhase, HistoryOp, IMAGE_GEN, State, chat, source};
use crate::{App, Route, servers::runtime};

/// A signed-out half has a temporary address. Don't treat it as a new gallery or
/// destroy the draft while waiting for the original endpoint to return.
pub(super) fn waiting_for_server(s: &App) -> bool {
    let key = s.checkout.active_untracked().as_str();
    matches!(Tracked::untracked(&s.launch).phase(key), Some(crate::launch::Phase::Unlisted))
        && s.kernel.slots.untracked(&IMAGE_GEN).catalog.server()
            .and_then(|owner| owner.split_once('\0')).is_some_and(|(scope, _)| scope == key)
}

/// Invalidate replies and confirmation dialogs, preserving the draft's model
/// binding. Only a matching turn in refreshed history can confirm a lost reply.
pub(super) fn interrupt(st: &mut State) {
    let Some(server) = st.catalog.server().map(str::to_owned) else { return };
    match &st.phase {
        GenPhase::Generating { turn, .. } | GenPhase::Stopping { turn, .. } => {
            st.chat.unconfirmed = Some(chat::Pending { turn: turn.clone(), reference: st.chat.reference.clone() });
            st.phase = GenPhase::Failed("连接已变更，尚未确认生成结果。请先刷新历史，避免重复发送。".into());
        }
        #[cfg(not(target_arch = "wasm32"))]
        GenPhase::Importing { .. } => {
            st.phase = GenPhase::Failed("连接已变更，未能确认本地导入结果，请刷新历史。".into());
        }
        GenPhase::Idle | GenPhase::Failed(_) => {}
    }
    st.chat.catalog_epoch = st.chat.catalog_epoch.wrapping_add(1);
    st.chat.pane = chat::Pane::Thread;
    st.chat.can_import = false;
    st.chat.archive_version = None;
    st.chat.archive_total = 0;
    st.chat.notice = None;
    st.history_op = HistoryOp::Idle;
    st.history = Vec::new();
    st.images = Default::default();
    st.preferred_preview = None;
    st.storage_dir = None;
    st.catalog = CatalogState::Unavailable { server, message: Some("连接已变更，请刷新模型与历史。".into()) };
    st.bump();
}

pub(crate) fn on_server_replaced(s: &mut App, key: &ServerKey, old_base: &str) {
    let Some(st) = s.kernel.slots.try_untracked(&IMAGE_GEN) else { return };
    let Some((scope, base)) = st.catalog.server().and_then(|owner| owner.split_once('\0')) else { return };
    if scope != key.as_str() {
        return;
    }
    if old_base.is_empty() {
        // Relisting an offline half. Its missing address cannot identify a live request.
        if !s.live_server_ref().is_some_and(|srv| srv.project_scope() == scope && srv.base == base) {
            return;
        }
    } else if old_base == base {
        interrupt(s.kernel.slots.get_mut(&IMAGE_GEN));
    } else {
        return;
    }
    if *s.route == Route::ImageGen && s.checkout.active_untracked() == key {
        reload_when_active(s, key.clone());
    }
}

/// The window must finish its checkout before reading the new catalog.
/// Only list models and history, never replay a write.
pub(super) fn reload_when_active(s: &App, key: ServerKey) {
    let epoch = s.kernel.slots.untracked(&IMAGE_GEN).chat.catalog_epoch;
    s.later(Box::new(move |s, tx| {
        if *s.route == Route::ImageGen && s.checkout.active_untracked() == &key && runtime::desired(s) == key
            && s.kernel.slots.untracked(&IMAGE_GEN).chat.catalog_epoch == epoch
        {
            source::ensure_loaded(s, tx);
        }
    }));
}
