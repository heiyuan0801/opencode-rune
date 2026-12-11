//! Local UI interaction actions for 「在线生图」: model picker filter/toggle, selection,
//! parameter setters, native file pick/save/reveal dialogs, clipboard PNG copy, lightbox open,
//! and prompt reuse.

use std::sync::Arc;

use opencode_kit::model::Attachment;
#[cfg(not(target_arch = "wasm32"))]
use rune::{ClipboardContent, ClipboardImage};
use rune::{FileDialogOptions, TextEdit, Tx};

use crate::App;

use super::{CachedImageState, GeneratedImage, IMAGE_GEN, QualityPreset, SizePreset, source};

pub fn select_image(s: &mut App, id: String, tx: &mut Tx) {
    {
        let st = s.kernel.slots.get_mut(&IMAGE_GEN);
        if st.selected_id.as_deref() == Some(id.as_str()) {
            return;
        }
        st.selected_id = Some(id.clone());
        st.bump();
    }
    source::ensure_image_loaded(s, &id, tx);
    tx.instant();
}

pub fn select_model(s: &mut App, key: String, tx: &mut Tx) {
    let st = s.kernel.slots.get_mut(&IMAGE_GEN);
    st.selected_model = Some(key);
    st.bump();
    tx.instant();
}

pub fn toggle_model_picker(s: &mut App, tx: &mut Tx) {
    let st = s.kernel.slots.get_mut(&IMAGE_GEN);
    st.model_picker = st.model_picker.toggled();
    st.bump();
    tx.instant();
}

pub fn select_model_group(s: &mut App, group: Option<String>, tx: &mut Tx) {
    let st = s.kernel.slots.get_mut(&IMAGE_GEN);
    st.model_group = group;
    st.bump();
    tx.instant();
}

pub fn reset_model_filter(s: &mut App, tx: &mut Tx) {
    let st = s.kernel.slots.get_mut(&IMAGE_GEN);
    st.model_query.replace_text("");
    st.model_group = None;
    st.bump();
    tx.instant();
}

pub fn set_size(s: &mut App, size: SizePreset, tx: &mut Tx) {
    let st = s.kernel.slots.get_mut(&IMAGE_GEN);
    st.size = size;
    st.bump();
    tx.instant();
}

pub fn set_count(s: &mut App, count: u8, tx: &mut Tx) {
    let st = s.kernel.slots.get_mut(&IMAGE_GEN);
    st.count = count;
    st.bump();
    tx.instant();
}

pub fn set_quality(s: &mut App, quality: QualityPreset, tx: &mut Tx) {
    let st = s.kernel.slots.get_mut(&IMAGE_GEN);
    st.quality = quality;
    st.bump();
    tx.instant();
}

pub fn apply_preset_prompt(s: &mut App, text: &str, tx: &mut Tx) {
    let st = s.kernel.slots.get_mut(&IMAGE_GEN);
    st.prompt = TextEdit::new(text);
    st.prompt.focused = true;
    st.bump();
    tx.instant();
}

#[cfg(not(target_arch = "wasm32"))]
pub fn clear_reference_image(s: &mut App, tx: &mut Tx) {
    let st = s.kernel.slots.get_mut(&IMAGE_GEN);
    st.reference_path = None;
    st.bump();
    tx.instant();
}

#[cfg(not(target_arch = "wasm32"))]
pub fn pick_reference_image(s: &mut App, tx: &mut Tx) {
    let _ = s;
    let options = FileDialogOptions {
        title: "选择参考图".to_owned(),
        ..Default::default()
    }
    .filter("图片", &["png", "jpg", "jpeg", "webp"]);
    tx.open_file(options, move |s: &mut App, picked, tx: &mut Tx| {
        if let Ok(Some(path)) = picked {
            let st = s.kernel.slots.get_mut(&IMAGE_GEN);
            st.reference_path = Some(path.to_string_lossy().into_owned());
            st.bump();
            tx.instant();
        }
    });
}

/// Platform-native label for revealing a saved or archived file in the OS file manager.
pub const fn reveal_label() -> &'static str {
    #[cfg(target_os = "macos")]
    {
        "在访达中显示"
    }
    #[cfg(target_os = "windows")]
    {
        "在资源管理器中显示"
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        "打开所在位置"
    }
}

