//! Desktop host implementations for sidebar session context menu submenus & actions:
//! - 在新窗口中打开 (`open_in_new_window`)
//! - 项目 (`project_menu` / `run_project_menu`)
//! - 分区 (`section_menu` / `run_section_menu`)
//! - 创建聊天分支 (`fork_latest` / `fork_pick`)
//! - 分享 (`share_session`)

use opencode_feature_session_menu::SessionMenuHost as _;
use opencode_kit::model::{Message, SessionInfo};
use opencode_kit::servers::ServerKey;
use opencode_ui::popup::{Item, Menu};
use rune::Tx;
use rune_theme_opencode::icons as ic;

use crate::App;
use crate::tabs::sections as sec;

fn active_session_info<'a>(s: &'a App, server: &ServerKey, id: &str) -> Option<&'a SessionInfo> {
    (*server == *crate::servers::runtime::active(s)).then(|| s.session(id)).flatten()
}

/// Opens `(server, id)` in a brand-new WeiLai desktop window.
pub(crate) fn open_in_new_window(s: &mut App, server: &ServerKey, id: &str) {
    if crate::windows::open_session_window(s, server, id).is_none() {
        s.toast_fail("无法打开新窗口".into(), "当前环境不支持创建独立窗口".into());
    }
}

/// Builds the "项目" submenu showing the session's current project, other projects, and settings.
pub(crate) fn project_menu(s: &App, server: &ServerKey, id: &str) -> Option<Menu> {
    let info = active_session_info(s, server, id);
    let current_proj = info.and_then(|i| s.project_for_session(i));
    let current_id = current_proj.map(|p| p.id.as_str());
    let mut menu = Menu::new("项目").min_width(184.0);
    let projects: Vec<_> = s.projects.iter().filter(|p| !p.directory.is_empty()).collect();
    if !projects.is_empty() {
        for p in &projects {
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
    menu = menu.item(Item::new("proj:open-folder", "打开新项目…").icon(&ic::FOLDER_ADD_LEFT));
    Some(menu)
}

/// Executes a picked item from [`project_menu`].
pub(crate) fn run_project_menu(s: &mut App, server: &ServerKey, menu_id: &str, tx: &mut Tx) -> bool {
    let Some(rest) = menu_id.strip_prefix("proj:") else { return false };
    if rest == "open-folder" {
        s.open_project_dialog(tx);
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

/// Builds the "分区" submenu allowing a session tab to create, join, or leave a sidebar section.
pub(crate) fn section_menu(s: &App, server: &ServerKey, id: &str, uid: Option<&str>) -> Option<Menu> {
    let resolved_uid = uid.map(str::to_owned).unwrap_or_else(|| crate::tabs::session_uid(server, id));
    let doc = &sec::state(s).doc;
    let own = doc.section_of(&resolved_uid).map(|x| x.id.as_str());
    let mut menu = Menu::new("分区")
        .min_width(176.0)
        .item(Item::new("sec:new", "新建分区").icon(&ic::PLUS));
    if !doc.sections.is_empty() {
        menu = menu.separator();
        for sec_item in &doc.sections {
            menu = menu.item(
                Item::new(format!("sec:in:{}", sec_item.id), sec_item.name.clone())
                    .checked(own == Some(sec_item.id.as_str())),
            );
        }
    }
    if own.is_some() {
        menu = menu.separator().item(Item::new("sec:out", "移出分区").icon(&ic::CLOSE_SMALL));
    }
    Some(menu)
}

/// Executes a picked item from [`section_menu`].
pub(crate) fn run_section_menu(s: &mut App, server: &ServerKey, id: &str, uid: Option<&str>, menu_id: &str, tx: &mut Tx) -> bool {
    if !menu_id.starts_with("sec:") {
        return false;
    }
    let resolved_uid = if let Some(u) = uid {
        u.to_owned()
    } else {
        let candidate = crate::tabs::session_uid(server, id);
        if s.tab(&candidate).is_none() {
            crate::servers::runtime::with_server(s, server, |a| a.open_in_background(id));
        }
        candidate
    };
    if !s.settings.sidebar_sections() {
        s.settings.sidebar_sections = Some(true);
        crate::settings::save(&s.settings);
    }
    let uids = vec![resolved_uid];
    match menu_id {
        "sec:new" => sec::create(s, &uids, tx),
        "sec:out" => sec::ungroup(s, &uids),
        _ => {
            if let Some(sec_id) = menu_id.strip_prefix("sec:in:") {
                sec::move_to(s, &uids, sec_id);
            }
        }
    }
    tx.instant();
    true
}

/// Forks the full session `(server, id)` from its latest settled message.
pub(crate) fn fork_latest(s: &mut App, server: &ServerKey, id: &str, tx: &mut Tx) {
    crate::servers::runtime::with_server(s, server, |a| {
        if !a.fork_full(id, tx) {
            a.toast_fail("无法创建分支".into(), "当前会话暂无可分叉的消息或正在分叉中".into());
        }
    });
}

/// Opens `(server, id)` and launches the "Fork from message" turn picker.
pub(crate) fn fork_pick(s: &mut App, server: &ServerKey, id: &str, tx: &mut Tx) {
    crate::servers::runtime::with_server(s, server, |a| {
        a.open(id, tx);
        if !a.open_fork_dialog(tx) {
            a.toast_fail("无法创建分支".into(), "当前会话暂无可选择的历史消息节点".into());
        }
    });
}

/// Shares `(server, id)` by copying a clean Markdown transcript to the clipboard (falling back to
/// JSON export if the transcript has not been loaded locally yet).
pub(crate) fn share_session(s: &mut App, server: &ServerKey, id: &str, tx: &mut Tx) {
    let markdown = crate::servers::runtime::with_server(s, server, |a| {
        a.unpack_all_cold(id);
        let title = a.session(id).map(|i| crate::session_menu::title_of(i)).unwrap_or_else(|| id.to_owned());
        let transcript = a.transcript(id)?;
        if transcript.messages.is_empty() {
            return None;
        }
        let mut out = format!("# {title}\n\n");
        for msg in &transcript.messages {
            match msg {
                Message::User { text, .. } => {
                    let body = text.as_cow();
                    if !body.trim().is_empty() {
                        out.push_str("## User\n\n");
                        out.push_str(body.trim());
                        out.push_str("\n\n");
                    }
                }
                Message::Assistant(ast) => {
                    let mut reply = String::new();
                    for part in &ast.parts {
                        if let opencode_kit::model::Part::Text { text: t } = part {
                            let s = t.as_cow();
                            if !s.trim().is_empty() {
                                if !reply.is_empty() {
                                    reply.push_str("\n\n");
                                }
                                reply.push_str(s.trim());
                            }
                        }
                    }
                    if !reply.is_empty() {
                        out.push_str("## Assistant\n\n");
                        out.push_str(&reply);
                        out.push_str("\n\n");
                    }
                }
                _ => {}
            }
        }
        Some(out)
    })
    .flatten();

    if let Some(md) = markdown {
        tx.copy(md);
        s.toast_succeed("已复制分享内容".into(), "Markdown 对话内容已复制到剪贴板".into());
    } else {
        crate::session_menu::export_session_on(s, server, id);
    }
}

/// Whether `(server, id)` is currently archived.
pub(crate) fn is_archived(s: &App, server: &ServerKey, id: &str) -> bool {
    active_session_info(s, server, id).is_some_and(|i| i.archived().is_some())
}

/// Moves a pinned tab toward the top of `s.tabs` so pinning is immediately visible in Side Tabs.
pub(crate) fn reorder_pinned_tab(s: &mut App, server: &ServerKey, id: &str, now_pinned: bool) {
    if !now_pinned {
        return;
    }
    let Some(idx) = s.tabs.iter().position(|t| !t.is_draft() && t.server == *server && t.id == id) else {
        return;
    };
    let pinned_count = s
        .tabs
        .iter()
        .take(idx)
        .filter(|t| {
            !t.is_draft()
                && s.project_state
                    .recent
                    .pins
                    .contains(&crate::view::sidebar::state::key(t.server.as_str(), &t.id))
        })
        .count();
    if pinned_count < idx {
        let tab = s.tabs.remove(idx);
        s.tabs.insert(pinned_count, tab);
        s.save_tabs();
    }
}
