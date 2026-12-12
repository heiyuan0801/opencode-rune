//! Native, threaded online image generation (`Route::ImageGen`).
//!
//! All state lives in `opencode_kernel::Slot<State>` (zero fields added to `App`), driven by
//! explicit state machines (`CatalogState`, `GenPhase`, `CachedImageState`, `HistoryOp`) and
//! backed by `POST /api/rpc/rune.weilai-chat/{listImageModels,generateImage,readImage,deleteImageHistory}`.

#![forbid(unsafe_code)]

mod actions;
mod chat;
mod composer;
mod controls;
mod recovery;
mod request;
pub mod source;
pub mod view;

pub(crate) use recovery::on_server_replaced;

use std::collections::HashMap;
use std::sync::Arc;

use opencode_kernel::{CommandEntry, Feature, KernelBuilder, Slot};
use rune::{Icon, TextEdit, Tx};
use session_view::images::PreparedImage;

use crate::{App, Route};

/// 16×16 stroke icon for the 「在线生图」 navigation entry (framed landscape + sun).
pub static ICON: Icon = Icon {
    name: "image-gen",
    view: 16.0,
    body: r#"<rect x="1.75" y="2.25" width="12.5" height="11.5" rx="2" stroke="currentColor" stroke-width="1.25" fill="none"/><circle cx="5.75" cy="6" r="1.15" fill="currentColor"/><path d="M2.5 11.75L6.1 8.45L8.65 10.75L10.7 8.95L13.5 11.75" stroke="currentColor" stroke-width="1.25" stroke-linecap="round" stroke-linejoin="round" fill="none"/>"#,
};

/// Upper bounds for decoded + encoded image bytes kept in `State::images`.
pub(super) const MAX_CACHED_IMAGES: usize = 24;
pub(super) const MAX_CACHED_BYTES: usize = 48 << 20;
pub(super) const MAX_IMAGE_FILE_BYTES: u64 = 64 << 20;

/// Disclosure state inside the model picker.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ModelPickerState {
    #[default]
    Expanded,
    Collapsed,
}

impl ModelPickerState {
    pub const fn is_expanded(self) -> bool {
        matches!(self, Self::Expanded)
    }

    pub const fn toggled(self) -> Self {
        match self {
            Self::Expanded => Self::Collapsed,
            Self::Collapsed => Self::Expanded,
        }
    }
}

/// Formats a Unix-millisecond timestamp into local `MM-DD HH:MM` (empty if missing/invalid).
pub fn format_time(ms: i64) -> String {
    if ms <= 0 {
        return String::new();
    }
    let t = rune::LocalTime::at(ms);
    format!("{:02}-{:02} {:02}:{:02}", t.month, t.day, t.hour, t.minute)
}