/// Reveals an archived generated image file in Finder / Explorer.
#[cfg(not(target_arch = "wasm32"))]
pub fn reveal_local_file(s: &mut App, abs_path: String, tx: &mut Tx) {
    if abs_path.trim().is_empty() {
        return;
    }
    crate::open_in::reveal_abs(s, abs_path);
    tx.instant();
}

/// Opens the local auto-archive directory in Finder / Explorer.
#[cfg(not(target_arch = "wasm32"))]
pub fn open_storage_dir(s: &mut App, tx: &mut Tx) {
    let dir = s.kernel.slots.untracked(&IMAGE_GEN).resolved_storage_dir();
    if let Some(dir) = dir {
        let p = std::path::Path::new(&dir);
        if !p.exists() && let Err(e) = std::fs::create_dir_all(p) {
            crate::status_toast::fail(s, "无法打开本地目录", e.to_string());
            tx.instant();
            return;
        }
        crate::open_in::reveal_abs(s, dir);
        tx.instant();
    } else {
        crate::status_toast::fail(s, "未找到本地目录", "尚未检测到本地生图归档目录");
        tx.instant();
    }
}

/// Opens the native full-screen zoomable lightbox viewer for the loaded image.
pub fn open_lightbox(s: &mut App, id: &str, tx: &mut Tx) {
    let att = {
        let st = s.kernel.slots.untracked(&IMAGE_GEN);
        let Some(item) = st.history.iter().find(|it| it.id == id) else { return };
        let Some(CachedImageState::Ready { bytes, mime, .. }) = st.images.get(id) else { return };
        Attachment {
            mime: mime.clone(),
            name: default_save_name(item),
            bytes: bytes.clone(),
            media: None,
        }
    };
    let key = format!("image-gen:{id}");
    let _ = session_view::images::view_image::<App>(s, &key, &[att], 0, tx);
}

