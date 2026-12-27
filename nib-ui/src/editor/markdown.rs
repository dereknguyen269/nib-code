use super::preview_policy::{allow_internal_navigation, LOCAL_IMAGES_CSP, REMOTE_IMAGES_CSP};
use super::*;
use objc2::{define_class, msg_send, rc::Retained, DefinedClass, MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{NSView, NSWorkspace};
use objc2_foundation::{NSObject, NSObjectProtocol, NSPoint, NSRect, NSSize, NSString, NSURL};
use objc2_web_kit::{
    WKNavigationAction, WKNavigationActionPolicy, WKNavigationDelegate, WKNavigationType,
    WKWebView, WKWebViewConfiguration, WKWebsiteDataStore,
};
use std::ffi::{c_char, c_int, c_void, CStr};
use std::sync::{
    atomic::{AtomicU64, Ordering},
    LazyLock, Mutex,
};
use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};

const PREVIEW_DELAY: Duration = Duration::from_millis(180);
const MAX_PREVIEW_BYTES: usize = 2 * 1024 * 1024;
const PREVIEW_CSS: &str = include_str!("markdown.css");
// Render with cmark's safe defaults. Raw HTML (including meta refresh,
// script, iframe, and event handlers) is not part of the preview.
type CmarkPtr = *mut c_void;

struct Cmark {
    _library: libloading::Library,
    find_extension: unsafe extern "C" fn(*const c_char) -> CmarkPtr,
    parser_new: unsafe extern "C" fn(c_int) -> CmarkPtr,
    attach_extension: unsafe extern "C" fn(CmarkPtr, CmarkPtr) -> c_int,
    extensions: unsafe extern "C" fn(CmarkPtr) -> CmarkPtr,
    feed: unsafe extern "C" fn(CmarkPtr, *const c_char, usize),
    finish: unsafe extern "C" fn(CmarkPtr) -> CmarkPtr,
    parser_free: unsafe extern "C" fn(CmarkPtr),
    render_html: unsafe extern "C" fn(CmarkPtr, c_int, CmarkPtr) -> *mut c_char,
    node_free: unsafe extern "C" fn(CmarkPtr),
}

impl Cmark {
    fn load() -> Option<Self> {
        // SAFETY: these signatures match cmark-gfm's C API. The library's
        // handle outlives the function pointers. Resolving it at preview time
        // lets the editor start on systems where the library is unavailable.
        unsafe {
            let library = libloading::Library::new("/usr/lib/libcmark-gfm.dylib").ok()?;
            let register = *library
                .get::<unsafe extern "C" fn()>(b"cmark_gfm_core_extensions_ensure_registered")
                .ok()?;
            let api = Self {
                find_extension: *library.get(b"cmark_find_syntax_extension").ok()?,
                parser_new: *library.get(b"cmark_parser_new").ok()?,
                attach_extension: *library.get(b"cmark_parser_attach_syntax_extension").ok()?,
                extensions: *library.get(b"cmark_parser_get_syntax_extensions").ok()?,
                feed: *library.get(b"cmark_parser_feed").ok()?,
                finish: *library.get(b"cmark_parser_finish").ok()?,
                parser_free: *library.get(b"cmark_parser_free").ok()?,
                render_html: *library.get(b"cmark_render_html").ok()?,
                node_free: *library.get(b"cmark_node_free").ok()?,
                _library: library,
            };
            register();
            Some(api)
        }
    }
}

extern "C" {
    fn free(ptr: *mut c_void);
}

