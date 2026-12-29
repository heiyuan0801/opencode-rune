//! A person-requested viewport capture. Uses the browser RPC capture policy, parameters
//! and process-wide decode budget. No evaluation in the document, no temporary files,
//! and no automatic upload. The raw frames live only in the current window.
use std::sync::Arc;

use base64::Engine as _;
use image::GenericImageView;
use image::codecs::jpeg::JpegEncoder;
use rune::{Tracked, Tx};
use serde_json::Value;
use session_view::images::PreparedImage;

use super::super::rpc::{ImgDecodeGuard, MAX_RAW_SCREENSHOT_B64, screenshot_params};
use super::{LIVE, Session, dialog};
use crate::App;

const MAX_FRAME: usize = 5 * 1024 * 1024;
const MAX_PIXELS: u64 = 16_000_000;
const TIMEOUT: f64 = 12.0;
type Bytes = Arc<[u8]>;
type Rect = [u32; 4];

pub(super) struct Shot {
    pub frame: Bytes,
    pub preview: PreparedImage,
    pub size: [u32; 2],
    pub page: String,
}

impl Shot {
    pub fn bytes(&self) -> usize {
        self.frame.len() + self.preview.weight() + self.page.capacity()
    }
}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Intent {
    Before,
    After,
    Mark,
}

pub(super) struct Request {
    id: u64,
    tab: u64,
    url: String,
    document: u64,
    intent: Intent,
    due: f64,
}

#[derive(Default)]
pub(super) enum Job {
    #[default]
    Idle,
    Waiting(Request),
    Processing(Request),
}

enum Event {
    Sent(Request),
    Reply,
    Complete,
    Cancel,
}

impl Job {
    pub fn idle(&self) -> bool {
        matches!(self, Self::Idle)
    }

    pub fn pending_request(&self) -> Option<u64> {
        if let Self::Waiting(r) = self { Some(r.id) } else { None }
    }

    fn step(&mut self, event: Event) -> Option<Request> {
        *self = match (std::mem::take(self), event) {
            (Self::Idle, Event::Sent(r)) => Self::Waiting(r),
            (Self::Waiting(r), Event::Reply) => Self::Processing(r),
            (Self::Processing(r), Event::Complete | Event::Cancel) | (Self::Waiting(r), Event::Cancel) => return Some(r),
            (s, _) => s,
        };
        None
    }
}

fn current(s: &App, req: &Request) -> bool {
    let browser = Tracked::untracked(&s.workspace_panes.browser);
    browser
        .host
        .tab(req.tab)
        .is_some_and(|t| t.url == req.url && t.prompts.document == req.document && !t.loading && t.load_error.is_none())
        && super::active(s, req.tab)
}

pub(super) fn begin(app: &mut App, tab: u64, intent: Intent, tx: &mut Tx) {
    if !super::active(app, tab) || !dialog::idle(app) {
        return;
    }
    let Some(s) = app.kernel.slots.untracked(&LIVE) else { return };
    if !s.job.idle() || (intent == Intent::After && s.before.is_none()) {
        return;
    }
    let browser = &app.workspace_panes.browser;
    let Some(t) = browser.host.tab(tab) else { return };
    if t.loading || t.load_error.is_some() || t.prompts.waiting_on_user() || t.inspecting || browser.overlay.active_for(tab) {
        crate::status_toast::say(app, "请等待页面就绪", "页面加载、检查或标注期间暂时无法截图");
        return;
    }
    let (url, document) = (t.url.clone(), t.prompts.document);
    let params = screenshot_params("jpeg", Some(92), None, false);
    let result = app.workspace_panes.browser.host.send_typed_cdp(tab, "Page.captureScreenshot", params, None);
    let Ok(id) = result else {
        crate::status_toast::fail(app, "无法截取预览", "请确认浏览器引擎连接正常后重试");
        return;
    };
    let due = tx.clock() + TIMEOUT;
    if let Some(s) = app.kernel.slots.get_mut(&LIVE) {
        let _ = s.job.step(Event::Sent(Request { id, tab, url, document, intent, due }));
    }
    tx.wake_at(due);
    tx.instant();
}

fn fail(app: &mut App, reason: &'static str) {
    if let Some(s) = app.kernel.slots.get_mut(&LIVE) {
        let id = s.job.pending_request();
        let _ = s.job.step(Event::Cancel);
        if let Some(id) = id {
            app.workspace_panes.browser.host.cancel_cdp(id);
        }
    }
    crate::status_toast::fail(app, "无法截取预览", reason);
}