fn sanitize_filename_part(raw: &str, max_chars: usize) -> String {
    let mut out = String::new();
    let mut prev_dash = false;
    for ch in raw.trim().chars() {
        let safe = !ch.is_control()
            && !matches!(ch, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|')
            && !ch.is_whitespace();
        if safe {
            out.push(ch);
            prev_dash = false;
        } else if !prev_dash && !out.is_empty() {
            out.push('-');
            prev_dash = true;
        }
        if out.chars().count() >= max_chars {
            break;
        }
    }
    out.trim_matches('-').to_owned()
}

fn default_save_name(item: &GeneratedImage) -> String {
    let model = sanitize_filename_part(&item.model_id, 28);
    let suffix = sanitize_filename_part(&item.id, 16);
    let ext = item.file_ext();
    match (model.is_empty(), suffix.is_empty()) {
        (false, false) => format!("weilai-{model}-{suffix}.{ext}"),
        (false, true) => format!("weilai-{model}.{ext}"),
        (true, false) => format!("weilai-{suffix}.{ext}"),
        (true, true) => format!("weilai-image.{ext}"),
    }
}

fn resolve_save_bytes(s: &App, item: &GeneratedImage) -> Option<Arc<[u8]>> {
    let st = s.kernel.slots.untracked(&IMAGE_GEN);
    if let Some(CachedImageState::Ready { bytes, .. }) = st.images.get(&item.id)
        && !bytes.is_empty()
    {
        return Some(bytes.clone());
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let p = item.file_path.trim();
        if !p.is_empty()
            && let Ok(meta) = std::fs::metadata(p)
            && meta.is_file()
            && meta.len() > 0
            && meta.len() <= super::MAX_LOCAL_IMAGE_BYTES
            && let Ok(raw) = std::fs::read(p)
            && !raw.is_empty()
        {
            return Some(Arc::from(raw));
        }
    }
    None
}

/// Saves the currently selected generated image via native OS save dialog, falling back to the
/// local archive file when evicted from the in-memory cache and showing a Reveal toast on success.
pub fn save_selected_image(s: &mut App, tx: &mut Tx) {
    let Some(item) = s.kernel.slots.untracked(&IMAGE_GEN).selected_item().cloned() else { return };
    let Some(bytes) = resolve_save_bytes(s, &item) else {
        source::ensure_image_loaded(s, &item.id, tx);
        let entry = crate::status_toast::Entry::new(
            "正在获取图片数据",
            Some("图片加载完成后请再次点击「保存到本地」".to_owned()),
            false,
        );
        crate::status_toast::show(s, entry, Some(crate::status_toast::DURATION));
        tx.instant();
        return;
    };
    let ext = item.file_ext().to_owned();
    let options = FileDialogOptions {
        title: "保存图片到本地".to_owned(),
        directory: crate::dirs::downloads(),
        file_name: Some(default_save_name(&item)),
        filters: vec![(format!("{} 图片", item.format_tag()), vec![ext])],
        ..Default::default()
    };
    tx.save_file(options, move |s: &mut App, answer, tx: &mut Tx| {
        #[cfg(not(target_arch = "wasm32"))]
        if let Ok(Some(path)) = answer {
            match std::fs::write(&path, &bytes) {
                Ok(()) => {
                    let shown = opencode_kit::path::tilde(&path.to_string_lossy(), &s.home);
                    let reveal = crate::status_toast::ToastAction::Reveal(
                        reveal_label().to_owned(),
                        path,
                    );
                    let entry = crate::status_toast::Entry {
                        icon: Some(&rune_theme_opencode::icons::CIRCLE_CHECK),
                        action: Some(reveal),
                        ..crate::status_toast::Entry::new("图片已保存到本地", Some(shown), false)
                    };
                    crate::status_toast::show(s, entry, Some(crate::status_toast::DURATION));
                }
                Err(e) => crate::status_toast::fail(s, "保存图片失败", e.to_string()),
            }
            tx.instant();
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = (s, answer, tx, bytes);
        }
    });
}

/// Let Rune copy the decoded preview on the web, where the desktop image codecs are absent.
#[cfg(target_arch = "wasm32")]
pub fn copy_selected_image(s: &mut App, tx: &mut Tx) {
    let st = s.kernel.slots.untracked(&IMAGE_GEN);
    let Some(item) = st.selected_item() else { return };
    let Some(CachedImageState::Ready { image, .. }) = st.images.get(&item.id) else { return };
    tx.copy_image_then(image, |s: &mut App, result, tx| {
        match result {
            Ok(()) => crate::status_toast::succeed(s, "已复制到剪贴板", ""),
            Err(err) => crate::status_toast::fail(s, "复制图片失败", err.to_string()),
        }
        tx.instant();
    });
}

/// Copies the currently selected image to the OS clipboard as PNG.
#[cfg(not(target_arch = "wasm32"))]
pub fn copy_selected_image(s: &mut App, tx: &mut Tx) {
    let bytes = {
        let st = s.kernel.slots.untracked(&IMAGE_GEN);
        let Some(item) = st.selected_item() else { return };
        let Some(CachedImageState::Ready { bytes, .. }) = st.images.get(&item.id) else { return };
        bytes.clone()
    };
    let png = if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some(bytes.to_vec())
    } else {
        decode_to_png(&bytes)
    };
    let Some(img) = png.and_then(ClipboardImage::from_png) else {
        crate::status_toast::fail(s, "复制图片失败", "当前图片格式无法转换为 PNG 剪贴板数据");
        tx.instant();
        return;
    };
    tx.copy_rich(ClipboardContent::new("").with_image(img));
    crate::status_toast::succeed(s, "已复制到剪贴板", "");
    tx.instant();
}

#[cfg(not(target_arch = "wasm32"))]
fn decode_to_png(bytes: &[u8]) -> Option<Vec<u8>> {
    let mut reader = image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(8192);
    limits.max_image_height = Some(8192);
    limits.max_alloc = Some(256 * 1024 * 1024);
    reader.limits(limits);
    let img = reader.decode().ok()?;
    let mut out = std::io::Cursor::new(Vec::new());
    img.write_to(&mut out, image::ImageFormat::Png).ok()?;
    Some(out.into_inner())
}

/// Copies a history item's prompt, size, and model back into the left control rail.
pub fn reuse_selected_prompt(s: &mut App, tx: &mut Tx) {
    let copied = {
        let st = s.kernel.slots.get_mut(&IMAGE_GEN);
        let Some(item) = st.selected_item().cloned() else { return };
        st.prompt = TextEdit::new(&item.prompt);
        st.prompt.focused = true;
        st.size = SizePreset::from_wire(&item.size);
        if let Some(m) = st.catalog.models().iter().find(|m| {
            m.model_id == item.model_id && (item.group_name.is_empty() || m.group_name == item.group_name)
        }) {
            st.selected_model = Some(m.key.clone());
        }
        st.bump();
        true
    };
    if copied {
        crate::status_toast::succeed(s, "已回填提示词与参数", "");
        tx.instant();
    }
}
