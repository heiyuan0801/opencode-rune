//! Per-scope composer secret bar and attached secret chips (`packages/app/src/secrets/composer-secret-state.ts`,
//! `composer/composer.tsx`, `composer/editor/editor.tsx`, `opencode#68325`).

use opencode_i18n::t;
use opencode_kit::model::{AttachedSecret, parse_secret_command_name};
use opencode_kit::wire_error::{WireError, WireKind};
use opencode_ui::secret_bar::{self, BarState, ProjectOption};
use rune::{El, Tx, el};
use rustc_hash::FxHashMap;
use session_view::composer::attachments::{remove_button, secret_card};

use crate::palette::Pal;
use crate::{App, Route, Source};

const KEY_PREFIX: &str = "composer-secret";

#[derive(Default)]
struct ScopedEntry {
    draft: Option<BarState>,
    attached: Vec<AttachedSecret>,
}

/// Per-composer memory only. Two draft tabs can share a directory, and servers can
/// share directory names or session IDs. Never let them share attached credentials.
#[derive(Default)]
pub(crate) struct ComposerSecrets {
    entries: FxHashMap<String, ScopedEntry>,
}

pub(crate) static COMPOSER_SECRETS: opencode_kernel::Slot<ComposerSecrets> = opencode_kernel::Slot::new();

impl ComposerSecrets {
    fn discard_empty(&mut self, key: &str) {
        if self.entries.get(key).is_some_and(|e| e.draft.is_none() && e.attached.is_empty()) {
            self.entries.remove(key);
            if self.entries.capacity() > 32 && self.entries.len() < self.entries.capacity() / 4 {
                self.entries.shrink_to(16);
            }
        }
    }

    fn draft(&self, scope_key: &str) -> Option<&BarState> {
        self.entries.get(scope_key).and_then(|e| e.draft.as_ref())
    }

    fn draft_mut(&mut self, scope_key: &str) -> Option<&mut BarState> {
        self.entries.get_mut(scope_key).and_then(|e| e.draft.as_mut())
    }

    fn attached(&self, scope_key: &str) -> &[AttachedSecret] {
        self.entries.get(scope_key).map_or(&[], |e| e.attached.as_slice())
    }

    fn set_draft(&mut self, scope_key: String, bar: BarState) {
        let entry = self.entries.entry(scope_key).or_default();
        if let Some(mut old) = entry.draft.replace(bar) {
            old.clear_secret();
        }
    }

    fn close(&mut self, scope_key: &str) {
        if let Some(entry) = self.entries.get_mut(scope_key)
            && let Some(mut old) = entry.draft.take()
        {
            old.clear_secret();
        }
        self.discard_empty(scope_key);
    }

    fn attach(&mut self, scope_key: String, secret: AttachedSecret) {
        let entry = self.entries.entry(scope_key).or_default();
        entry.attached.retain(|item| item.name != secret.name);
        entry.attached.push(secret);
    }

    fn detach(&mut self, scope_key: &str, name: &str) {
        if let Some(entry) = self.entries.get_mut(scope_key) {
            entry.attached.retain(|item| item.name != name);
        }
        self.discard_empty(scope_key);
    }

    fn clear_attached(&mut self, scope_key: &str) {
        if let Some(entry) = self.entries.get_mut(scope_key) {
            entry.attached.clear();
        }
        self.discard_empty(scope_key);
    }

    fn restore(&mut self, scope_key: String, items: Vec<AttachedSecret>) {
        if items.is_empty() {
            return;
        }
        let entry = self.entries.entry(scope_key).or_default();
        entry.attached = items;
    }
}

pub(crate) fn session_scope(s: &App, id: &str) -> String {
    [crate::servers::runtime::active(s).as_str(), "\0session:", id].concat()
}

fn draft_scope(s: &App, id: &str, directory: &str) -> String {
    [crate::servers::runtime::active(s).as_str(), "\0draft:", id, "\0dir:", directory].concat()
}

/// Scope the upstream session/directory key to its Rune server and draft tab.
pub(crate) fn scope_key(s: &App) -> String {
    match &*s.route {
        Route::Session { id, .. } => session_scope(s, id),
        Route::Draft(id) => draft_scope(s, id, s.draft_dir()),
        _ => draft_scope(s, "", s.draft_dir()),
    }
}