pub(super) fn poll(app: &mut App, tx: &mut Tx) -> bool {
    let Some(s) = app.kernel.slots.untracked(&LIVE) else { return false };
    let req = match &s.job {
        Job::Idle => return false,
        Job::Waiting(r) | Job::Processing(r) => r,
    };
    if tx.clock() >= req.due {
        fail(app, "浏览器响应超时，请稍后重试");
        return true;
    }
    if !current(app, req) {
        fail(app, "页面或会话已变化，请在当前页面重新截图");
        return true;
    }
    let Some(id) = s.job.pending_request() else { return false };
    if !Tracked::untracked(&app.workspace_panes.browser).host.has_ready_cdp_responses() {
        return false;
    }
    let tab = req.tab;
    let prev = Tracked::version(&app.workspace_panes.browser);
    let response = app.workspace_panes.browser.host.take_cdp_response(id);
    super::super::poll_fast::absorb_non_semantic_bump(app, prev, Tracked::version(&app.workspace_panes.browser));
    let Some(response) = response else { return false };
    let Some(Value::String(data)) = response.ok().and_then(|mut v| v.get_mut("data").map(Value::take)) else {
        fail(app, "浏览器未返回画面，请等待页面加载完成后重试");
        return true;
    };
    if data.len() > MAX_RAW_SCREENSHOT_B64 {
        fail(app, "画面过大，请缩小预览面板后重试");
        return true;
    }
    let Some(guard) = ImgDecodeGuard::try_acquire() else {
        fail(app, "其他截图正在处理，请稍后重试");
        return true;
    };
    if let Some(s) = app.kernel.slots.get_mut(&LIVE) {
        let _ = s.job.step(Event::Reply);
    }
    let deliver = app.deliverer();
    let worker = std::thread::Builder::new().name("live-preview-frame".into()).spawn(move || {
        let _guard = guard;
        let result = decode(&data);
        deliver(Box::new(move |app, tx| finish(app, tab, id, result, tx)));
    });
    if worker.is_err() {
        fail(app, "无法启动截图处理，请稍后重试");
    }
    true
}

struct Decoded {
    bytes: Bytes,
    size: [u32; 2],
}

fn decode(data: &str) -> Option<Decoded> {
    let bytes = base64::engine::general_purpose::STANDARD.decode(data.trim()).ok()?;
    if bytes.len() > MAX_FRAME {
        return None;
    }
    let reader = image::ImageReader::with_format(std::io::Cursor::new(&bytes), image::ImageFormat::Jpeg);
    let (w, h) = reader.into_dimensions().ok()?;
    if w == 0 || h == 0 || u64::from(w) * u64::from(h) > MAX_PIXELS {
        return None;
    }
    Some(Decoded { bytes: Arc::from(bytes), size: [w, h] })
}

fn label(s: &Session, url: &str) -> String {
    match &s.source {
        // A linked page in the same isolated preview can differ from its entry document.
        super::Source::Html(path) => browser_policy::local_file_path(url)
            .and_then(|path| browser_policy::preview::relative_to_root(&path, &s.root))
            .unwrap_or_else(|| path.clone()),
        super::Source::Dev(origin) => {
            let mut page = origin.ascii_serialization();
            if let Some(parsed) = super::dev_url(url) {
                page.push_str(parsed.path());
            }
            page
        }
    }
}

fn finish(app: &mut App, tab: u64, id: u64, result: Option<Decoded>, tx: &mut Tx) {
    let Some(s) = app.kernel.slots.untracked(&LIVE) else { return };
    let Job::Processing(r) = &s.job else { return };
    if (r.tab, r.id) != (tab, id) {
        return;
    }
    if tx.clock() >= r.due || !current(app, r) || !dialog::idle(app) {
        fail(app, "截图已过期或页面已变化，请重试");
        return;
    }
    let Some(data) = result else {
        fail(app, "无法读取画面或已超过截图限制，请缩小预览面板后重试");
        return;
    };
    let page = label(s, &r.url);
    let cache = app.composer_ext.attach.store.image_cache();
    let frame = Box::new(Shot {
        preview: PreparedImage::preview(&cache, data.bytes.clone(), "image/jpeg", 1440),
        frame: data.bytes,
        size: data.size,
        page,
    });
    let Some(s) = app.kernel.slots.get_mut(&LIVE) else { return };
    let Some(r) = s.job.step(Event::Complete) else { return };
    match r.intent {
        Intent::Before => {
            s.before = Some(frame);
            crate::status_toast::say(app, "已记录修改前的画面", "修改并刷新页面后，点击「对比」查看两次截图");
        }
        Intent::After => dialog::compare(app, frame, tx),
        Intent::Mark => dialog::annotate(app, frame, tx),
    }
    tx.instant();
}

/// Only the pixels inside the user-reviewed selection become an attachment. Full frames
/// stay local. Rectangles use the actual captured image pixel grid, independent of UI zoom.
fn crop(frame: &[u8], [x, y, w, h]: Rect) -> Option<Bytes> {
    let image = image::load_from_memory_with_format(frame, image::ImageFormat::Jpeg).ok()?;
    if w == 0 || h == 0 || x.checked_add(w)? > image.width() || y.checked_add(h)? > image.height() {
        return None;
    }
    // A borrowed view avoids allocating a second full-resolution pixel buffer when the
    // selection spans most of the viewport.
    let region = image.view(x, y, w, h);
    let mut out = Vec::new();
    JpegEncoder::new_with_quality(&mut out, 94).encode_image(&*region).ok()?;
    (out.len() <= MAX_FRAME).then(|| Arc::from(out))
}

pub(super) fn crop_async(app: &App, token: u64, frame: Bytes, area: Rect) -> bool {
    let Some(guard) = ImgDecodeGuard::try_acquire() else { return false };
    let deliver = app.deliverer();
    std::thread::Builder::new()
        .name("live-preview-crop".into())
        .spawn(move || {
            let _guard = guard;
            let bytes = crop(&frame, area);
            deliver(Box::new(move |s, tx| dialog::attach(s, token, bytes, tx)));
        })
        .is_ok()
}
