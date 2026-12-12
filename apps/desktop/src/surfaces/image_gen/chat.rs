//! Local, per-thread composer. References are explicit. A changed model or
//! credential never silently receives an image from an earlier conversation.
use std::collections::HashMap;

use rune::{TextEdit, Tx};

use super::{
    GenPhase, GeneratedImage, IMAGE_GEN, ImageModel, ModelPickerState, QualityPreset, SizePreset, State, request, source,
};
use crate::App;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) enum Reference {
    #[default]
    None,
    #[cfg(not(target_arch = "wasm32"))]
    Local(String),
    Archive(String),
}

impl Reference {
    pub fn archive(&self) -> Option<&str> {
        if let Self::Archive(id) = self { Some(id) } else { None }
    }

    pub fn label(&self, st: &State) -> Option<String> {
        match self {
            Self::None => None,
            #[cfg(not(target_arch = "wasm32"))]
            Self::Local(path) => Some(std::path::Path::new(path).file_name()?.to_string_lossy().into_owned()),
            Self::Archive(id) => {
                let Some(item) = st.history.iter().find(|i| i.id == *id) else {
                    return Some("原图已移除，请重新选择".into());
                };
                Some(if item.model_id.is_empty() {
                    "已选参考图".into()
                } else {
                    format!("沿用此图 · {}", item.prompt.chars().take(26).collect::<String>())
                })
            }
        }
    }

    pub fn is_local(&self) -> bool {
        #[cfg(not(target_arch = "wasm32"))]
        if matches!(self, Self::Local(_)) {
            return true;
        }
        false
    }

