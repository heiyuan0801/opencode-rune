//! Local UI interaction actions for 「在线生图」: selection, parameter setters, native file
//! pick/save dialogs, clipboard PNG copy, lightbox open, and prompt reuse.

use opencode_kit::model::Attachment;
use rune::{ClipboardContent, ClipboardImage, FileDialogOptions, TextEdit, Tx};

use crate::App;

use super::{CachedImageState, IMAGE_GEN, QualityPreset, SizePreset, source};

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

/// Opens the native full-screen zoomable lightbox viewer for the loaded image.
pub fn open_lightbox(s: &mut App, id: &str, tx: &mut Tx) {
    let att = {
        let st = s.kernel.slots.untracked(&IMAGE_GEN);
        let Some(item) = st.history.iter().find(|it| it.id == id) else { return };
        let Some(CachedImageState::Ready { bytes, mime, .. }) = st.images.get(id) else { return };
        Attachment {
            mime: mime.clone(),
            name: format!("weilai-{}.{}", item.id, item.file_ext()),
            bytes: bytes.clone(),
            media: None,
        }
    };
    let key = format!("image-gen:{id}");
    let _ = session_view::images::view_image::<App>(s, &key, &[att], 0, tx);
}

/// Saves the currently selected generated image via native OS save dialog.
pub fn save_selected_image(s: &mut App, tx: &mut Tx) {
    let payload = {
        let st = s.kernel.slots.untracked(&IMAGE_GEN);
        let Some(item) = st.selected_item() else { return };
        let Some(CachedImageState::Ready { bytes, .. }) = st.images.get(&item.id) else { return };
        (format!("weilai-{}.{}", item.id, item.file_ext()), bytes.clone())
    };
    let (file_name, bytes) = payload;
    let options = FileDialogOptions {
        title: "保存图片".to_owned(),
        file_name: Some(file_name),
        ..Default::default()
    };
    tx.save_file(options, move |s: &mut App, answer, tx: &mut Tx| {
        #[cfg(not(target_arch = "wasm32"))]
        if let Ok(Some(path)) = answer {
            match std::fs::write(&path, &bytes) {
                Ok(()) => crate::status_toast::succeed(s, "图片已保存", path.display().to_string()),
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

/// Copies the currently selected image to the OS clipboard as PNG.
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
