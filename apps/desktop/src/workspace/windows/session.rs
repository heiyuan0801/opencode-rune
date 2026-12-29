use crate::App;
use rune::WindowHandle;
use crate::tabs::Tab;
use super::{Window, store, open::{Seed, open}};

/// Opens a specific session `(server, id)` in a new standalone desktop window.
pub fn open_session_window(s: &App, server: &opencode_kit::servers::ServerKey, id: &str) -> Option<WindowHandle> {
    let tab = s
        .tabs
        .iter()
        .find(|t| !t.is_draft() && t.server == *server && t.id == id)
        .cloned()
        .unwrap_or_else(|| {
            let info = (*server == *crate::servers::runtime::active(s)).then(|| s.session(id)).flatten();
            let title = info.map(|i| i.title.to_string()).unwrap_or_default();
            let dir = info.map(|i| i.directory.to_string()).unwrap_or_else(|| s.default_dir.to_string());
            Tab::session_on(id, server.clone(), title, dir)
        });
    let route = tab.route();
    let seed = Seed::from(s, vec![tab], route);
    let mut w = Window::new(store::new_id(), false);
    w.seed = Some(seed);
    open(s, w, None, false)
}