/// Formats a byte count into a compact human-readable size (`B` / `KB` / `MB`).
pub fn format_bytes(bytes: u64) -> String {
    if bytes == 0 {
        String::new()
    } else if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.0} KB", bytes as f64 / 1024.0)
    } else {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImageModel {
    pub protocol: String,
    pub binding: String,
    pub key: String,
    pub provider_id: String,
    pub group_name: String,
    pub model_id: String,
    pub name: String,
    pub dedicated: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GeneratedImage {
    pub imported: bool,
    pub thread: String,
    pub turn: String,
    pub parent: Option<String>,
    pub model_key: String,
    pub binding: String,
    pub quality: String,
    pub response: Option<String>,
    pub id: String,
    pub created_at: i64,
    pub prompt: String,
    pub revised_prompt: Option<String>,
    pub model_id: String,
    pub group_name: String,
    pub size: String,
    pub mime: String,
    pub file_path: String,
    pub bytes_size: u64,
}

impl ImageModel {
    pub fn gemini(&self) -> bool {
        self.protocol == "gemini"
    }
    pub fn title(&self) -> String {
        if self.group_name.is_empty() { self.name.clone() } else { format!("{} · {}", self.group_name, self.name) }
    }
}

impl GeneratedImage {
    pub fn format_tag(&self) -> &'static str {
        let m = self.mime.to_ascii_lowercase();
        if m.contains("gif") || self.file_path.ends_with(".gif") {
            "GIF"
        } else if m.contains("webp") || self.file_path.ends_with(".webp") {
            "WEBP"
        } else if m.contains("jpeg") || m.contains("jpg") || self.file_path.ends_with(".jpg") || self.file_path.ends_with(".jpeg")
        {
            "JPG"
        } else {
            "PNG"
        }
    }

    pub fn file_ext(&self) -> &'static str {
        match self.format_tag() {
            "GIF" => "gif",
            "WEBP" => "webp",
            "JPG" => "jpg",
            _ => "png",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SizePreset {
    #[default]
    Square,
    Landscape,
    Portrait,
    Auto,
}

impl SizePreset {
    pub const ALL: [Self; 4] = [Self::Square, Self::Landscape, Self::Portrait, Self::Auto];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Square => "1024x1024",
            Self::Landscape => "1536x1024",
            Self::Portrait => "1024x1536",
            Self::Auto => "auto",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Square => "1:1",
            Self::Landscape => "横图",
            Self::Portrait => "竖图",
            Self::Auto => "自动",
        }
    }

    pub fn from_wire(raw: &str) -> Self {
        match raw.trim() {
            "1536x1024" => Self::Landscape,
            "1024x1536" => Self::Portrait,
            "auto" => Self::Auto,
            _ => Self::Square,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum QualityPreset {
    #[default]
    Auto,
    Low,
    Medium,
    High,
}

impl QualityPreset {
    pub const ALL: [Self; 4] = [Self::Auto, Self::Low, Self::Medium, Self::High];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Auto => "自动",
            Self::Low => "草图",
            Self::Medium => "标准",
            Self::High => "高清",
        }
    }
}

/// Explicit state machine for fetching the image-model catalog & history list.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum CatalogState {
    #[default]
    Unloaded,
    Loading {
        server: String,
    },
    Ready {
        server: String,
        models: Vec<ImageModel>,
    },
    NeedsAuth {
        server: String,
        message: Option<String>,
    },
    Unavailable {
        server: String,
        message: Option<String>,
    },
}

impl CatalogState {
    pub fn models(&self) -> &[ImageModel] {
        match self {
            Self::Ready { models, .. } => models,
            _ => &[],
        }
    }

    pub fn is_loading(&self) -> bool {
        matches!(self, Self::Loading { .. })
    }

    pub fn server(&self) -> Option<&str> {
        match self {
            Self::Unloaded => None,
            Self::Loading { server }
            | Self::Ready { server, .. }
            | Self::NeedsAuth { server, .. }
            | Self::Unavailable { server, .. } => Some(server.as_str()),
        }
    }

    pub fn needs_refresh_on_open(&self, active_server: &str) -> bool {
        match self {
            Self::Unloaded | Self::NeedsAuth { .. } | Self::Unavailable { .. } => true,
            Self::Loading { server } | Self::Ready { server, .. } => server != active_server,
        }
    }
}

/// Explicit state machine for an in-flight image generation request.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum GenPhase {
    #[default]
    Idle,
    Generating {
        req_id: u64,
        turn: String,
        model_label: String,
        size_label: String,
        prompt_preview: String,
    },
    #[cfg(not(target_arch = "wasm32"))]
    Importing {
        req_id: u64,
        turn: String,
    },
    Stopping {
        req_id: u64,
        turn: String,
    },
    Failed(String),
}

impl GenPhase {
    pub fn is_generating(&self) -> bool {
        !matches!(self, Self::Idle | Self::Failed(_))
    }
}

/// Explicit per-image byte & decoded-pixel load state.
pub enum CachedImageState {
    Loading,
    Ready { bytes: Arc<[u8]>, preview: Box<PreparedImage>, mime: String, last_used: u64 },
    Failed(String),
}

/// Explicit state machine for history deletion / clearing.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum HistoryOp {
    #[default]
    Idle,
    Deleting(String),
    Clearing,
}

impl HistoryOp {
    pub fn is_busy(&self) -> bool {
        !matches!(self, Self::Idle)
    }
}

pub struct State {
    pub catalog: CatalogState,
    pub phase: GenPhase,
    pub history_op: HistoryOp,
    pub history: Vec<GeneratedImage>,
    pub storage_dir: Option<String>,
    pub selected_id: Option<String>,
    // Loading an older turn should not change which image the next edit uses.
    preferred_preview: Option<String>,
    pub selected_model: Option<String>,
    pub model_picker: ModelPickerState,
    pub model_query: TextEdit,
    pub model_group: Option<String>,
    pub prompt: TextEdit,
    pub size: SizePreset,
    pub count: u8,
    pub quality: QualityPreset,
    chat: chat::Chat,
    pub images: HashMap<String, CachedImageState>,
    pub next_req_id: u64,
    pub use_tick: u64,
    pub revision: u64,
}