    fn extra_bytes(&self) -> usize {
        match self {
            Self::None => 0,
            #[cfg(not(target_arch = "wasm32"))]
            Self::Local(path) => path.capacity(),
            Self::Archive(id) => id.capacity(),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) enum Pane {
    #[default]
    Thread,
    Models,
    Options,
    History,
    Delete(String),
    Clear,
    Retry,
    Transfer {
        image: String,
        model: String,
        binding: String,
    },
}

pub(super) enum Event {
    View(Pane),
    Confirm,
    Reset,
}

enum Effect {
    Top,
    Latest,
    Delete(String),
    Clear,
    Send,
    Retry,
    Changed,
}

pub(super) struct Pending {
    pub turn: String,
    pub reference: Reference,
}

impl Pending {
    fn bytes(&self) -> usize {
        self.turn.capacity() + self.reference.extra_bytes()
    }
}

struct Draft {
    unconfirmed: Option<Pending>,
    text: String,
    reference: Reference,
    model: Option<String>,
    binding: String,
    size: SizePreset,
    count: u8,
    quality: QualityPreset,
}

impl Draft {
    fn bytes(&self) -> usize {
        self.unconfirmed.as_ref().map_or(0, Pending::bytes)
            + self.text.capacity()
            + self.reference.extra_bytes()
            + self.model.as_ref().map_or(0, String::capacity)
            + self.binding.capacity()
    }
}

pub(super) struct Attempt {
    pub prompt: String,
    pub model: String,
    pub attached: bool,
}

#[derive(Default)]
pub(super) struct Chat {
    pub can_import: bool,
    pub attempt: Option<Attempt>,
    pub pane: Pane,
    pub reference: Reference,
    pub binding: String,
    pub catalog_epoch: u64,
    pub notice: Option<String>,
    pub archive_total: usize,
    pub archive_version: Option<String>,
    pub history_limit: usize,
    pub unconfirmed: Option<Pending>,
    scratch: String,
    drafts: HashMap<String, Draft>,
}

impl Chat {
    pub fn saved_drafts(&self, history: &[GeneratedImage]) -> Vec<(String, String)> {
        let mut rows: Vec<_> = self
            .drafts
            .iter()
            .filter(|(id, _)| !history.iter().any(|i| &i.thread == *id))
            .map(|(id, d)| {
                let text = d.text.trim().chars().take(88).collect::<String>();
                (id.clone(), if text.is_empty() { "已选参考图".into() } else { text })
            })
            .collect();
        rows.sort_by(|a, b| b.0.cmp(&a.0));
        rows
    }

    pub fn has_draft(&self, thread: &str) -> bool {
        self.drafts.contains_key(thread)
    }

    pub fn retained_bytes(&self) -> usize {
        self.reference.extra_bytes()
            + self.binding.capacity()
            + self.scratch.capacity()
            + self.unconfirmed.as_ref().map_or(0, Pending::bytes)
            + self.attempt.as_ref().map_or(0, |a| a.prompt.capacity() + a.model.capacity())
            + self.drafts.capacity() * size_of::<(String, Draft)>()
            + self.drafts.iter().map(|(id, d)| id.capacity() + d.bytes()).sum::<usize>()
    }
}

fn step(st: &mut State, ev: Event) -> Effect {
    match ev {
        Event::View(next) => {
            st.chat.pane = if st.chat.pane == next { Pane::Thread } else { next };
            if st.chat.pane == Pane::Models {
                st.model_picker = ModelPickerState::Expanded;
            }
        }
        Event::Reset => st.chat.pane = Pane::Thread,
        Event::Confirm => match std::mem::take(&mut st.chat.pane) {
            Pane::Delete(id) => return Effect::Delete(id),
            Pane::Clear => return Effect::Clear,
            Pane::Retry => return Effect::Retry,
            Pane::Transfer { image, model, binding } => {
                return if st.chat.reference.archive() == Some(&image)
                    && st.active_model().is_some_and(|m| m.key == model && m.binding == binding)
                {
                    Effect::Send
                } else {
                    Effect::Changed
                };
            }
            _ => {}
        },
    }
    if st.chat.pane == Pane::Thread { Effect::Latest } else { Effect::Top }
}

pub(super) fn dispatch(s: &mut App, ev: Event, tx: &mut Tx) {
    let st = s.kernel.slots.get_mut(&IMAGE_GEN);
    if st.phase.is_generating() || st.history_op.is_busy() {
        return;
    }
    let effect = step(st, ev);
    st.bump();
    match effect {
        Effect::Top => tx.scroll_to("image-gen-stage-scroll", 0.0, 0.0),
        Effect::Latest => tx.scroll_to_bottom_instant("image-gen-stage-scroll"),
        Effect::Send => request::send(s, request::Permission::Transfer, tx),
        Effect::Retry => request::send(s, request::Permission::Retry, tx),
        Effect::Delete(id) => source::delete_history_item(s, id, tx),
        Effect::Clear => source::clear_history(s, tx),
        Effect::Changed => crate::status_toast::fail(s, "图像或模型已更改", "请重新确认"),
    }
    tx.instant();
}

pub(super) fn choose_model(st: &mut State, model: &ImageModel) {
    st.selected_model = Some(model.key.clone());
    st.chat.binding.clone_from(&model.binding);
    if model.gemini() {
        st.count = 1;
        st.quality = QualityPreset::Auto;
    }
}

fn use_item(st: &mut State, item: &GeneratedImage) {
    if item.imported {
        return;
    }
    if !item.model_key.is_empty() {
        st.selected_model = Some(item.model_key.clone());
        st.chat.binding.clone_from(&item.binding);
    }
    st.size = SizePreset::from_wire(&item.size);
    st.count = 1;
    st.quality = match item.quality.as_str() {
        "low" => QualityPreset::Low,
        "medium" => QualityPreset::Medium,
        "high" => QualityPreset::High,
        _ => QualityPreset::Auto,
    };
}

pub(super) fn open_thread(s: &mut App, id: Option<&str>, tx: &mut Tx) {
    let st = s.kernel.slots.get_mut(&IMAGE_GEN);
    if st.phase.is_generating() || st.history_op.is_busy() {
        return;
    }
    let item = id.and_then(|id| st.history.iter().find(|i| i.id == id)).cloned();
    if id.is_some_and(|key| !st.chat.has_draft(key)) && item.is_none() {
        return;
    }
    // Unsent conversations have no archive ID. Give each one a local identity
    // so a new canvas, a failed request and a parked draft never share a slot.
    let previous = st.thread().unwrap_or(&st.chat.scratch).to_owned();
    let next = item
        .as_ref()
        .map(|it| it.thread.clone())
        .or_else(|| id.map(str::to_owned))
        .unwrap_or_else(opencode_kit::client::message_id);
    if previous != next {
        if !st.prompt.text.is_empty() || st.chat.reference.is_local() || st.chat.unconfirmed.is_some() {
            let reclaimed = st.chat.drafts.get(&next).map_or(0, Draft::bytes);
            if (st.chat.drafts.len() >= 64 && reclaimed == 0)
                || st.chat.retained_bytes().saturating_sub(reclaimed) + st.prompt.text.len() > 2 << 20
            {
                crate::status_toast::fail(s, "未发送的草稿较多", "请先整理当前草稿，内容已保留");
                return;
            }
            st.chat.drafts.insert(
                previous,
                Draft {
                    unconfirmed: st.chat.unconfirmed.take(),
                    text: st.prompt.text.clone(),
                    reference: st.chat.reference.clone(),
                    model: st.selected_model.clone(),
                    binding: st.chat.binding.clone(),
                    size: st.size,
                    count: st.count,
                    quality: st.quality,
                },
            );
        }
        st.chat.scratch = if item.is_none() { next.clone() } else { opencode_kit::client::message_id() };
        st.prompt = TextEdit::new("");
        st.chat.notice = None;
        st.chat.attempt = None;
        st.chat.reference = Reference::None;
        st.phase = GenPhase::Idle;
        if let Some(draft) = st.chat.drafts.remove(&next) {
            st.chat.unconfirmed = draft.unconfirmed;
            if st.chat.unconfirmed.is_some() {
                st.phase = GenPhase::Failed("这一轮的结果还未确认，请先刷新历史。".into());
            }
            st.prompt = TextEdit::new(&draft.text);
            st.chat.reference = draft.reference;
            st.selected_model = draft.model;
            st.chat.binding = draft.binding;
            st.size = draft.size;
            st.quality = draft.quality;
            st.count = draft.count;
        } else if let Some(item) = &item {
            use_item(st, item);
            if item.format_tag() != "GIF" {
                st.chat.reference = Reference::Archive(item.id.clone());
            }
        }
    }
    st.preferred_preview = None;
    st.selected_id = st
        .chat
        .reference
        .archive()
        .and_then(|id| st.history.iter().find(|i| i.id == id && i.thread == next))
        .map(|i| i.id.clone())
        .or_else(|| item.map(|it| it.id));
    st.chat.pane = Pane::Thread;
    let mut ids: Vec<_> = st.history.iter().filter(|i| i.thread == next).take(4).map(|i| i.id.clone()).collect();
    if let Some(selected) = &st.selected_id
        && !ids.contains(selected)
    {
        ids.push(selected.clone());
    }
    st.bump();
    for id in ids {
        source::ensure_image_loaded(s, &id, tx);
    }
    tx.scroll_to_bottom_instant("image-gen-stage-scroll");
    tx.instant();
}

pub(super) fn continue_from(s: &mut App, id: &str, tx: &mut Tx) {
    let st = s.kernel.slots.get_mut(&IMAGE_GEN);
    if st.phase.is_generating() {
        return;
    }
    let Some(item) = st.history.iter().find(|i| i.id == id && st.thread() == Some(&i.thread)) else { return };
    if item.format_tag() == "GIF" {
        crate::status_toast::fail(s, "暂不支持用 GIF 改图", "请选择 PNG、JPEG 或 WebP");
        return;
    }
    st.chat.reference = Reference::Archive(id.to_owned());
    st.preferred_preview = None;
    st.selected_id = Some(id.to_owned());
    st.chat.pane = Pane::Thread;
    st.prompt.focused = true;
    st.phase = GenPhase::Idle;
    st.bump();
    source::ensure_image_loaded(s, id, tx);
    tx.focus("input", false);
    tx.instant();
}

pub(super) fn reuse(s: &mut App, id: &str, tx: &mut Tx) {
    let st = s.kernel.slots.get_mut(&IMAGE_GEN);
    let Some(item) = st.history.iter().find(|i| i.id == id).cloned() else { return };
    if st.phase.is_generating() {
        return;
    }
    if !st.prompt.text.trim().is_empty() && st.prompt.text != item.prompt {
        crate::status_toast::say(s, "已保留当前草稿", "请先处理输入框中的内容，再复用提示词");
        return;
    }
    use_item(st, &item);
    st.prompt = TextEdit::new(&item.prompt);
    st.prompt.focused = true;
    st.chat.reference = item.parent.map(Reference::Archive).unwrap_or_default();
    st.phase = GenPhase::Idle;
    st.bump();
    tx.focus("input", false);
    tx.instant();
}