fn current_project_id(s: &App) -> Option<String> {
    if let Route::Session { id, .. } = &*s.route
        && let Some(info) = s.session(id)
        && !info.project.is_empty()
    {
        return Some(info.project.as_str().to_owned());
    }
    let dir = s.composer_directory();
    if !dir.is_empty()
        && let Some(project) = s.project_at(&dir)
        && !project.id.is_empty()
    {
        return Some(project.id.clone());
    }
    None
}

fn current_projects(s: &App, draft_project_id: Option<&str>) -> Vec<ProjectOption> {
    let pid = draft_project_id
        .filter(|id| !id.is_empty())
        .map(str::to_owned)
        .or_else(|| current_project_id(s));
    pid.map(|id| vec![ProjectOption { id, label: t!("settings.secrets.scope.currentProject").to_owned() }])
        .unwrap_or_default()
}

#[cold]
#[inline(never)]
fn format_wire_error(err: &WireError) -> String {
    match &err.kind {
        WireKind::Status { message: Some(m), .. } if !m.is_empty() => m.clone(),
        _ => err.to_string(),
    }
}

fn restore_composer_focus(s: &mut App, tx: &mut Tx) {
    if s.has_composer() && crate::auto_focus_composer(tx) {
        s.composer.focused = true;
        tx.focus("prompt", false);
    }
}

/// Opens the inline secret bar in `Add` mode with optional initial name.
pub(crate) fn open_add(s: &mut App, initial_name: &str, tx: &mut Tx) {
    tx.instant();
    let key = scope_key(s);
    let project_id = current_project_id(s);
    let has_project = project_id.is_some();
    let bar = BarState::new_add(initial_name, project_id, has_project);
    let focus_key = bar.initial_focus_key(KEY_PREFIX);
    s.composer.focused = false;
    s.kernel.slots.get_mut(&COMPOSER_SECRETS).set_draft(key, bar);
    tx.focus_when_shown(focus_key, tx.focus_visible());
}

/// Opens the inline secret bar from `/secret <args>`, discarding any trailing tokens after the name.
pub(crate) fn open_from_command(s: &mut App, raw_args: &str, tx: &mut Tx) {
    let name = parse_secret_command_name(raw_args);
    open_add(s, &name, tx);
}

/// Opens the inline secret bar in `Rotate` mode for an attached secret chip.
pub(crate) fn open_rotate(s: &mut App, secret: AttachedSecret, tx: &mut Tx) {
    tx.instant();
    let key = scope_key(s);
    let bar = BarState::new_rotate(&secret.name, secret.scope, secret.project_id);
    let focus_key = bar.initial_focus_key(KEY_PREFIX);
    s.composer.focused = false;
    s.kernel.slots.get_mut(&COMPOSER_SECRETS).set_draft(key, bar);
    tx.focus_when_shown(focus_key, tx.focus_visible());
}

/// Fingerprint only the active scope's draft and chip references. An open bar
/// reserves the composer even before typing; never read the secret value.
pub(crate) fn hash_payload(s: &App, h: &mut std::hash::DefaultHasher) -> bool {
    use std::hash::Hash;
    let key = scope_key(s);
    let store = s.kernel.slots.untracked(&COMPOSER_SECRETS);
    let draft = store.draft(&key);
    let chips = store.attached(&key);
    draft.map(|bar| (&bar.name.text, bar.scope.as_str(), &bar.project_id)).hash(h);
    chips.len().hash(h);
    for chip in chips {
        (&chip.name, chip.scope.as_str(), &chip.project_id).hash(h);
    }
    draft.is_some() || !chips.is_empty()
}

pub(crate) fn has_open_draft(s: &App) -> bool {
    let key = scope_key(s);
    s.kernel.slots.get(&COMPOSER_SECRETS).draft(&key).is_some()
}

pub(crate) fn cancel(s: &mut App, tx: &mut Tx) {
    tx.instant();
    let key = scope_key(s);
    s.kernel.slots.get_mut(&COMPOSER_SECRETS).close(&key);
    restore_composer_focus(s, tx);
}

