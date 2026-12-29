//! Desktop RPC adapter for `rune.weilai-plugins` (`SettingsHost` plugin manager methods).

use opencode_feature_settings::host::{InstallPluginReq, SettingsHost as _, WeiLaiPluginsView};
use opencode_feature_settings::pages::extensions_plugins::{
    PluginsEffect, PluginsEvent, PluginsSyncState, parse_list_reply, parse_mutation_reply, step_sync,
};
use opencode_kernel::Slot;
use rune::Tx;
use serde_json::json;

use crate::App;
use crate::jobs::Apply;

static WEILAI_PLUGINS: Slot<PluginsSyncState> = Slot::new();

fn dispatch(app: &mut App, ev: PluginsEvent) -> PluginsEffect {
    let mut state = app.kernel.slots.try_get(&WEILAI_PLUGINS).cloned().unwrap_or_default();
    let (changed, effect) = step_sync(&mut state, ev);
    if changed {
        app.kernel.slots.insert(&WEILAI_PLUGINS, state);
    }
    effect
}

fn run_effect(app: &App, server: String, effect: PluginsEffect) {
    match effect {
        PluginsEffect::None => {}
        PluginsEffect::FetchList { directory } => {
            app.job_async(move |srv| async move {
                let res = srv
                    .write("POST", "/api/rpc/rune.weilai-plugins/listPlugins", Some(json!({ "input": { "directory": directory } }))).await
                    .map_err(|e| e.to_string())
                    .and_then(|v| parse_list_reply(&v).ok_or_else(|| "无法解析插件列表".to_owned()));
                Box::new(move |s: &mut App, tx: &mut Tx| {
                    let ev = match res {
                        Ok((plugins, global_dir, project_dir)) => PluginsEvent::ListLoaded {
                            server,
                            plugins,
                            global_dir,
                            project_dir,
                        },
                        Err(message) => PluginsEvent::ListFailed { server, message },
                    };
                    let _ = dispatch(s, ev);
                    tx.instant();
                }) as Apply
            });
        }
        PluginsEffect::RunToggle { id, enabled, directory } => {
            app.job_async(move |srv| async move {
                let res = srv
                    .write(
                        "POST",
                        "/api/rpc/rune.weilai-plugins/togglePlugin",
                        Some(json!({ "input": { "id": id, "enabled": enabled, "directory": directory } })),
                    ).await
                    .map_err(|e| e.to_string())
                    .and_then(|v| parse_mutation_reply(&v));
                Box::new(move |s: &mut App, tx: &mut Tx| {
                    let ok = res.is_ok();
                    let _ = dispatch(s, PluginsEvent::MutationFinished { server, result: res });
                    if ok {
                        crate::status_toast::say(s, "已更新插件状态", if enabled { "已启用，重启服务后生效" } else { "已禁用，重启服务后生效" });
                    }
                    tx.instant();
                }) as Apply
            });
        }
        PluginsEffect::RunInstall { req } => {
            let name_toast = req.name.clone();
            app.job_async(move |srv| async move {
                let body = json!({
                    "input": {
                        "name": req.name,
                        "scope": req.scope,
                        "directory": req.directory,
                        "code": req.code,
                        "sourcePath": req.source_path,
                        "template": req.template,
                    }
                });
                let res = srv
                    .write("POST", "/api/rpc/rune.weilai-plugins/installPlugin", Some(body)).await
                    .map_err(|e| e.to_string())
                    .and_then(|v| parse_mutation_reply(&v));
                Box::new(move |s: &mut App, tx: &mut Tx| {
                    let ok = res.is_ok();
                    let _ = dispatch(s, PluginsEvent::MutationFinished { server, result: res });
                    if ok {
                        crate::status_toast::succeed(s, "插件已安装", format!("已写入 {name_toast}，重启服务后生效"));
                    }
                    tx.instant();
                }) as Apply
            });
        }
        PluginsEffect::RunDelete { id, directory } => {
            app.job_async(move |srv| async move {
                let res = srv
                    .write(
                        "POST",
                        "/api/rpc/rune.weilai-plugins/deletePlugin",
                        Some(json!({ "input": { "id": id, "directory": directory } })),
                    ).await
                    .map_err(|e| e.to_string())
                    .and_then(|v| parse_mutation_reply(&v));
                Box::new(move |s: &mut App, tx: &mut Tx| {
                    let ok = res.is_ok();
                    let _ = dispatch(s, PluginsEvent::MutationFinished { server, result: res });
                    if ok {
                        crate::status_toast::say(s, "已删除插件", "重启服务后生效");
                    }
                    tx.instant();
                }) as Apply
            });
        }
    }
}

pub(super) fn view(app: &App) -> WeiLaiPluginsView {
    let state = app.kernel.slots.try_get(&WEILAI_PLUGINS);
    if let Some(srv) = app.live_server_ref()
        && state.and_then(PluginsSyncState::server) != Some(srv.base.as_str())
    {
        app.later(Box::new(|s: &mut App, _: &mut Tx| ensure_loaded(s)));
    }
    state.map_or_else(WeiLaiPluginsView::default, PluginsSyncState::to_view)
}

pub(super) fn ensure_loaded(app: &mut App) {
    let Some(server) = app.live_server_ref().map(|s| s.base.clone()) else { return };
    let directory = app.active_session_directory();
    let effect = dispatch(app, PluginsEvent::EnsureLoaded { server: server.clone(), directory });
    run_effect(app, server, effect);
}

pub(super) fn refresh(app: &mut App) {
    let Some(server) = app.live_server_ref().map(|s| s.base.clone()) else { return };
    let directory = app.active_session_directory();
    let effect = dispatch(app, PluginsEvent::Refresh { server: server.clone(), directory });
    run_effect(app, server, effect);
}

pub(super) fn toggle(app: &mut App, id: &str, enabled: bool, tx: &mut Tx) {
    let Some(server) = app.live_server_ref().map(|s| s.base.clone()) else { return };
    let directory = app.active_session_directory();
    let effect = dispatch(app, PluginsEvent::Toggle {
        server: server.clone(),
        id: id.to_owned(),
        enabled,
        directory,
    });
    tx.instant();
    run_effect(app, server, effect);
}

pub(super) fn install(app: &mut App, req: InstallPluginReq, tx: &mut Tx) {
    let Some(server) = app.live_server_ref().map(|s| s.base.clone()) else { return };
    let effect = dispatch(app, PluginsEvent::Install { server: server.clone(), req });
    tx.instant();
    run_effect(app, server, effect);
}

pub(super) fn delete(app: &mut App, id: &str, tx: &mut Tx) {
    let Some(server) = app.live_server_ref().map(|s| s.base.clone()) else { return };
    let directory = app.active_session_directory();
    let effect = dispatch(app, PluginsEvent::Delete {
        server: server.clone(),
        id: id.to_owned(),
        directory,
    });
    tx.instant();
    run_effect(app, server, effect);
}