fn markdown_html(source: &str) -> Option<String> {
    static API: LazyLock<Option<Cmark>> = LazyLock::new(Cmark::load);
    let api = API.as_ref()?;
    // Serialize access to the extensions shared by preview workers.
    static PARSER: Mutex<()> = Mutex::new(());
    let _guard = PARSER.lock().unwrap_or_else(|poison| poison.into_inner());
    // SAFETY: source stays alive through feed. The parser owns its extension
    // list. The root, HTML string and parser are freed with their matching
    // destructors after rendering.
    unsafe {
        let parser = (api.parser_new)(0);
        if parser.is_null() {
            return None;
        }
        for name in [c"table", c"strikethrough", c"autolink", c"tasklist"] {
            let extension = (api.find_extension)(name.as_ptr());
            if !extension.is_null() {
                (api.attach_extension)(parser, extension);
            }
        }
        (api.feed)(parser, source.as_ptr().cast(), source.len());
        let root = (api.finish)(parser);
        let html = if root.is_null() {
            None
        } else {
            let output = (api.render_html)(root, 0, (api.extensions)(parser));
            let html = if output.is_null() {
                None
            } else {
                let html = CStr::from_ptr(output).to_str().ok().map(str::to_owned);
                free(output.cast());
                html
            };
            (api.node_free)(root);
            html
        };
        (api.parser_free)(parser);
        html
    }
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = RefCell<Option<String>>]
    struct PreviewNavigation;

    unsafe impl NSObjectProtocol for PreviewNavigation {}

    unsafe impl WKNavigationDelegate for PreviewNavigation {
        #[unsafe(method(webView:decidePolicyForNavigationAction:decisionHandler:))]
        fn decide_navigation(
            &self,
            web_view: &WKWebView,
            action: &WKNavigationAction,
            decision: &block2::DynBlock<dyn Fn(WKNavigationActionPolicy)>,
        ) {
            use WKNavigationActionPolicy as Policy;
            // SAFETY: WebKit supplies these objects on the main thread and
            // requires the decision block to be called once per navigation.
            let policy = unsafe {
                if let Some(url) = action.request().URL() {
                    let link = action.navigationType() == WKNavigationType::LinkActivated;
                    let destination = url.absoluteString().map(|text| text.to_string());
                    let page = web_view.URL().and_then(|url| url.absoluteString());
                    let same_page = destination
                        .as_deref()
                        .and_then(|url| url.split_once('#'))
                        .is_some_and(|(base, _)| {
                            page.is_some_and(|page| {
                                page.to_string().split('#').next() == Some(base)
                            })
                        });
                    if destination
                        .as_deref()
                        .is_some_and(|href| allow_internal_navigation(
                            href, link, same_page, self.ivars().borrow().as_deref()
                        ))
                    {
                        Policy::Allow
                    } else {
                        if link
                            && url.scheme().is_some_and(|scheme| {
                                matches!(scheme.to_string().as_str(), "http" | "https")
                            })
                        {
                            NSWorkspace::sharedWorkspace().openURL(&url);
                        }
                        Policy::Cancel
                    }
                } else {
                    Policy::Cancel
                }
            };
            decision.call((policy,));
        }
    }
);

pub(super) struct Preview {
    id: u64,
    fraction: f32,
    pub(super) drag_offset: Option<f32>,
    web_view: Retained<WKWebView>,
    navigation: Retained<PreviewNavigation>,
    loaded_path: Option<PathBuf>,
    remote_images_for: Option<PathBuf>,
    loaded_remote_images: bool,
    pending: Option<Instant>,
    rendering: bool,
}

impl Preview {
    fn open(window: &Window) -> Result<Self, String> {
        let handle = window.window_handle().map_err(|error| error.to_string())?;
        let RawWindowHandle::AppKit(handle) = handle.as_raw() else {
            return Err("Native window unavailable".into());
        };
        let main = MainThreadMarker::new().ok_or("Main thread unavailable")?;
        // SAFETY: winit owns this NSView for the lifetime of the window.
        let view = unsafe { handle.ns_view.cast::<NSView>().as_ref() };
        let navigation: Retained<PreviewNavigation> = unsafe {
            msg_send![
                super(PreviewNavigation::alloc(main).set_ivars(RefCell::new(None))),
                init
            ]
        };
        // SAFETY: the parent view and all WebKit objects are on the main thread.
        let web_view = unsafe {
            let config = WKWebViewConfiguration::new(main);
            config.setWebsiteDataStore(&WKWebsiteDataStore::nonPersistentDataStore(main));
            let web_view = WKWebView::initWithFrame_configuration(
                WKWebView::alloc(main),
                view.bounds(),
                &config,
            );
            web_view.setHidden(true);
            web_view.setNavigationDelegate(Some(objc2::runtime::ProtocolObject::from_ref(
                &*navigation,
            )));
            view.addSubview(&web_view);
            web_view
        };
        static NEXT_ID: AtomicU64 = AtomicU64::new(1);
        Ok(Self {
            id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
            fraction: 0.5,
            drag_offset: None,
            web_view,
            navigation,
            loaded_path: None,
            remote_images_for: None,
            loaded_remote_images: false,
            pending: Some(Instant::now()),
            rendering: false,
        })
    }

    pub(super) fn id(&self) -> u64 {
        self.id
    }