impl Default for State {
    fn default() -> Self {
        Self {
            catalog: CatalogState::Unloaded,
            phase: GenPhase::Idle,
            history_op: HistoryOp::Idle,
            history: Vec::new(),
            storage_dir: None,
            selected_id: None,
            preferred_preview: None,
            selected_model: None,
            model_picker: ModelPickerState::Collapsed,
            model_query: TextEdit::new(""),
            model_group: None,
            prompt: TextEdit::new(""),
            size: SizePreset::Square,
            count: 1,
            quality: QualityPreset::Auto,
            chat: chat::Chat::default(),
            images: HashMap::new(),
            next_req_id: 1,
            use_tick: 1,
            revision: 0,
        }
    }
}

impl State {
    pub(super) fn bump(&mut self) {
        self.revision = self.revision.wrapping_add(1);
    }

    pub(super) fn next_tick(&mut self) -> u64 {
        self.use_tick = self.use_tick.wrapping_add(1);
        self.use_tick
    }

    pub fn active_model(&self) -> Option<&ImageModel> {
        let key = self.selected_model.as_deref()?;
        self.catalog.models().iter().find(|m| m.key == key && m.binding == self.chat.binding)
    }

    pub fn thread(&self) -> Option<&str> {
        self.selected_item().map(|it| it.thread.as_str())
    }

    pub fn selected_item(&self) -> Option<&GeneratedImage> {
        let id = self.selected_id.as_deref()?;
        self.history.iter().find(|item| item.id == id)
    }

    /// Best-effort local archive directory: prefers backend `storageDir`, falling back to the
    /// parent directory of the first history item that carries a local `filePath`.
    pub fn resolved_storage_dir(&self) -> Option<String> {
        if let Some(dir) = self.storage_dir.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            return Some(dir.to_owned());
        }
        self.history
            .iter()
            .filter_map(|item| {
                let p = item.file_path.trim();
                if p.is_empty() {
                    return None;
                }
                std::path::Path::new(p).parent().map(|parent| parent.to_string_lossy().into_owned()).filter(|s| !s.is_empty())
            })
            .next()
    }

    /// Effective byte size of a history item: prefers metadata `bytes_size`, falling back to
    /// in-memory loaded bytes when ready.
    pub fn item_bytes_size(&self, item: &GeneratedImage) -> u64 {
        if item.bytes_size > 0 {
            return item.bytes_size;
        }
        match self.images.get(&item.id) {
            Some(CachedImageState::Ready { bytes, .. }) => bytes.len() as u64,
            _ => 0,
        }
    }

    fn over_budget(&self) -> bool {
        let mut count = 0;
        let mut total = 0usize;
        for entry in self.images.values() {
            if let CachedImageState::Ready { bytes, preview, .. } = entry {
                count += 1;
                total = total.saturating_add(bytes.len()).saturating_add(preview.weight());
            }
        }
        count > MAX_CACHED_IMAGES || (count > 1 && total > MAX_CACHED_BYTES)
    }

    pub(super) fn evict_image_cache(&mut self) {
        let pinned = self
            .preferred_preview
            .as_deref()
            .filter(|id| matches!(self.images.get(*id), Some(CachedImageState::Ready { .. })))
            .or(self.selected_id.as_deref());
        while self.over_budget() {
            let victim = self
                .images
                .iter()
                .filter(|(k, _)| pinned != Some(k.as_str()))
                .filter_map(|(k, v)| match v {
                    CachedImageState::Ready { last_used, .. } => Some((k.clone(), *last_used)),
                    _ => None,
                })
                .min_by_key(|(_, tick)| *tick)
                .map(|(k, _)| k);
            let Some(k) = victim else { break };
            self.images.remove(&k);
        }
        if self.images.capacity() > self.images.len().saturating_mul(2).saturating_add(16) {
            self.images.shrink_to(self.images.len().max(16));
        }
    }
}

pub(crate) static IMAGE_GEN: Slot<State> = Slot::new();