fn save(s: &mut App, tx: &mut Tx) {
    tx.instant();
    let key = scope_key(s);
    let draft_pid = s
        .kernel
        .slots
        .get(&COMPOSER_SECRETS)
        .draft(&key)
        .and_then(|b| b.project_id.clone());
    let projects = current_projects(s, draft_pid.as_deref());
    let validated = {
        let Some(bar) = s.kernel.slots.get_mut(&COMPOSER_SECRETS).draft_mut(&key) else {
            return;
        };
        if bar.busy {
            return;
        }
        match bar.validate(&projects) {
            Ok(v) => v,
            Err(_) => return,
        }
    };
    if !matches!(*s.source, Source::Live { .. }) {
        if let Some(bar) = s.kernel.slots.get_mut(&COMPOSER_SECRETS).draft_mut(&key) {
            bar.error = Some(t!("rune.composer.needServer.description").to_owned());
        }
        return;
    }
    if !s.can_write() {
        if let Some(bar) = s.kernel.slots.get_mut(&COMPOSER_SECRETS).draft_mut(&key) {
            bar.error = Some(t!("rune.jobs.readOnly").to_owned());
        }
        return;
    }
    if let Some(bar) = s.kernel.slots.get_mut(&COMPOSER_SECRETS).draft_mut(&key) {
        bar.busy = true;
    }
    let scope_for_reply = key.clone();
    s.job(move |srv| {
        let result = srv
            .set_secret(&validated.name, &validated.value, validated.scope, validated.project_id.as_deref())
            .map(|_| ())
            .map_err(|e| format_wire_error(&e));
        let attached = AttachedSecret {
            name: validated.name.clone(),
            scope: validated.scope,
            project_id: validated.project_id,
        };
        let rotate = validated.rotate;
        Box::new(move |s: &mut App, tx: &mut Tx| {
            tx.instant();
            match result {
                Ok(()) => {
                    let title = if rotate {
                        t!("settings.secrets.toast.rotated", name = attached.name.as_str())
                    } else {
                        t!("settings.secrets.toast.saved", name = attached.name.as_str())
                    };
                    crate::status_toast::succeed(s, title, "");
                    let store = s.kernel.slots.get_mut(&COMPOSER_SECRETS);
                    store.attach(scope_for_reply.clone(), attached);
                    store.close(&scope_for_reply);
                    restore_composer_focus(s, tx);
                }
                Err(msg) => {
                    if let Some(bar) = s.kernel.slots.get_mut(&COMPOSER_SECRETS).draft_mut(&scope_for_reply) {
                        bar.busy = false;
                        bar.error = Some(msg);
                    }
                }
            }
        }) as crate::jobs::Apply
    });
}

/// Captures attached secrets for the active composer scope (`composerSecrets.attached`).
pub(crate) fn capture(s: &App) -> Vec<AttachedSecret> {
    if !crate::session::meta::flags::env_secrets_for_composer(s) {
        return Vec::new();
    }
    draft_refs(s)
}

/// Recovery compares the in-memory references even when a reconnect temporarily
/// hides the chips. Actual submission must still use the capability-gated capture.
pub(crate) fn draft_refs(s: &App) -> Vec<AttachedSecret> {
    let key = scope_key(s);
    s.kernel.slots.get(&COMPOSER_SECRETS).attached(&key).to_vec()
}

/// Clears attached secrets for the active composer scope after sending.
pub(crate) fn clear_attached(s: &mut App) {
    let key = scope_key(s);
    s.kernel.slots.get_mut(&COMPOSER_SECRETS).clear_attached(&key);
}

/// A new session changes route before the original composer gets cleared.
pub(crate) fn clear_sent(s: &mut App, key: &str, sent: &[AttachedSecret]) -> bool {
    let state = s.kernel.slots.get(&COMPOSER_SECRETS);
    if state.draft(key).is_some() || state.attached(key) != sent { return false; }
    if !sent.is_empty() {
        s.kernel.slots.get_mut(&COMPOSER_SECRETS).clear_attached(key);
    }
    true
}

/// Restores attached secrets into the active composer scope (e.g. on failed send).
pub(crate) fn restore(s: &mut App, items: Vec<AttachedSecret>) {
    if items.is_empty() {
        return;
    }
    let key = scope_key(s);
    s.kernel.slots.get_mut(&COMPOSER_SECRETS).restore(key, items);
}