    fn show(&mut self, path: Option<&Path>, theme: Theme, body: &str) {
        let theme_name = if theme == Theme::Dark {
            "dark"
        } else {
            "light"
        };
        let allow_remote = path.is_some() && self.remote_images_for.as_deref() == path;
        let csp = if allow_remote {
            REMOTE_IMAGES_CSP
        } else {
            LOCAL_IMAGES_CSP
        };
        // Keep the browser document and its scroll position while editing one
        // file. A new file needs a new base URL for relative image paths.
        // SAFETY: this method runs on the main thread. JSON quotes the generated
        // HTML as a JavaScript string before it is assigned to the preview.
        unsafe {
            if path.is_some()
                && self.loaded_path.as_deref() == path
                && self.loaded_remote_images == allow_remote
                && !self.web_view.isLoading()
            {
                let body = serde_json::to_string(body).expect("HTML string is serializable");
                let script = format!(
                    "document.documentElement.className = '{theme_name}'; document.querySelector('main').innerHTML = {body};"
                );
                self.web_view
                    .evaluateJavaScript_completionHandler(&NSString::from_str(&script), None);
            } else {
                let base = path.and_then(Path::parent).map(|dir| {
                    NSURL::fileURLWithPath_isDirectory(
                        &NSString::from_str(&dir.to_string_lossy()),
                        true,
                    )
                });
                let page = format!(
                    r#"<!doctype html><html class="{theme_name}"><head><meta charset="utf-8">
<meta http-equiv="Content-Security-Policy" content="{csp}">
<meta name="viewport" content="width=device-width, initial-scale=1"><style>{PREVIEW_CSS}</style>
</head><body><main>{body}</main></body></html>"#
                );
                *self.navigation.ivars().borrow_mut() = base
                    .as_ref()
                    .and_then(|url| url.absoluteString())
                    .map(|url| url.to_string());
                self.web_view
                    .loadHTMLString_baseURL(&NSString::from_str(&page), base.as_deref());
                self.loaded_path = path.map(Path::to_owned);
                self.loaded_remote_images = allow_remote;
            }
        }
    }
}

impl Drop for Preview {
    fn drop(&mut self) {
        self.web_view.removeFromSuperview();
    }
}

const DIVIDER_WIDTH: f32 = 8.0;
const PREVIEW_HEADER: f32 = 30.0;

fn split_position(width: f32, left: f32, scale: f32, fraction: f32) -> f32 {
    let available = (width - left).max(0.0);
    let minimum = (160.0 * scale + DIVIDER_WIDTH * scale * 0.5).min(available * 0.5);
    left + (available * fraction).clamp(minimum, available - minimum)
}

// NSView coordinates may start at either the top or bottom of the content view.
fn preview_frame(area: Bounds, height: f32, scale: f32, flipped: bool) -> NSRect {
    NSRect::new(
        NSPoint::new(
            (area.x / scale) as f64,
            (if flipped {
                area.y
            } else {
                height - area.y - area.h
            } / scale) as f64,
        ),
        NSSize::new(
            (area.w.max(0.0) / scale) as f64,
            (area.h.max(0.0) / scale) as f64,
        ),
    )
}

impl Editor {
    pub(super) fn markdown_visible(&self) -> bool {
        self.markdown_preview.is_some()
            && self.renderer.width as f32 - self.tree_width()
                >= (self.minimum_pane_width() + 240.0 + DIVIDER_WIDTH) * self.scale()
    }

    pub(super) fn markdown_split_x(&self) -> f32 {
        let split = split_position(
            self.renderer.width as f32,
            self.tree_width(),
            self.scale(),
            self.markdown_preview
                .as_ref()
                .map_or(0.5, |preview| preview.fraction),
        );
        if self.markdown_visible() {
            split.clamp(
                self.tree_width()
                    + (self.minimum_pane_width() + DIVIDER_WIDTH * 0.5) * self.scale(),
                self.renderer.width as f32 - (240.0 + DIVIDER_WIDTH * 0.5) * self.scale(),
            )
        } else {
            split
        }
    }

    pub(super) fn over_markdown_divider(&self, pos: PhysicalPosition<f64>) -> bool {
        self.markdown_visible()
            && (pos.x as f32 - self.markdown_split_x()).abs() <= DIVIDER_WIDTH * self.scale() * 0.5
            && pos.y as f32 >= self.tab_bottom()
            && (pos.y as f32) < self.renderer.height as f32 - STATUS_H * self.scale()
    }

    pub(super) fn resize_markdown_preview(&mut self, x: f32, offset: f32) {
        let left = self.tree_width();
        let fraction =
            ((x - offset - left) / (self.renderer.width as f32 - left).max(1.0)).clamp(0.0, 1.0);
        if let Some(preview) = &mut self.markdown_preview {
            preview.fraction = fraction;
        }
        self.ensure_cursor_visible();
        self.window.request_redraw();
    }