pub(crate) fn retained_bytes(s: &App, seen: &mut std::collections::HashSet<usize>) -> usize {
    let st = s.kernel.slots.untracked(&IMAGE_GEN);
    let archive = st
        .history
        .iter()
        .map(|i| {
            [
                &i.id,
                &i.thread,
                &i.turn,
                &i.model_key,
                &i.binding,
                &i.quality,
                &i.model_id,
                &i.group_name,
                &i.size,
                &i.mime,
                &i.file_path,
                &i.prompt,
            ]
            .iter()
            .map(|v| v.capacity())
            .sum::<usize>()
                + i.revised_prompt.as_ref().map_or(0, String::capacity)
                + i.response.as_ref().map_or(0, String::capacity)
                + i.parent.as_ref().map_or(0, String::capacity)
        })
        .sum::<usize>();
    let images = st
        .images
        .iter()
        .map(|(key, entry)| {
            key.capacity() + match entry {
                CachedImageState::Ready { preview, mime, .. } => {
                    // Decoded pixels already belong to rune.image.caches.
                    preview.source_bytes(seen) + size_of::<PreparedImage>() + mime.capacity()
                }
                CachedImageState::Failed(message) => message.capacity(),
                CachedImageState::Loading => 0,
            }
        })
        .sum::<usize>();
    let models = st
        .catalog
        .models()
        .iter()
        .map(|m| {
            size_of::<ImageModel>()
                + m.name.capacity()
                + m.model_id.capacity()
                + m.key.capacity()
                + m.provider_id.capacity()
                + m.binding.capacity()
                + m.protocol.capacity()
                + m.group_name.capacity()
        })
        .sum::<usize>();
    st.history.capacity() * size_of::<GeneratedImage>()
        + archive
        + images
        + st.images.capacity() * size_of::<(String, CachedImageState)>()
        + st.preferred_preview.as_ref().map_or(0, String::capacity)
        + models
        + st.chat.retained_bytes()
        + st.prompt.text.capacity()
}

/// After async decodes, actual CPU pixel weights may differ from the header estimates.
pub(crate) fn trim_previews(s: &mut App) {
    if s.kernel.slots.try_untracked(&IMAGE_GEN).is_some_and(State::over_budget) {
        let st = s.kernel.slots.get_mut(&IMAGE_GEN);
        st.evict_image_cache();
        st.bump();
    }
}

pub(crate) fn slot_version(s: &App) -> u64 {
    s.kernel.slots.untracked(&IMAGE_GEN).revision
}

/// Navigates to `/image-gen` or back to the prior tab / Home when already there.
pub fn toggle(s: &mut App, tx: &mut Tx) {
    s.close_settings();
    if *s.route == Route::ImageGen {
        if let Some(uid) = s.gestures.home_return_tab.take()
            && s.tabs.iter().any(|tab| tab.uid() == uid && s.tab_visible(tab))
        {
            s.select_tab(&uid, tx);
            return;
        }
        s.go_home(tx);
        return;
    }
    if let Some(cur) = s.current_tab() {
        *s.gestures.home_return_tab = Some(cur);
    }
    *s.route = Route::ImageGen;
    source::ensure_loaded(s, tx);
    tx.instant();
}

/// Opens `/image-gen` directly (used by Home's utility nav).
pub fn open(s: &mut App, tx: &mut Tx) {
    s.close_settings();
    if let Some(cur) = s.current_tab() {
        *s.gestures.home_return_tab = Some(cur);
    }
    *s.route = Route::ImageGen;
    source::ensure_loaded(s, tx);
    tx.instant();
}

pub struct ImageGenFeature;

impl Feature<App> for ImageGenFeature {
    fn id(&self) -> &'static str {
        "feature.image_gen"
    }

    fn register(&self, builder: &mut KernelBuilder<App>) {
        builder.register_slot(&IMAGE_GEN);
        builder.schedule(crate::tick::stage::REACT_STATUS, "image_gen.scope", source::observe);
        builder.register_escape_layer(opencode_kernel::EscapeLayer::<App>::new(
            "escape.image_gen",
            crate::overlays::escape_band::PAGE_POPOVER,
            |s| *s.route == Route::ImageGen && s.kernel.slots.get(&IMAGE_GEN).chat.pane != chat::Pane::Thread,
            |s, _, tx| {
                tx.blur();
                chat::dispatch(s, chat::Event::Reset, tx);
            },
        ));
        builder.add_command(
            CommandEntry::<App>::new("image_gen.open", "在线生图", crate::commands::order::IMAGE_GEN, toggle).section("view"),
        );
    }
}