/// Restore only references, in the failed prompt's own in-memory scope
/// (`packages/app/src/secrets/composer-secret-state.ts`). A newer draft wins.
pub(crate) fn restore_inactive(s: &mut App, session: &str, items: Vec<AttachedSecret>) -> bool {
    let key = session_scope(s, session);
    let state = s.kernel.slots.get(&COMPOSER_SECRETS);
    if state.draft(&key).is_some() || !state.attached(&key).is_empty() { return false; }
    if !items.is_empty() {
        s.kernel.slots.get_mut(&COMPOSER_SECRETS).restore(key, items);
    }
    true
}

fn compatible(state: &ComposerSecrets, key: &str, items: &[AttachedSecret]) -> bool {
    let attached = state.attached(key);
    state.draft(key).is_none() && (attached.is_empty() || attached == items)
}

/// Check the actual slot, including hidden references while env_secrets is disabled.
pub(crate) fn can_edit(s: &App, items: &[AttachedSecret]) -> bool {
    compatible(s.kernel.slots.get(&COMPOSER_SECRETS), &scope_key(s), items)
        && (items.is_empty() || crate::session::meta::flags::env_secrets_for_composer(s))
}

/// A rollback may be for a parked tab. Move matching references to the demoted
/// draft's own scope before consuming its outbox row, without touching another tab.
pub(crate) fn rollback_start(s: &mut App, session: &str, draft: &str, directory: &str, items: Vec<AttachedSecret>) -> bool {
    let from = session_scope(s, session);
    let to = draft_scope(s, draft, directory);
    let state = s.kernel.slots.get(&COMPOSER_SECRETS);
    if !compatible(state, &from, &items) || !compatible(state, &to, &items) { return false; }
    if !items.is_empty() {
        let state = s.kernel.slots.get_mut(&COMPOSER_SECRETS);
        state.restore(to, items);
        state.entries.remove(&from);
    }
    true
}

fn bar_mut(s: &mut App) -> Option<&mut BarState> {
    let key = scope_key(s);
    s.kernel.slots.get_mut(&COMPOSER_SECRETS).draft_mut(&key)
}

/// Inline secret bar shown above composer attachments while a draft is open.
pub(crate) fn bar_view(s: &App, p: &Pal) -> Option<El> {
    if !crate::session::meta::flags::env_secrets_for_composer(s) {
        return None;
    }
    let key = scope_key(s);
    let bar = s.kernel.slots.get(&COMPOSER_SECRETS).draft(&key)?;
    let projects = current_projects(s, bar.project_id.as_deref());
    Some(
        el().key("composer-secret-bar")
            .w_full()
            .px(8.0)
            .pt(8.0)
            .child(secret_bar::view::<App>(s, p, KEY_PREFIX, bar, &projects, bar_mut, save, cancel)),
    )
}

/// Attached secret chips shown in the composer's attachment strip (`editor.tsx:957-983`).
pub(crate) fn chips(s: &App, p: &Pal) -> Vec<El> {
    if !crate::session::meta::flags::env_secrets_for_composer(s) {
        return Vec::new();
    }
    let key = scope_key(s);
    let list = s.kernel.slots.get(&COMPOSER_SECRETS).attached(&key);
    list.iter()
        .map(|sec| {
            let click_secret = sec.clone();
            let remove_name = sec.name.clone();
            let scope_for_remove = key.clone();
            let card = secret_card(p, &sec.name, sec.scope, true)
                .role("button")
                .label(sec.name.clone())
                .focusable(true)
                .help(t!("ui.secret.card.tooltip"))
                .help_above()
                .on_press(move |s: &mut App, tx: &mut Tx| open_rotate(s, click_secret.clone(), tx));
            let remove = remove_button(p, &sec.name, 160.0, move |s: &mut App| {
                s.kernel.slots.get_mut(&COMPOSER_SECRETS).detach(&scope_for_remove, &remove_name);
            });
            el().key(format!("secret-{}", sec.name))
                .self_start()
                .radius(6.0)
                .hover_group_focus()
                .hover_motion(session_view::style::INSTANT, session_view::style::INSTANT)
                .child(card)
                .child(remove)
        })
        .collect()
}