    pub(super) fn layout_markdown_preview(&self) {
        let Some(preview) = &self.markdown_preview else {
            return;
        };
        let left = self.markdown_split_x() + DIVIDER_WIDTH * self.scale() * 0.5;
        let top = self.tab_bottom() + PREVIEW_HEADER * self.scale();
        let bottom = self.search_top();
        unsafe {
            if let Some(parent) = preview.web_view.superview() {
                let frame = preview_frame(
                    Bounds::new(
                        left,
                        top,
                        self.renderer.width as f32 - left,
                        (bottom - top).max(0.0),
                    ),
                    self.renderer.height as f32,
                    self.scale(),
                    parent.isFlipped(),
                );
                preview.web_view.setFrame(frame);
                preview.web_view.setHidden(
                    !self.markdown_visible()
                        || self.menu_size().1 > 0.0
                        || self.tree_menu.is_some()
                        || bottom <= top,
                );
            }
        }
    }

    pub(super) fn draw_markdown_preview(&self, rects: &mut Vec<Rect>, labels: &mut Vec<Label>) {
        if !self.markdown_visible() {
            return;
        }
        let s = self.scale();
        let split = self.markdown_split_x();
        let left = split + DIVIDER_WIDTH * s * 0.5;
        let width = self.renderer.width as f32 - left;
        let top = self.tab_bottom();
        let height = self.search_top() - top;
        Bounds::new(
            split - DIVIDER_WIDTH * s * 0.5,
            top,
            DIVIDER_WIDTH * s,
            height,
        )
        .fill(rects, 0.0, self.palette.border);
        let row = Bounds::new(left, top, width, PREVIEW_HEADER * s);
        row.fill(rects, 0.0, self.palette.panel);
        labels.push(
            Bounds::new(left + 12.0 * s, top, (width - 44.0 * s).max(0.0), row.h)
                .label("Markdown Preview", self.palette.muted),
        );
        let close = Bounds::new(self.renderer.width as f32 - 28.0 * s, top, 28.0 * s, row.h);
        if self.hovered(close) {
            close.fill(rects, 0.0, self.palette.hover);
        }
        labels.push(close.label("×", self.palette.muted).centered());
    }

    pub(super) fn click_markdown_preview(&mut self, pos: PhysicalPosition<f64>) -> bool {
        if !self.markdown_visible()
            || (pos.x as f32) < self.editor_right()
            || (pos.y as f32) < self.tab_bottom()
            || pos.y as f32 >= self.search_top()
        {
            return false;
        }
        if pos.x as f32 >= self.renderer.width as f32 - 28.0 * self.scale()
            && (pos.y as f32) < self.tab_bottom() + PREVIEW_HEADER * self.scale()
        {
            self.toggle_markdown_preview();
        }
        true
    }

    pub(super) fn markdown_path(&self) -> Option<&Path> {
        self.tabs
            .active
            .path
            .as_deref()
            .filter(|path| !self.tabs.active.read_only && syntax::is_markdown(path))
    }

    pub(super) fn toggle_markdown_preview(&mut self) {
        if self.markdown_preview.take().is_none() && self.markdown_path().is_some() {
            match Preview::open(&self.window) {
                Ok(preview) => self.markdown_preview = Some(preview),
                Err(error) => {
                    self.tabs.active.status_error =
                        Some(format!("Could not open preview: {error}"));
                    self.window.request_redraw();
                }
            }
        }
        self.reveal_active_tab();
        self.ensure_cursor_visible();
        self.menu_cache.clear();
        self.window.request_redraw();
    }

    pub(super) fn toggle_remote_markdown_images(&mut self) {
        let Some(path) = self.markdown_path().map(Path::to_owned) else {
            return;
        };
        let Some(preview) = &mut self.markdown_preview else {
            return;
        };
        if preview.remote_images_for.as_ref() == Some(&path) {
            preview.remote_images_for = None;
        } else {
            let allow = rfd::MessageDialog::new()
                .set_parent(&*self.window)
                .set_title("Load remote images?")
                .set_description("Hosted images can reveal your IP address and request details to their hosts. Enable HTTPS images for this Markdown file until the preview is closed?")
                .set_buttons(rfd::MessageButtons::YesNo)
                .show()
                == rfd::MessageDialogResult::Yes;
            if !allow {
                return;
            }
            preview.remote_images_for = Some(path);
        }
        unsafe { preview.web_view.stopLoading() };
        preview.pending = Some(Instant::now());
        self.window.request_redraw();
    }

