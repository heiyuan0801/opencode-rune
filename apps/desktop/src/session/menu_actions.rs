//! WeiLai session actions shared by tabs, project lists, and the Recent sidebar.
//! The caller checks out the target server before building these rows.

use opencode_feature_session_menu::{Line, Spot, Target, SessionMenuHost as _};
use opencode_kit::servers::ServerKey;
use opencode_ui::popup::{Item, Menu};
use rune::Tx;
use rune_theme_opencode::icons as ic;

use crate::App;
use crate::view::sidebar::sections;

pub(crate) fn additional(s: &App, t: &Target) -> Vec<Line> {
    let Some(info) = super::menu::session_lookup(s, &t.id) else { return Vec::new() };
    let root = info.parent.is_none();
    let archived = info.is_archived();
    let mut lines = vec![Line::Sep];
    #[cfg(not(target_arch = "wasm32"))]
    lines.push(Line::Extra(Item::new("open-new-window", "在新窗口中打开").icon(&ic::SQUARE_ARROW_TOP_RIGHT)));
    lines.push(Line::Sub {
        id: "project-menu".into(), title: "项目".into(), enabled: true, menu: project_menu(s, &t.id),
    });
    let pinned = crate::tabs::pins::state(s).doc.is_pinned_on(&t.server, &t.id);
    if t.spot == Spot::Row && !pinned && !archived {
        let uid = crate::tabs::session_uid(&t.server, &t.id);
        lines.push(Line::Sub {
            id: "sec:add".into(), title: opencode_i18n::t!("rune.sections.addTo").into(),
            enabled: true, menu: sections::session_add_to(s, &uid),
        });
    }
    if root {
        let menu = Menu::new("创建聊天分支")
            .min_width(184.0)
            .item(Item::new("fork-latest", "从当前对话创建分支").icon(&ic::BRANCH_OUT))
            .item(Item::new("fork-pick", "选择消息节点创建分支…").icon(&ic::FORK));
        lines.push(Line::Sub { id: "fork-menu".into(), title: "创建聊天分支".into(), enabled: true, menu });
    }
    lines.push(Line::Extra(Item::new("share", "分享").icon(&ic::OUTLINE_SHARE).enabled(!s.exporting(&t.server, &t.id))));
    if root {
        let entry = if archived {
            Item::new("unarchive", "取消归档")
        } else {
            Item::new("archive", opencode_i18n::t!("common.archive"))
        };
        lines.push(Line::Extra(entry.icon(&ic::ARCHIVE)));
    }
    lines
}

pub(super) fn run(s: &mut App, t: &Target, picked: &str, tx: &mut Tx) -> bool {
    let (server, id) = (&t.server, t.id.as_str());
    match picked {
        #[cfg(not(target_arch = "wasm32"))]
        "open-new-window" => {
            let opened = crate::servers::runtime::with_server(s, server, |app| {
                crate::windows::open_session_window(app, server, id)
            });
            if opened.flatten().is_none() {
                s.toast_fail("无法打开新窗口", "当前环境不支持创建独立窗口");
            }
        }
        "fork-latest" => fork_latest(s, server, id, tx),
        "fork-pick" => fork_pick(s, server, id, tx),
        "archive" => {
            crate::servers::runtime::with_server(s, server, |a| a.archive_session(id, tx));
        }
        key if key.starts_with("sec:") && t.spot == Spot::Row => {
            return sections::run_session_menu(s, &crate::tabs::session_uid(server, id), key, tx);
        }
        _ => return run_project_menu(s, server, picked, tx),
    }
    true
}

/// Builds the "项目" submenu showing the session's current project, other projects, and settings.
fn project_menu(s: &App, id: &str) -> Menu {
    let info = super::menu::session_lookup(s, id);
    let current_proj = info.and_then(|i| s.project_for_session(i));
    let current_id = current_proj.map(|p| p.id.as_str());
    let mut menu = Menu::new("项目").min_width(184.0);
    let mut projects = s.projects.iter().filter(|p| !p.directory.is_empty()).peekable();
    if projects.peek().is_some() {
        for p in projects {
            let label = if p.name.is_empty() { p.directory.as_str() } else { p.name.as_str() };
            menu = menu.item(
                Item::new(format!("proj:new:{}", p.id), label)
                    .icon(&ic::FOLDER)
                    .checked(current_id == Some(p.id.as_str())),
            );
        }
        menu = menu.separator();
    }
    if let Some(proj) = current_proj {
        menu = menu.item(Item::new(format!("proj:settings:{}", proj.id), "项目设置…").icon(&ic::SETTINGS_GEAR));
    }
    menu.item(Item::new("proj:open-folder", "打开新项目…").icon(&ic::FOLDER_ADD_LEFT))
}

/// Executes a picked item from [`project_menu`].
fn run_project_menu(s: &mut App, server: &ServerKey, menu_id: &str, tx: &mut Tx) -> bool {
    let Some(rest) = menu_id.strip_prefix("proj:") else { return false };
    if rest == "open-folder" {
        crate::servers::runtime::with_server(s, server, |a| a.open_project_dialog(tx));
        return true;
    }
    if let Some(pid) = rest.strip_prefix("settings:") {
        s.open_project_settings(server, pid, tx);
        return true;
    }
    if let Some(pid) = rest.strip_prefix("new:") {
        let dir = crate::servers::runtime::with_server(s, server, |a| a.project(pid).map(|p| p.directory.clone())).flatten();
        if let Some(dir) = dir {
            if *server != *crate::servers::runtime::active(s) {
                crate::servers::runtime::switch(s, server);
            }
            s.new_session_in(&dir, tx);
        }
        return true;
    }
    false
}

/// Forks the full session `(server, id)` from its latest settled message.
fn fork_latest(s: &mut App, server: &ServerKey, id: &str, tx: &mut Tx) {
    crate::servers::runtime::with_server(s, server, |a| {
        if !a.fork_full(id, tx) {
            a.toast_fail("无法创建分支", "当前会话暂无可分叉的消息或正在分叉中");
        }
    });
}

/// Opens `(server, id)` and launches the "Fork from message" turn picker.
fn fork_pick(s: &mut App, server: &ServerKey, id: &str, tx: &mut Tx) {
    crate::servers::runtime::with_server(s, server, |a| {
        a.open(id, tx);
        if a.active_session_id() != Some(id) || !a.open_fork_dialog(tx) {
            a.toast_fail("无法创建分支", "当前会话暂无可选择的历史消息节点");
        }
    });
}