    pub(super) fn schedule_markdown_preview(&mut self) {
        if let Some(preview) = &mut self.markdown_preview {
            preview.pending = Some(Instant::now() + PREVIEW_DELAY);
        }
    }

    pub(super) fn poll_markdown_preview(&mut self, now: Instant) -> Option<Instant> {
        let preview = self.markdown_preview.as_mut()?;
        if preview.rendering {
            return None;
        }
        let deadline = preview.pending?;
        if deadline > now {
            return Some(deadline);
        }
        let id = preview.id();
        preview.pending = None;
        let doc = &self.tabs.active;
        let message = if self.markdown_path().is_none() {
            Some("<p>Open a Markdown file to preview it.</p>")
        } else if doc.buffer.len_bytes() > MAX_PREVIEW_BYTES {
            Some("<p>Markdown preview supports files up to 2 MiB.</p>")
        } else {
            None
        };
        if let Some(body) = message {
            self.apply_markdown_preview(id, body);
        } else {
            self.markdown_preview.as_mut().unwrap().rendering = true;
            let rope = doc.buffer.rope().clone();
            let proxy = self.event_proxy.clone();
            let editor = self.window.id();
            std::thread::spawn(move || {
                let body = markdown_html(&rope.to_string())
                    .unwrap_or_else(|| "<p>Could not render this document.</p>".into());
                let _ = proxy.send_event(Wake::MarkdownReady(editor, id, body));
            });
        }
        None
    }

    pub(super) fn apply_markdown_preview(&mut self, id: u64, body: &str) {
        let path = self.markdown_path().map(Path::to_owned);
        if let Some(preview) = self
            .markdown_preview
            .as_mut()
            .filter(|preview| preview.id() == id)
        {
            preview.rendering = false;
            if preview.pending.is_none() {
                preview.show(path.as_deref(), self.settings.theme, body);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_preserves_both_panes_when_resizing_sidebar_window_and_display_scale() {
        for scale in [1.0, 2.0] {
            for width in [320.0, 640.0, 1440.0] {
                for sidebar in [0.0, 128.0, width - 320.0] {
                    for fraction in [0.0, 0.5, 1.0] {
                        let split =
                            split_position(width * scale, sidebar * scale, scale, fraction) / scale;
                        let minimum = 164.0_f32.min((width - sidebar) * 0.5);
                        assert!(split - sidebar >= minimum - 0.001);
                        assert!(width - split >= minimum - 0.001);
                        assert!(
                            (split - split_position(width, sidebar, 1.0, fraction)).abs() < 0.001
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn native_preview_frame_respects_retina_scale_header_and_status_bar() {
        let area = Bounds::new(1200.0, 200.0, 800.0, 1352.0);
        let frame = preview_frame(area, 1600.0, 2.0, false);
        assert_eq!(frame.origin, NSPoint::new(600.0, 24.0));
        assert_eq!(frame.size, NSSize::new(400.0, 676.0));
        let flipped = preview_frame(area, 1600.0, 2.0, true);
        assert_eq!(flipped.origin, NSPoint::new(600.0, 100.0));
        assert_eq!(flipped.size, frame.size);
    }

    #[test]
    fn renders_commonmark_and_github_flavored_extensions() {
        let html = markdown_html(
            "# Notes\n\n| A | B |\n|---|---|\n| **bold** | ~~old~~ |\n\n- [x] Done\n\n```ruby\nputs 1\n```",
        )
        .unwrap();
        for markup in [
            "<h1>Notes</h1>",
            "<table>",
            "<strong>bold</strong>",
            "<del>old</del>",
            "type=\"checkbox\"",
            "language-ruby",
        ] {
            assert!(html.contains(markup), "{markup}: {html}");
        }
    }

    #[test]
    fn renders_markdown_images_but_omits_raw_html() {
        let html = markdown_html(
            "![Diagram](./doc.png)\n\n<img src=\"./chart.png\" alt=\"Chart\" width=\"400\">\n\n![Remote](https://example.com/pic.png)",
        )
        .unwrap();
        assert!(html.contains("src=\"./doc.png\""), "{html}");
        assert!(!html.contains("<img src=\"./chart.png\""), "{html}");
        assert!(
            html.contains("src=\"https://example.com/pic.png\""),
            "{html}"
        );
    }
    #[test]
    fn raw_markup_cannot_redirect_the_preview() {
        let html = markdown_html("<meta http-equiv=\"refresh\" content=\"0;url=https://example.com\">\n\n<script>alert(1)</script>").unwrap();
        assert!(!html.contains("<meta"));
        assert!(!html.contains("<script"));
    }
}
