//! Editor window: input handling, per-line shaping cache, scrolling,
//! open/save, IME preedit overlay, and frame assembly.
mod chrome;
mod code_edit;
mod code_tools;
pub(crate) mod commands;
mod file_tree;
#[cfg(target_os = "macos")]
mod markdown;
mod palette;
mod project;
mod search_bar;
mod split;
mod terminal_panel;
mod viewport;

use viewport::{line_at_y, LineCache};
mod render;

use crate::definition::{self, Lookup};
use crate::find::{parse_goto, Field, FindAction, FindState};
use crate::gpu::{Rect, Renderer};
use crate::quick_open::{Mode as SearchMode, QuickOpen};
use crate::safety;
use crate::session::{Position, Session};
use crate::settings::{Settings, Theme, DEFAULT_FONT_SIZE, MAX_FONT_SIZE, MIN_FONT_SIZE};
use crate::{bench_frames, elapsed_ms, mark, perf_enabled};
use crate::{syntax, workspace::Workspace};
use chrome::Bounds;
use commands::ToolbarMenu;
use file_tree::{SidebarSettings, TreeMenu, DEFAULT_TREE_FONT_SIZE};
use glyphon::{
    Attrs, Buffer as CbBuffer, Color, Family, FontSystem, Metrics, Shaping, TextArea, TextBounds,
    Weight, Wrap,
};
use nib_core::{Buffer, Selection};
use palette::Palette;
use search_bar::FindControl;
use std::cell::RefCell;
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};
use winit::application::ApplicationHandler;
use winit::dpi::{LogicalSize, PhysicalPosition};
use winit::event::{ElementState, Ime, KeyEvent, MouseButton, MouseScrollDelta, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoopProxy};
use winit::keyboard::{Key, KeyCode, NamedKey, PhysicalKey};
use winit::window::{CursorIcon, Window, WindowId};

const TOP_H: f32 = 51.0;
const TAB_H: f32 = 37.0;
const TERMINAL_H: f32 = 110.0;
const STATUS_H: f32 = 26.0;
const UI_FONT: f32 = 13.0;
const LINE_H: f32 = 22.0;
const TEXT_PAD: f32 = 16.0;
const SCROLLBAR_W: f32 = 11.0;
const TAB_BUTTON_W: f32 = 32.0;
const BLINK: Duration = Duration::from_millis(530);
const FIND_STEP_BUDGET: Duration = Duration::from_millis(3);
const MENU_WIDTH: f32 = 310.0;
const MENU_ROW_H: f32 = 31.0;
const TREE_ROW_H: f32 = 26.0;
const MAX_SYNTAX_LINE: usize = 8 * 1024;
const MOD_KEY: &str = if cfg!(target_os = "macos") {
    "⌘"
} else {
    "Ctrl+"
};
struct Label {
    text: String,
    bounds: TextBounds,
    color: Color,
    alignment: Alignment,
    style: LabelStyle,
}

#[derive(Clone, Copy, Default, PartialEq, Eq, Hash)]
enum LabelStyle {
    #[default]
    Normal,
    Strong,
    Heading,
    Status,
    LineNumber,
}

type LabelCache = HashMap<LabelStyle, HashMap<String, CbBuffer>>;

enum Alignment {
    Left,
    Center,
    Right,
}

impl Label {
    fn new(
        text: impl Into<String>,
        left: f32,
        top: f32,
        right: f32,
        bottom: f32,
        color: Color,
    ) -> Self {
        Self {
            text: text.into(),
            color,
            alignment: Alignment::Left,
            style: LabelStyle::Normal,
            bounds: TextBounds {
                left: left.ceil() as i32,
                top: top.ceil() as i32,
                right: right.floor() as i32,
                bottom: bottom.floor() as i32,
            },
        }
    }

    fn styled(mut self, style: LabelStyle) -> Self {
        self.style = style;
        self
    }

    fn centered(mut self) -> Self {
        self.alignment = Alignment::Center;
        self
    }

    fn right_aligned(mut self) -> Self {
        self.alignment = Alignment::Right;
        self
    }
}
struct TextClick {
    when: Instant,
    pos: PhysicalPosition<f64>,
    count: u8,
}

struct ColumnGesture {
    anchor: usize,
    origin: PhysicalPosition<f64>,
    definition: bool,
}

fn multi_click_interval() -> Duration {
    #[cfg(target_os = "macos")]
    {
        Duration::from_secs_f64(objc2_app_kit::NSEvent::doubleClickInterval())
    }
    #[cfg(not(target_os = "macos"))]
    {
        Duration::from_millis(500)
    }
}

fn extend_mouse_selection(anchor: Selection, target: Selection) -> Selection {
    if target.start() < anchor.start() {
        Selection {
            anchor: anchor.end(),
            head: target.start(),
        }
    } else {
        Selection::range(anchor.start(), anchor.end().max(target.end()))
    }
}

struct DefinitionRequest {
    name: String,
    result: mpsc::Receiver<Lookup>,
}

struct RecentPicker {
    paths: Vec<PathBuf>,
    selected: usize,
}

fn fit_monospace(text: &str, columns: usize) -> String {
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= columns {
        return text.to_string();
    }
    if columns <= 3 {
        return "…".repeat(columns);
    }
    let tail = (columns - 1) / 2;
    let head = columns - 1 - tail;
    format!(
        "{}…{}",
        chars[..head].iter().collect::<String>(),
        chars[chars.len() - tail..].iter().collect::<String>()
    )
}

fn open_document(path: &Path) -> std::io::Result<(Buffer, bool, Option<&'static str>)> {
    use std::io::Read;
    let mut file = fs::File::open(path)?;
    let mut head = [0u8; 8192];
    let n = file.read(&mut head)?;
    if head[..n].contains(&0) {
        return Ok((
            Buffer::from_text("This file appears to be binary and is open read-only.\n"),
            true,
            Some("binary file; editing and saving disabled"),
        ));
    }
    match Buffer::open_path(path) {
        Ok(b) => Ok((b, false, None)),
        Err(e) if e.kind() == std::io::ErrorKind::InvalidData => Ok((
            Buffer::from_text("This file is not valid UTF-8 and is open read-only.\n"),
            true,
            Some("invalid UTF-8; editing and saving disabled"),
        )),
        Err(e) => Err(e),
    }
}

struct Document {
    id: u64,
    generation: u64,
    buffer: Buffer,
    indent: code_edit::Indentation,
    path: Option<PathBuf>,
    saved_revision: usize,
    file_stamp: Option<safety::FileStamp>,
    read_only: bool,
    last_edit: Instant,
    last_recovery: Instant,
    recovery_revision: Option<usize>,
    status_error: Option<String>,
    scroll_px: f32,
    scroll_x_px: f32,
    draft_recovery: Option<PathBuf>,
    named_recovery: Option<safety::NamedRecovery>,
}

impl Document {
    fn new(
        buffer: Buffer,
        path: Option<PathBuf>,
        read_only: bool,
        status_error: Option<String>,
    ) -> Self {
        static NEXT_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let now = Instant::now();
        Self {
            id: NEXT_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            generation: 0,
            saved_revision: buffer.revision(),
            file_stamp: path
                .as_deref()
                .and_then(|path| safety::file_stamp(path).ok()),
            buffer,
            indent: path
                .as_deref()
                .map(code_edit::indentation)
                .unwrap_or_default(),
            path,
            read_only,
            status_error,
            last_edit: now,
            last_recovery: now,
            recovery_revision: None,
            scroll_px: 0.0,
            scroll_x_px: 0.0,
            draft_recovery: None,
            named_recovery: None,
        }
    }

    fn blank() -> Self {
        Self::new(Buffer::new(), None, false, None)
    }

    fn is_modified(&self) -> bool {
        self.buffer.revision() != self.saved_revision
    }

    fn is_blank(&self) -> bool {
        self.path.is_none()
            && self.buffer.is_empty()
            && !self.is_modified()
            && !self.buffer.can_redo()
    }

    fn name(&self) -> std::borrow::Cow<'_, str> {
        self.path
            .as_deref()
            .and_then(Path::file_name)
            .map(|name| name.to_string_lossy())
            .unwrap_or_else(|| "Untitled".into())
    }

    fn recovery_path(&self) -> Option<PathBuf> {
        self.named_recovery
            .as_ref()
            .map(|snapshot| snapshot.path().to_path_buf())
            .or_else(|| self.draft_recovery.clone())
    }

    fn needs_recovery(&self) -> bool {
        self.is_modified()
            && self.recovery_revision != Some(self.buffer.revision())
            && self.buffer.len_bytes() <= 20 * 1024 * 1024
    }

    fn clear_recovery(&mut self) {
        self.recovery_revision = None;
        if let Some(path) = self.recovery_path() {
            let _ = fs::remove_file(path);
        }
        self.named_recovery = None;
    }

    fn save_recovery(&mut self) -> std::io::Result<bool> {
        if !self.needs_recovery() {
            return Ok(false);
        }
        self.last_recovery = Instant::now();
        if self.recovery_path().is_none() {
            self.named_recovery = self
                .path
                .as_deref()
                .map(safety::recovery_path)
                .filter(|path| !path.exists())
                .and_then(safety::NamedRecovery::claim);
        }
        let target = self.recovery_path().unwrap_or_else(|| {
            let path = new_draft_path();
            self.draft_recovery = Some(path.clone());
            path
        });
        safety::atomic_write_private(&target, |file| self.buffer.write_to(file))?;
        self.recovery_revision = Some(self.buffer.revision());
        Ok(true)
    }

    fn reload(&mut self, path: &Path, stamp: safety::FileStamp) -> std::io::Result<()> {
        let (mut buffer, read_only, status) = open_document(path)?;
        if let Some(selection) = self.buffer.selections().first() {
            buffer.set_selection(selection.head, selection.head);
        }
        if self.recovery_revision.is_some() {
            self.clear_recovery();
        }
        self.saved_revision = buffer.revision();
        self.generation = self.generation.wrapping_add(1);
        self.buffer = buffer;
        self.file_stamp = Some(stamp);
        self.read_only = read_only;
        self.status_error = Some(status.unwrap_or("Reloaded from disk.").to_owned());
        Ok(())
    }
}

struct Tabs {
    active: Document,
    index: usize,
    // The active slot is empty because `active` owns the document directly.
    parked: Vec<Option<Document>>,
}

impl Tabs {
    fn new(active: Document) -> Self {
        Self {
            active,
            index: 0,
            parked: vec![None],
        }
    }

    fn len(&self) -> usize {
        self.parked.len()
    }

    fn get(&self, index: usize) -> &Document {
        self.parked[index].as_ref().unwrap_or(&self.active)
    }

    fn get_mut(&mut self, index: usize) -> &mut Document {
        self.parked[index].as_mut().unwrap_or(&mut self.active)
    }

    fn select(&mut self, index: usize) {
        let document = self.parked[index].take().unwrap();
        self.parked[self.index] = Some(std::mem::replace(&mut self.active, document));
        self.index = index;
    }

    fn open(&mut self, document: Document, reuse_blank: bool) {
        if reuse_blank && self.active.is_blank() {
            self.active = document;
        } else {
            self.parked[self.index] = Some(std::mem::replace(&mut self.active, document));
            self.index = self.len();
            self.parked.push(None);
        }
    }

    fn remove(&mut self, index: usize) {
        self.parked.remove(index);
        if self.parked.is_empty() {
            self.parked.push(None);
            self.active = Document::blank();
            self.index = 0;
        } else if index == self.index {
            self.index = index.min(self.len() - 1);
            self.active = self.parked[self.index].take().unwrap();
        } else if index < self.index {
            self.index -= 1;
        }
    }
}

struct Editor {
    tabs: Tabs,
    first_tab: usize,
    visible_tabs: Vec<(String, Bounds)>,
    clipboard: Option<arboard::Clipboard>,
    workspace: Option<Workspace>,
    sidebar_open: bool,
    terminal_open: bool,
    terminal: terminal_panel::TerminalPanel,
    project_dir: Option<PathBuf>,
    branch: Option<String>,
    status_position: std::ops::Range<f32>,
    sidebar: SidebarSettings,
    settings: Settings,
    palette: Palette,
    sidebar_drag: Option<f32>,
    tree_menu: Option<TreeMenu>,
    tree_rename: Option<file_tree::TreeRename>,
    tree_rename_buffer: Option<(String, f32, f32, CbBuffer)>,
    quick_open: Option<QuickOpen>,
    chrome_cache: LabelCache,
    tree_cache: HashMap<usize, CbBuffer>,
    last_tree_check: Instant,
    syntax: Option<syntax::Language>,
    #[cfg(target_os = "macos")]
    markdown_preview: Option<markdown::Preview>,
    definition_pending: Option<DefinitionRequest>,
    code_tools: code_tools::CodeTools,
    split: Option<split::Split>,
    brackets: code_edit::BracketHighlight,
    git: project::GitState,
    event_proxy: EventLoopProxy<Wake>,
    session: Rc<RefCell<Session>>,
    toolbar_menu: Option<ToolbarMenu>,
    toolbar_menu_row: usize,
    recent_picker: Option<RecentPicker>,
    cache: LineCache,
    menu_cache: Vec<CbBuffer>,
    preedit_cache: Option<(String, CbBuffer)>,
    preedit: String,
    modifiers_shift: bool,
    modifiers_super: bool,
    modifiers_control: bool,
    modifiers_alt: bool,
    cursor_pos: Option<PhysicalPosition<f64>>,
    mouse_down: bool,
    text_click: Option<TextClick>,
    mouse_selection: Option<Selection>,
    scrollbar_drag: Option<f32>,
    /// Column-selection anchor. A modifier click is handled on release.
    column_anchor: Option<ColumnGesture>,
    column_dragged: bool,

    // find/replace + goto overlays
    find: FindState,
    find_open: bool,
    find_focused: bool,
    /// Selection + version captured when the find bar opened, restored on
    /// Esc only if the buffer hasn't changed since.
    find_return: Option<(u64, Vec<Selection>)>,
    goto: Option<String>,
    blink_on: bool,
    last_blink: Instant,
    last_modified_shown: bool,

    // timing / bench
    first_frame_ms: Option<f64>,
    text_ready_ms: Option<f64>,
    focused_ms: Option<f64>,
    prev_present: Option<Instant>,
    presented_frames: u32,
    frame_times_ms: Vec<f64>,
    bench_target: Option<u32>,
    should_exit: bool,
    pending_input_start: Option<Instant>,

    renderer: Renderer,
    window: Arc<Window>, // last: drop after renderer/surface
}

impl Editor {
    fn new(
        window: Arc<Window>,
        initial_path: Option<PathBuf>,
        folders: Vec<PathBuf>,
        session: Rc<RefCell<Session>>,
        event_proxy: EventLoopProxy<Wake>,
    ) -> Self {
        mark("nib:window_created");
        let renderer = pollster::block_on(Renderer::new_gpu(window.clone()));
        mark("nib:gpu_ready");
        let (buffer, path, read_only, status_error) = match &initial_path {
            Some(p) => match open_document(p) {
                Ok((b, read_only, status)) => (
                    b,
                    Some(std::path::absolute(p).unwrap_or_else(|_| p.clone())),
                    read_only,
                    status.map(str::to_string),
                ),
                Err(e) => (Buffer::new(), None, false, Some(format!("{e}"))),
            },
            None => (Buffer::new(), None, false, None),
        };
        let settings = Settings::load();
        let palette = Palette::new(settings.theme);
        window.set_theme(Some(window_theme(settings.theme)));
        let mut ed = Self {
            tabs: Tabs::new(Document::new(buffer, path, read_only, status_error)),
            first_tab: 0,
            visible_tabs: Vec::new(),
            clipboard: None,
            workspace: None,
            sidebar_open: true,
            terminal_open: false,
            terminal: terminal_panel::TerminalPanel::default(),
            project_dir: None,
            branch: None,
            status_position: 0.0..0.0,
            sidebar: SidebarSettings::default(),
            settings,
            palette,
            sidebar_drag: None,
            tree_menu: None,
            tree_rename: None,
            tree_rename_buffer: None,
            quick_open: None,
            chrome_cache: HashMap::new(),
            tree_cache: HashMap::new(),
            last_tree_check: Instant::now(),
            syntax: None,
            #[cfg(target_os = "macos")]
            markdown_preview: None,
            definition_pending: None,
            code_tools: code_tools::CodeTools::default(),
            split: None,
            brackets: code_edit::BracketHighlight::default(),
            git: project::GitState::default(),
            event_proxy,
            session,
            toolbar_menu: None,
            toolbar_menu_row: 0,
            recent_picker: None,
            cache: LineCache::default(),
            menu_cache: Vec::new(),
            preedit_cache: None,
            preedit: String::new(),
            modifiers_shift: false,
            modifiers_super: false,
            modifiers_control: false,
            modifiers_alt: false,
            cursor_pos: None,
            mouse_down: false,
            text_click: None,
            mouse_selection: None,
            scrollbar_drag: None,
            column_anchor: None,
            column_dragged: false,
            find: FindState::new(),
            find_open: false,
            find_focused: false,
            find_return: None,
            goto: None,
            blink_on: true,
            last_blink: Instant::now(),
            last_modified_shown: false,
            first_frame_ms: None,
            text_ready_ms: None,
            focused_ms: None,
            prev_present: None,
            presented_frames: 0,
            frame_times_ms: Vec::new(),
            bench_target: bench_frames(),
            should_exit: false,
            pending_input_start: None,
            renderer,
            window,
        };
        // Stage 1: present a chrome-only frame immediately (fast first frame).
        let s = ed.renderer.scale;
        let chrome = vec![
            Rect::full(
                ed.renderer.width as f32,
                ed.renderer.height as f32,
                palette.canvas,
            ),
            Rect::new(
                0.0,
                0.0,
                ed.renderer.width as f32,
                TOP_H * s,
                palette.header,
            ),
            Rect::new(
                0.0,
                ed.renderer.height as f32 - STATUS_H * s,
                ed.renderer.width as f32,
                STATUS_H * s,
                palette.header,
            ),
        ];
        match ed.renderer.render_frame(&chrome, &[]) {
            Ok(()) => {
                ed.first_frame_ms = Some(elapsed_ms());
                mark("nib:first_frame_presented (chrome)");
            }
            Err(e) => eprintln!("blank frame failed: {e}"),
        }
        ed.prev_present = Some(Instant::now());
        // Stage 2: fonts + text atlas.
        ed.sidebar = SidebarSettings::load();
        ed.renderer.init_text();
        ed.text_ready_ms = Some(elapsed_ms());
        mark("nib:text_ready");
        for folder in folders {
            ed.add_folder(folder);
        }
        ed.update_syntax();
        if let Some(path) = ed.tabs.active.path.clone() {
            if let Some(original) = initial_path.filter(|p| *p != path) {
                // Older sessions used the original command-line spelling as the recovery key.
                let recovery = safety::recovery_path(&path);
                if !recovery.exists() {
                    let _ = fs::rename(safety::recovery_path(&original), recovery);
                }
            }
            ed.offer_recovery(&path);
        }
        ed.refresh_title();
        if perf_enabled() {
            if let Some(p) = &ed.tabs.active.path {
                eprintln!("[perf] opened {}", p.display());
            }
        }
        // Debug/bench hook: open the find bar pre-seeded (NIB_FIND=query).
        if let Ok(q) = std::env::var("NIB_FIND") {
            if !q.is_empty() {
                ed.find_open = true;
                ed.find_focused = true;
                ed.find.query = q;
                let caret = ed.primary_head();
                ed.find.restart(&ed.tabs.active.buffer, caret);
            }
        }
        ed
    }

    fn is_modified(&self) -> bool {
        self.tabs.active.is_modified()
    }

    fn display_name(&self) -> String {
        match &self.tabs.active.path {
            Some(p) => p.display().to_string(),
            None => "untitled".to_string(),
        }
    }

    fn refresh_title(&mut self) {
        let modified = self.is_modified();
        self.last_modified_shown = modified;
        let dot = if modified { " ●" } else { "" };
        let root = self.workspace.as_ref().and_then(|tree| {
            self.tabs
                .active
                .path
                .as_deref()
                .and_then(|path| tree.root_for(path))
                .or_else(|| tree.roots().next())
        });
        let dir = self
            .tabs
            .active
            .path
            .as_deref()
            .and_then(|path| {
                self.workspace
                    .as_ref()
                    .and_then(|tree| tree.root_for(path))
                    .or_else(|| path.parent())
            })
            .or(root);
        let changed = dir != self.project_dir.as_deref();
        if changed {
            self.project_dir = dir.map(Path::to_owned);
            self.branch = None;
        }
        let title = if let Some(root) = root {
            let project = root
                .file_name()
                .unwrap_or(root.as_os_str())
                .to_string_lossy();
            format!("{}{dot} — {project} — Nib", self.tabs.active.name())
        } else {
            format!("{}{dot} — Nib", self.tabs.active.name())
        };
        self.window.set_title(&title);
        if changed {
            self.refresh_branch();
        }
    }

    fn scale(&self) -> f32 {
        self.renderer.scale
    }
    fn line_h_px(&self) -> f32 {
        1.8 * self.settings.font_size * self.scale()
    }
    fn tab_bottom(&self) -> f32 {
        (TOP_H + TAB_H) * self.scale()
    }
    fn editor_top(&self) -> f32 {
        self.tab_bottom() + TEXT_PAD * self.scale()
    }

    fn terminal_height(&self) -> f32 {
        let s = self.scale();
        let available = self.renderer.height as f32
            - self.editor_top()
            - (STATUS_H + TEXT_PAD) * s
            - self.search_bar_height();
        if self.terminal_open && available >= (TERMINAL_H + self.minimum_editor_height()) * s {
            (self.terminal.height * s).min(available - self.minimum_editor_height() * s)
        } else {
            0.0
        }
    }

    fn search_top(&self) -> f32 {
        self.renderer.height as f32 - STATUS_H * self.scale() - self.search_bar_height()
    }

    fn editor_bottom(&self) -> f32 {
        self.search_top() - self.terminal_height() - TEXT_PAD * self.scale()
    }

    fn gutter_width(&self) -> f32 {
        let digits = self.tabs.active.buffer.len_lines().max(1).ilog10() + 1;
        (digits + 2) as f32 * self.settings.font_size * 0.6 * self.scale()
    }

    fn text_h_px(&self) -> f32 {
        (self.editor_bottom() - self.editor_top()).max(self.line_h_px())
    }

    fn text_w_px(&self) -> f32 {
        (self.editor_right()
            - self.tree_width()
            - self.gutter_width()
            - (TEXT_PAD * 2.0 + SCROLLBAR_W) * self.scale())
        .max(10.0)
    }

    fn editor_right(&self) -> f32 {
        #[cfg(target_os = "macos")]
        if self.markdown_preview.is_some() {
            return self.markdown_split_x() - 4.0 * self.scale();
        }
        self.split_x().unwrap_or(self.renderer.width as f32)
    }

    fn over_preview_divider(&self, pos: PhysicalPosition<f64>) -> bool {
        #[cfg(target_os = "macos")]
        {
            self.over_markdown_divider(pos)
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = pos;
            false
        }
    }

    fn tree_width(&self) -> f32 {
        if self.sidebar_open {
            (self.sidebar.width * self.scale())
                .min(self.max_tree_width())
                .floor()
        } else {
            0.0
        }
    }

    fn max_tree_width(&self) -> f32 {
        // Let the tree grow with the window while retaining usable editor space.
        let minimum = 320.0;
        #[cfg(target_os = "macos")]
        let minimum = if self.markdown_preview.is_some() {
            640.0
        } else {
            minimum
        };
        (self.renderer.width as f32 - minimum * self.scale()).max(0.0)
    }
    fn tree_row_h(&self) -> f32 {
        (TREE_ROW_H + self.sidebar.font_size - DEFAULT_TREE_FONT_SIZE) * self.scale()
    }
    fn tree_top(&self) -> f32 {
        self.tab_bottom() + 4.0 * self.scale()
    }
    fn tree_visible_rows(&self) -> usize {
        let height = self.renderer.height as f32 - STATUS_H * self.scale() - self.tree_top();
        (height / self.tree_row_h()).floor().max(1.0) as usize
    }
    fn tree_icon_x(&self, depth: usize) -> f32 {
        let s = self.scale();
        let max_indent = (self.tree_width() / s - 80.0).max(0.0);
        (12.0 + (depth as f32 * 14.0).min(max_indent)) * s
    }

    fn tab_layout(&self) -> (usize, f32, bool) {
        let available = (self.renderer.width as f32 - self.tree_width()) / self.scale();
        let overflow = self.tabs.len() as f32 * 104.0 > available - TAB_BUTTON_W;
        let buttons = if overflow { 3.0 } else { 1.0 };
        let space = (available - buttons * TAB_BUTTON_W).max(104.0);
        let count = ((space / 104.0).floor() as usize).min(self.tabs.len());
        (
            count,
            (space / count as f32).min(140.0) * self.scale(),
            overflow,
        )
    }

    fn reveal_active_tab(&mut self) {
        let (count, _, _) = self.tab_layout();
        self.first_tab = self.first_tab.clamp(
            self.tabs.index.saturating_sub(count - 1),
            self.tabs.index.min(self.tabs.len() - count),
        );
    }

    fn in_code_view(&self, pos: PhysicalPosition<f64>) -> bool {
        let scale = self.scale();
        (f64::from(self.editor_top())..f64::from(self.editor_bottom())).contains(&pos.y)
            && (f64::from(self.tree_width())..f64::from(self.editor_right() - SCROLLBAR_W * scale))
                .contains(&pos.x)
    }

    fn first_line(&self) -> usize {
        line_at_y(self.tabs.active.scroll_px, 0.0, self.line_h_px())
            .min(self.tabs.active.buffer.len_lines() - 1)
    }
    fn visible_count(&self) -> usize {
        (self.text_h_px() / self.line_h_px()).ceil() as usize + 2
    }

    fn make_ui_buffer(fs: &mut FontSystem, text: &str, s: f32) -> CbBuffer {
        Self::make_ui_buffer_at_size(fs, text, UI_FONT, s)
    }
    fn make_ui_buffer_at_size(fs: &mut FontSystem, text: &str, size: f32, s: f32) -> CbBuffer {
        Self::make_label_buffer(fs, text, size, s, Weight::NORMAL)
    }
    fn make_label_buffer(
        fs: &mut FontSystem,
        text: &str,
        size: f32,
        s: f32,
        weight: Weight,
    ) -> CbBuffer {
        let line_h = LINE_H.max(size) * s;
        let mut buffer = CbBuffer::new(fs, Metrics::new(size * s, line_h));
        buffer.set_size(fs, Some(100_000.0), Some(line_h));
        buffer.set_wrap(fs, Wrap::None);
        buffer.set_text(
            fs,
            text,
            &Attrs::new().family(Family::SansSerif).weight(weight),
            Shaping::Advanced,
            None,
        );
        buffer.shape_until_scroll(fs, false);
        buffer
    }

    fn shape_line(
        fs: &mut FontSystem,
        text: &str,
        font_size: f32,
        line_height: f32,
        syntax: Option<syntax::Language>,
        theme: Theme,
    ) -> CbBuffer {
        Self::shape_source_line(fs, text, font_size, line_height, syntax, theme, 8)
    }

    fn shape_source_line(
        fs: &mut FontSystem,
        text: &str,
        font_size: f32,
        line_height: f32,
        syntax: Option<syntax::Language>,
        theme: Theme,
        tab_width: u16,
    ) -> CbBuffer {
        let mut b = CbBuffer::new(fs, Metrics::new(font_size, line_height));
        b.set_tab_width(fs, tab_width);
        b.set_size(fs, Some(100_000.0), Some(line_height));
        b.set_wrap(fs, Wrap::None);
        let attrs = Attrs::new().family(Family::Monospace);
        if let Some(syntax) = syntax.filter(|_| !text.is_empty() && text.len() <= MAX_SYNTAX_LINE) {
            let spans = syntax::spans(text, syntax, theme);
            if spans.len() == 1 && spans[0].1.is_none() {
                b.set_text(fs, text, &attrs, Shaping::Advanced, None);
            } else {
                b.set_rich_text(
                    fs,
                    spans.into_iter().map(|(text, color)| {
                        (
                            text,
                            color.map_or_else(|| attrs.clone(), |c| attrs.clone().color(c)),
                        )
                    }),
                    &attrs,
                    Shaping::Advanced,
                    None,
                );
            }
        } else {
            b.set_text(fs, text, &attrs, Shaping::Advanced, None);
        }
        b.shape_until_scroll(fs, false);
        b
    }

    fn ensure_shaped(&mut self, line: usize) {
        if self.cache.get(line).is_some() || self.renderer.font_system.is_none() {
            return;
        }
        let Some((st, en)) = self.tabs.active.buffer.line_content_range(line) else {
            return;
        };
        let text = self.tabs.active.buffer.slice(st, en);
        let font_size = self.settings.font_size * self.scale();
        let line_height = self.line_h_px();
        let fs = self.renderer.font_system.as_mut().unwrap();
        let buffer = Self::shape_source_line(
            fs,
            &text,
            font_size,
            line_height,
            self.syntax,
            self.settings.theme,
            self.tabs.active.indent.tab_width as u16,
        );
        self.cache.insert(line, buffer);
    }

    fn update_syntax(&mut self) {
        self.cancel_definition();
        self.reload_indentation();
        self.syntax = if self.tabs.active.read_only {
            None
        } else {
            self.tabs
                .active
                .path
                .as_deref()
                .and_then(syntax::Language::for_path)
        };
        self.cache.clear();
        #[cfg(target_os = "macos")]
        self.schedule_markdown_preview();
    }

    fn x_for_offset(&self, line: usize, byte_offset: usize) -> f32 {
        let Some(entry) = self.cache.get(line) else {
            return 0.0;
        };
        let Some((ls, _)) = self.tabs.active.buffer.line_content_range(line) else {
            return 0.0;
        };
        let rel = byte_offset.saturating_sub(ls);
        let mut last_end = 0.0f32;
        for run in entry.layout_runs() {
            for g in run.glyphs {
                if rel <= g.start {
                    return g.x;
                }
                if rel < g.end {
                    let frac = (rel - g.start) as f32 / ((g.end - g.start) as f32).max(1.0);
                    return g.x + frac * g.w;
                }
                last_end = g.x + g.w;
            }
        }
        last_end
    }

    fn offset_for_x(&self, line: usize, x_rel: f32) -> usize {
        let Some((ls, le)) = self.tabs.active.buffer.line_content_range(line) else {
            return 0;
        };
        let Some(entry) = self.cache.get(line) else {
            return ls;
        };
        for run in entry.layout_runs() {
            for g in run.glyphs {
                if x_rel < g.x + g.w {
                    let frac = if g.w > 0.0 {
                        ((x_rel - g.x) / g.w).clamp(0.0, 1.0)
                    } else {
                        0.0
                    };
                    let rel = g.start + (frac * (g.end - g.start) as f32) as usize;
                    return (ls + rel).min(le);
                }
            }
        }
        le
    }

    fn buffer_width(b: &CbBuffer) -> f32 {
        let mut w = 0.0f32;
        for run in b.layout_runs() {
            for g in run.glyphs {
                w = w.max(g.x + g.w);
            }
        }
        w
    }

    fn consume_dirty(&mut self) {
        if let Some(from) = self.tabs.active.buffer.take_dirty_from_line() {
            self.cache.invalidate_from(from);
        }
    }

    fn ensure_cursor_visible(&mut self) {
        let Some(sel) = self.tabs.active.buffer.selections().first().copied() else {
            return;
        };
        self.ensure_head_visible(sel.head);
    }

    fn ensure_head_visible(&mut self, head: usize) {
        let line_h = self.line_h_px();
        let (line, _) = self.tabs.active.buffer.offset_to_line_col(head);
        let line_top = line as f32 * line_h;
        if line_top < self.tabs.active.scroll_px {
            self.tabs.active.scroll_px = line_top;
        } else if line_top + line_h > self.tabs.active.scroll_px + self.text_h_px() {
            self.tabs.active.scroll_px = line_top + line_h - self.text_h_px();
        }
        self.ensure_shaped(line);
        let x = self.x_for_offset(line, head);
        let vw = self.text_w_px();
        if x < self.tabs.active.scroll_x_px {
            self.tabs.active.scroll_x_px = x;
        } else if x - self.tabs.active.scroll_x_px > vw {
            self.tabs.active.scroll_x_px = x - vw + 30.0 * self.scale();
        }
        if self.tabs.active.scroll_x_px < 0.0 {
            self.tabs.active.scroll_x_px = 0.0;
        }
        self.clamp_scroll();
    }

    fn clamp_scroll(&mut self) {
        let total_h = self.tabs.active.buffer.len_lines() as f32 * self.line_h_px();
        let max_scroll = (total_h - self.text_h_px()).max(0.0);
        self.tabs.active.scroll_px = self.tabs.active.scroll_px.clamp(0.0, max_scroll);
    }

    fn post_edit(&mut self) {
        self.cancel_definition();
        #[cfg(target_os = "macos")]
        self.schedule_markdown_preview();
        self.preedit.clear();
        self.preedit_cache = None;
        self.consume_dirty();
        if self.find_open && !self.find_focused {
            self.refresh_find_after_edit();
        }
        self.tabs.active.last_edit = Instant::now();
        self.blink_on = true;
        self.last_blink = Instant::now();
        self.ensure_cursor_visible();
        if self.is_modified() != self.last_modified_shown {
            if !self.is_modified() {
                self.tabs.active.clear_recovery();
            }
            self.refresh_title();
        }
        self.window.request_redraw();
    }

    fn do_save(&mut self) {
        if self.tabs.active.read_only {
            self.window.request_redraw();
            return;
        }
        if let Some(p) = self
            .tabs
            .active
            .path
            .clone()
            .or_else(|| rfd::FileDialog::new().set_parent(&*self.window).save_file())
        {
            let p = std::path::absolute(&p).unwrap_or(p);
            if self.tabs.active.path.is_none() && self.tab_for_path(&p).is_some() {
                self.tabs.active.status_error =
                    Some("That file is already open in another tab.".into());
                self.window.request_redraw();
                return;
            }
            if self.tabs.active.file_stamp != safety::file_stamp(&p).ok() {
                let overwrite = rfd::MessageDialog::new()
                    .set_parent(&*self.window)
                    .set_title("File changed on disk")
                    .set_description("Overwrite the external changes with this buffer?")
                    .set_buttons(rfd::MessageButtons::YesNo)
                    .show()
                    == rfd::MessageDialogResult::Yes;
                if !overwrite {
                    self.tabs.active.status_error = Some(
                        "Save canceled. Use File → Reload from Disk… to load the disk version."
                            .into(),
                    );
                    self.window.request_redraw();
                    return;
                }
            }
            match safety::atomic_save(&self.tabs.active.buffer, &p) {
                Ok(()) => {
                    self.tabs.active.clear_recovery();
                    self.tabs.active.draft_recovery = None;
                    let first_save = self.tabs.active.path.is_none();
                    self.tabs.active.path = Some(p.clone());
                    if first_save {
                        self.update_syntax();
                        self.ensure_cursor_visible();
                    }
                    self.tabs.active.saved_revision = self.tabs.active.buffer.revision();
                    self.tabs.active.file_stamp = safety::file_stamp(&p).ok();
                    self.tabs.active.status_error = None;
                    self.save_session();
                    if first_save
                        && self
                            .workspace
                            .as_ref()
                            .is_some_and(|tree| tree.root_for(&p).is_some())
                    {
                        self.refresh_tree(None);
                    }
                    self.refresh_git_gutter();
                    mark("nib:saved");
                }
                Err(e) => self.tabs.active.status_error = Some(format!("save failed: {e}")),
            }
        }
        self.refresh_title();
        self.window.request_redraw();
    }

    fn restore_position(&mut self) {
        let Some(position) = self
            .session
            .borrow()
            .recent
            .iter()
            .find(|(path, _)| self.tabs.active.path.as_ref() == Some(path))
            .map(|(_, position)| *position)
        else {
            return;
        };
        self.tabs
            .active
            .buffer
            .set_selection(position.caret, position.caret);
        // Session offsets use default-size pixels so later zoom changes preserve the view.
        let zoom = self.settings.font_size / DEFAULT_FONT_SIZE;
        self.tabs.active.scroll_px = position.y * zoom;
        self.tabs.active.scroll_x_px = position.x * zoom;
        self.clamp_scroll();
    }

    fn do_open(&mut self) {
        if let Some(p) = rfd::FileDialog::new().set_parent(&*self.window).pick_file() {
            self.load_path(&p);
        }
        self.window.request_redraw();
    }

    fn toggle_recent_picker(&mut self) {
        self.toolbar_menu = None;
        self.quick_open = None;
        self.recent_picker = if self.recent_picker.is_some() {
            None
        } else {
            Some(RecentPicker {
                paths: self
                    .session
                    .borrow()
                    .recent
                    .iter()
                    .filter(|(path, _)| {
                        self.tabs.active.path.as_ref() != Some(path) && path.is_file()
                    })
                    .map(|(path, _)| path.clone())
                    .collect(),
                selected: 0,
            })
        };
        self.menu_cache.clear();
        self.preedit.clear();
        self.window.request_redraw();
    }

    fn toggle_quick_open(&mut self, mode: SearchMode) {
        self.toolbar_menu = None;
        self.recent_picker = None;
        if mode == SearchMode::Text {
            self.close_find();
        }
        self.quick_open = if self.quick_open.as_ref().is_some_and(|picker| {
            picker.mode == mode || (mode == SearchMode::Commands && picker.searching_commands())
        }) {
            None
        } else {
            let proxy = self.event_proxy.clone();
            let id = self.window.id();
            let ready = move || {
                let _ = proxy.send_event(Wake::QuickOpenReady(id));
            };
            Some(match mode {
                SearchMode::Commands => QuickOpen::commands(ToolbarMenu::commands()),
                SearchMode::Items => unreachable!(),
                SearchMode::Files => {
                    let roots = self.workspace_roots();
                    let session = self.session.borrow();
                    let recent = session
                        .recent
                        .iter()
                        .filter(|(path, _)| path.is_file())
                        .map(|(path, _)| path.clone());
                    let mut picker = QuickOpen::new(roots, recent, ready);
                    picker.set_commands(ToolbarMenu::commands());
                    picker
                }
                SearchMode::Functions | SearchMode::Text => {
                    let roots = self.workspace_roots();
                    let open: Vec<_> = (0..self.tabs.len())
                        .filter_map(|index| {
                            let doc = self.tabs.get(index);
                            let path = doc.path.as_ref()?;
                            if !roots.is_empty() && !roots.iter().any(|root| path.starts_with(root))
                            {
                                return None;
                            }
                            if mode == SearchMode::Functions {
                                syntax::Language::for_path(path)
                                    .filter(|lang| definition::supports(*lang))?;
                            }
                            let source = (!doc.read_only
                                && doc.buffer.len_bytes() <= definition::MAX_SOURCE_BYTES)
                                .then(|| doc.buffer.rope().clone());
                            Some((path.clone(), source))
                        })
                        .collect();
                    let snapshot = move || {
                        open.into_iter()
                            .map(|(path, source)| (path, source.map(|rope| rope.to_string())))
                            .collect()
                    };
                    if mode == SearchMode::Text {
                        QuickOpen::text(roots, snapshot, ready)
                    } else {
                        QuickOpen::functions(roots, snapshot, ready)
                    }
                }
            })
        };
        self.menu_cache.clear();
        self.preedit.clear();
        self.window.request_redraw();
    }

    fn menu_dimensions(&self) -> (f32, usize) {
        if let Some(picker) = &self.quick_open {
            (620.0, 1 + picker.visible_results().len().max(1))
        } else if let Some(picker) = &self.recent_picker {
            (620.0, picker.paths.len().max(1))
        } else if let Some(menu) = self.toolbar_menu {
            (MENU_WIDTH, menu.actions().len())
        } else {
            (0.0, 0)
        }
    }

    fn menu_row_height(&self, rows: usize) -> f32 {
        let s = self.scale();
        let available = self.renderer.height as f32 - (TOP_H + 4.0) * s;
        (MENU_ROW_H * s).min(available / rows.max(1) as f32)
    }

    fn menu_size(&self) -> (f32, f32) {
        let (width, rows) = self.menu_dimensions();
        (
            (width * self.scale()).min(self.renderer.width as f32),
            rows as f32 * self.menu_row_height(rows),
        )
    }

    fn choose_recent(&mut self, index: usize) {
        let path = self
            .recent_picker
            .take()
            .and_then(|picker| picker.paths.get(index).cloned());
        self.choose_path(path);
    }

    fn choose_quick(&mut self, index: usize) {
        let Some(result) = self
            .quick_open
            .as_ref()
            .and_then(|picker| picker.results.get(index))
            .cloned()
        else {
            return;
        };
        self.quick_open = None;
        if let Some(item) = result.item {
            self.menu_cache.clear();
            return self.choose_code_item(item);
        }
        if let Some(command) = result.command {
            self.menu_cache.clear();
            self.run_action(command);
            return;
        }
        if let Some((found, text)) = result.text_match {
            if self.load_path(&result.path) {
                let buffer = &mut self.tabs.active.buffer;
                if found.end <= buffer.len_bytes() && buffer.slice(found.start, found.end) == text {
                    buffer.set_selection(found.start, found.end);
                    self.tabs.active.status_error = None;
                    self.after_cursor_move();
                } else {
                    self.tabs.active.status_error =
                        Some("Search result moved. Search again.".into());
                }
            }
            self.menu_cache.clear();
            self.window.request_redraw();
        } else if let Some(function) = result.function {
            if result.path.is_dir() {
                self.tabs.active.status_error =
                    Some(format!("Function {} moved. Search again.", function.name));
            } else if self.load_path(&result.path) {
                let buffer = &mut self.tabs.active.buffer;
                if buffer.slice(function.offset, function.offset + function.name.len())
                    == function.name
                {
                    buffer.set_selection(function.offset, function.offset);
                    self.tabs.active.status_error = None;
                    self.after_cursor_move();
                } else {
                    self.tabs.active.status_error =
                        Some(format!("Function {} moved. Search again.", function.name));
                }
            }
            self.menu_cache.clear();
            self.window.request_redraw();
        } else {
            self.choose_path(Some(result.path));
        }
    }

    fn choose_path(&mut self, path: Option<PathBuf>) {
        if let Some(path) = path {
            self.load_path(&path);
        }
        self.menu_cache.clear();
        self.window.request_redraw();
    }

    fn toggle_sidebar(&mut self) {
        self.close_menus();
        self.sidebar_open = !self.sidebar_open;
        self.reveal_active_tab();
        self.ensure_cursor_visible();
        self.window.request_redraw();
    }

    fn set_editor_font_size(&mut self, size: f32) {
        let size = size.clamp(MIN_FONT_SIZE, MAX_FONT_SIZE);
        if !self.apply_editor_font_size(size) {
            return;
        }
        if let Err(err) = self.settings.save() {
            self.tabs.active.status_error = Some(format!("Could not save text size: {err}"));
        }
    }

    fn apply_editor_font_size(&mut self, size: f32) -> bool {
        let previous = self.settings.font_size;
        if size == previous {
            return false;
        }
        self.settings.font_size = size;
        self.chrome_cache.remove(&LabelStyle::LineNumber);
        // Keep the same part of each document in view as glyphs and rows resize.
        let zoom = size / previous;
        for index in 0..self.tabs.len() {
            let tab = self.tabs.get_mut(index);
            tab.scroll_px *= zoom;
            tab.scroll_x_px *= zoom;
        }
        self.cache.clear();
        self.preedit_cache = None;
        self.clamp_scroll();
        self.window.request_redraw();
        true
    }

    fn apply_theme(&mut self, theme: Theme) {
        if self.settings.theme == theme {
            return;
        }
        self.settings.theme = theme;
        self.palette = Palette::new(theme);
        self.cache.clear();
        self.menu_cache.clear();
        #[cfg(target_os = "macos")]
        self.schedule_markdown_preview();
        self.window.set_theme(Some(window_theme(theme)));
        self.window.request_redraw();
    }

    fn click_chrome(&mut self, pos: PhysicalPosition<f64>) -> bool {
        let s = self.scale();
        let x = pos.x as f32;
        let y = pos.y as f32;
        let w = self.renderer.width as f32;
        let top = TOP_H * s;
        if y < top {
            match self.toolbar_control_at(x) {
                Some(chrome::ToolbarControl::Menu(menu)) => self.toggle_toolbar_menu(menu),
                Some(chrome::ToolbarControl::Sidebar) => self.toggle_sidebar(),
                Some(chrome::ToolbarControl::QuickOpen) => {
                    self.toggle_quick_open(SearchMode::Files)
                }
                Some(chrome::ToolbarControl::Find) => {
                    self.close_menus();
                    self.toggle_find();
                }
                None => self.close_menus(),
            }
            self.window.request_redraw();
            return true;
        }
        let (menu_w, menu_h) = self.menu_size();
        if menu_h > 0.0 {
            let left = self.menu_left(menu_w);
            if (left..left + menu_w).contains(&x) && y < top + menu_h {
                let index = ((y - top) / self.menu_row_height(self.menu_dimensions().1)) as usize;
                if let Some(picker) = &self.quick_open {
                    if index > 0 {
                        self.choose_quick(picker.visible_start() + index - 1);
                    }
                } else if self.recent_picker.is_some() {
                    self.choose_recent(index);
                } else {
                    self.choose_toolbar_action(index);
                }
            } else {
                self.close_menus();
            }
            self.window.request_redraw();
            return true;
        }
        if y < self.tab_bottom() {
            let tree_w = self.tree_width();
            let button = TAB_BUTTON_W * s;
            let (count, _, overflow) = self.tab_layout();
            self.layout_visible_tabs();
            if x < tree_w {
                self.pick_folder(false);
            } else if x >= w - button {
                self.new_file();
            } else if overflow && x >= w - button * 3.0 {
                if x < w - button * 2.0 {
                    self.first_tab = self.first_tab.saturating_sub(1);
                } else {
                    self.first_tab = (self.first_tab + 1).min(self.tabs.len() - count);
                }
            } else if let Some((slot, (_, bounds))) = self
                .visible_tabs
                .iter()
                .take(count)
                .enumerate()
                .find(|(_, (_, bounds))| bounds.contains(x, y))
            {
                let index = self.first_tab + slot;
                if x >= bounds.x + bounds.w - 18.0 * s {
                    self.close_tab(index);
                } else {
                    self.activate_tab(index);
                }
            }
            self.window.request_redraw();
            return true;
        }
        if self.click_terminal(pos) {
            return true;
        }
        if self.menu_size().1 == 0.0
            && self.split_x().is_some_and(|split| x >= split)
            && y >= self.editor_top()
            && y < self.editor_bottom()
        {
            self.swap_split();
            return true;
        }
        if self.in_code_view(pos) {
            self.find_focused = false;
            self.find_return = None;
            if self.goto.take().is_some() {
                self.clamp_scroll();
            }
            self.terminal.focused = false;
            self.terminal.clear_selection();
            self.preedit.clear();
        }
        if self.click_welcome(x, y) {
            return true;
        }
        if self.in_tree(pos) {
            return false;
        }
        if y >= self.editor_bottom() {
            let status_top = self.renderer.height as f32 - STATUS_H * s;
            if y >= status_top {
                if self.goto.is_none() && self.status_position.contains(&x) {
                    self.open_goto();
                }
            } else if self.find_open {
                self.click_find_bar(x, y);
            }
            return true;
        }
        false
    }

    fn close_menus(&mut self) {
        self.tree_menu = None;
        self.toolbar_menu = None;
        self.recent_picker = None;
        self.quick_open = None;
    }

    fn toggle_toolbar_menu(&mut self, menu: ToolbarMenu) {
        let open = self.toolbar_menu != Some(menu);
        self.close_menus();
        self.toolbar_menu = open.then_some(menu);
        self.toolbar_menu_row = 0;
        self.menu_cache.clear();
        self.preedit.clear();
    }

    fn toggle_find(&mut self) {
        if self.find_open {
            self.close_find();
        } else {
            self.open_find(false);
        }
    }

    fn clipboard(&mut self) -> Result<&mut arboard::Clipboard, arboard::Error> {
        if self.clipboard.is_none() {
            self.clipboard = Some(arboard::Clipboard::new()?);
        }
        Ok(self.clipboard.as_mut().unwrap())
    }

    fn copy_selection(&mut self, cut: bool) {
        let text = self
            .tabs
            .active
            .buffer
            .selections()
            .iter()
            .filter(|selection| !selection.is_caret())
            .map(|selection| {
                self.tabs
                    .active
                    .buffer
                    .slice(selection.start(), selection.end())
            })
            .collect::<Vec<_>>()
            .join(self.tabs.active.buffer.new_line_terminator());
        if text.is_empty() {
            return;
        }
        match self
            .clipboard()
            .and_then(|clipboard| clipboard.set_text(text))
        {
            Ok(()) if cut && !self.tabs.active.read_only => {
                self.tabs.active.buffer.delete_selection();
                self.post_edit();
            }
            Ok(()) => {}
            Err(error) => self.clipboard_error(error),
        }
    }

    fn paste(&mut self) {
        let text = match self.clipboard().and_then(arboard::Clipboard::get_text) {
            Ok(text) => text,
            Err(arboard::Error::ContentNotAvailable) => return,
            Err(error) => return self.clipboard_error(error),
        };
        if self.terminal_active() {
            self.paste_terminal(&text);
            return;
        }
        if self.insert_code_prompt(&text) {
            self.window.request_redraw();
            return;
        }
        if let Some(picker) = &mut self.quick_open {
            picker.insert_text(&text);
            self.menu_cache.clear();
        } else if self.find_focused {
            self.insert_find_text(&text);
        } else if !self.tabs.active.read_only && self.goto.is_none() {
            self.tabs.active.buffer.insert_str(&text);
            self.post_edit();
        }
        self.window.request_redraw();
    }

    fn clipboard_error(&mut self, error: arboard::Error) {
        self.tabs.active.status_error = Some(format!("Clipboard: {error}"));
        self.window.request_redraw();
    }

    fn confirm_leave_document(&mut self) -> bool {
        if !self.is_modified() {
            return true;
        }
        let result = rfd::MessageDialog::new()
            .set_parent(&*self.window)
            .set_title("Unsaved changes")
            .set_description(format!("Save changes to {}?", self.display_name()))
            .set_buttons(rfd::MessageButtons::YesNoCancelCustom(
                "Save".into(),
                "Discard".into(),
                "Cancel".into(),
            ))
            .show();
        use rfd::MessageDialogResult::{Custom, No, Yes};
        if result == Yes || matches!(&result, Custom(label) if label == "Save") {
            self.do_save();
            return !self.is_modified();
        }
        result == No || matches!(&result, Custom(label) if label == "Discard")
    }

    fn park_document(&mut self) {
        self.cancel_definition();
        self.remember_position();
        self.save_recovery();
    }

    fn reset_document_ui(&mut self) {
        self.terminal.focused = false;
        self.update_syntax();
        self.refresh_git_gutter();
        self.find_open = false;
        self.find_focused = false;
        self.find = FindState::new();
        self.find_return = None;
        self.goto = None;
        self.preedit.clear();
        self.preedit_cache = None;
        self.close_menus();
        self.mouse_down = false;
        self.text_click = None;
        self.mouse_selection = None;
        self.scrollbar_drag = None;
        self.column_anchor = None;
        self.blink_on = true;
        self.last_blink = Instant::now();
        self.reveal_active_tab();
        self.clamp_scroll();
        self.refresh_title();
        self.window.request_redraw();
    }

    fn activate_tab(&mut self, index: usize) {
        self.terminal.focused = false;
        self.preedit.clear();
        if index == self.tabs.index || index >= self.tabs.len() {
            return;
        }
        self.adjust_split_before_tab_change(index);
        self.park_document();
        self.tabs.select(index);
        self.reset_document_ui();
        self.check_external_change();
        self.save_session();
    }

    fn add_tab(&mut self, document: Document, reuse_blank: bool) {
        self.park_document();
        self.tabs.open(document, reuse_blank);
        self.reset_document_ui();
    }

    fn new_file(&mut self) {
        self.add_tab(Document::blank(), false);
        self.save_session();
    }

    fn close_tab(&mut self, index: usize) {
        self.cancel_definition();
        if index != self.tabs.index && !self.tabs.get(index).is_modified() {
            self.close_split_for_tab(index);
            self.tabs.remove(index);
            self.drop_invalid_split();
            self.reveal_active_tab();
            self.window.request_redraw();
            return;
        }
        self.activate_tab(index);
        if !self.confirm_leave_document() {
            return;
        }
        self.tabs.active.clear_recovery();
        self.remember_position();
        self.close_split_for_tab(index);
        self.tabs.remove(index);
        self.drop_invalid_split();
        self.reset_document_ui();
        self.check_external_change();
        self.save_session();
    }

    fn confirm_close(&mut self) -> bool {
        let active = self.tabs.index;
        for index in std::iter::once(active).chain((0..self.tabs.len()).filter(|&i| i != active)) {
            if self.tabs.get(index).is_modified() {
                self.activate_tab(index);
                if !self.confirm_leave_document() {
                    return false;
                }
            }
        }
        self.activate_tab(active);
        true
    }

    fn finish_close(&mut self) {
        for index in 0..self.tabs.len() {
            self.tabs.get_mut(index).clear_recovery();
        }
    }

    fn new_window(&self, folder: Option<PathBuf>) {
        let _ = self
            .event_proxy
            .send_event(Wake::NewWindow(self.window.id(), folder));
    }

    fn close_window(&self) {
        let _ = self
            .event_proxy
            .send_event(Wake::CloseWindow(self.window.id()));
    }

    fn pick_folder(&mut self, new_window: bool) {
        let dialog = rfd::FileDialog::new()
            .set_parent(&*self.window)
            .set_title(if new_window {
                "Open Folder in New Window"
            } else {
                "Open Folder"
            });
        if let Some(path) = dialog.pick_folder() {
            if new_window {
                self.new_window(Some(path));
            } else if self.add_folder(path) {
                self.save_session();
            }
        }
    }

    fn workspace_roots(&self) -> Vec<PathBuf> {
        self.workspace
            .iter()
            .flat_map(Workspace::roots)
            .map(Path::to_path_buf)
            .collect()
    }

    fn add_folder(&mut self, path: PathBuf) -> bool {
        self.cancel_definition();
        let path = std::path::absolute(&path).unwrap_or(path);
        let result = if let Some(tree) = &mut self.workspace {
            tree.add(path)
        } else {
            Workspace::open(path).map(|tree| self.workspace = Some(tree))
        };
        if let Err(err) = result {
            self.tabs.active.status_error = Some(format!("could not open workspace: {err}"));
            self.window.request_redraw();
            return false;
        }
        self.tabs.active.status_error = None;
        self.tree_menu = None;
        self.sidebar_open = true;
        self.reveal_active_tab();
        self.tree_cache.clear();
        self.ensure_cursor_visible();
        self.refresh_title();
        self.window.request_redraw();
        true
    }

    fn click_tree(&mut self, pos: PhysicalPosition<f64>) -> bool {
        if !self.in_tree(pos) {
            return false;
        }
        let visible = self.tree_visible_rows();
        let (Some(index), Some(tree)) = (self.tree_row_at(pos), &mut self.workspace) else {
            return true;
        };
        if let Some(row) = tree.rows.get(index) {
            if row.directory {
                if let Err(err) = tree.toggle(index) {
                    self.tabs.active.status_error = Some(format!("could not expand folder: {err}"));
                }
                tree.scroll(0.0, visible);
                self.tree_cache.clear();
            } else if self.tabs.active.path.as_ref() != Some(&row.path) {
                let path = row.path.clone();
                self.load_path(&path);
            }
        }
        self.window.request_redraw();
        true
    }

    fn load_path(&mut self, p: &Path) -> bool {
        let p = std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf());
        if p.is_dir() {
            let opened = self.add_folder(p);
            if opened {
                self.save_session();
            }
            return opened;
        }
        if let Some(index) = self.tab_for_path(&p) {
            self.activate_tab(index);
            return true;
        }
        match open_document(&p) {
            Ok((buffer, read_only, status)) => {
                let document = Document::new(
                    buffer,
                    Some(p.clone()),
                    read_only,
                    status.map(str::to_string),
                );
                self.add_tab(document, true);
                if !read_only {
                    self.offer_recovery(&p);
                }
                self.restore_position();
                self.refresh_title();
                self.save_session();
                mark("nib:opened");
                if perf_enabled() {
                    eprintln!("[perf] opened {}", p.display());
                }
                true
            }
            Err(e) => {
                self.tabs.active.status_error = Some(format!("Open failed: {e}"));
                self.window.request_redraw();
                false
            }
        }
    }

    fn tab_for_path(&self, path: &Path) -> Option<usize> {
        let canonical = fs::canonicalize(path).ok();
        (0..self.tabs.len()).find(|&index| {
            self.tabs.get(index).path.as_deref().is_some_and(|open| {
                open == path
                    || canonical
                        .as_ref()
                        .is_some_and(|path| fs::canonicalize(open).is_ok_and(|open| &open == path))
            })
        })
    }

    fn reload_from_disk(&mut self) {
        let Some(path) = self.tabs.active.path.clone() else {
            self.tabs.active.status_error = Some("Save this tab before reloading it.".into());
            self.window.request_redraw();
            return;
        };
        if self.is_modified()
            && rfd::MessageDialog::new()
                .set_parent(&*self.window)
                .set_title("Reload from Disk?")
                .set_description(format!(
                    "Discard unsaved edits to {} and reload it from disk?",
                    self.tabs.active.name()
                ))
                .set_buttons(rfd::MessageButtons::YesNo)
                .show()
                != rfd::MessageDialogResult::Yes
        {
            return;
        }
        let result = safety::file_stamp(&path).and_then(|stamp| self.reload_document(&path, stamp));
        if let Err(err) = result {
            self.tabs.active.status_error = Some(format!("Reload failed: {err}"));
        } else {
            self.save_session();
        }
        self.window.request_redraw();
    }

    fn reload_document(&mut self, path: &Path, stamp: safety::FileStamp) -> std::io::Result<()> {
        self.tabs.active.reload(path, stamp)?;
        self.find_return = None;
        if self.find_open {
            self.refresh_find_after_edit();
        }
        self.update_syntax();
        self.clamp_scroll();
        self.refresh_title();
        Ok(())
    }

    fn check_external_change(&mut self) {
        let Some(path) = self.tabs.active.path.clone() else {
            return;
        };
        let Ok(current) = safety::file_stamp(&path) else {
            if self.tabs.active.file_stamp.is_some() {
                self.tabs.active.status_error = Some("File is no longer available on disk.".into());
                self.window.request_redraw();
            }
            return;
        };
        if Some(current) == self.tabs.active.file_stamp {
            return;
        }
        if self.is_modified() {
            self.tabs.active.status_error =
                Some("File changed on disk. Use File → Reload from Disk… to load it.".into());
        } else if let Err(err) = self.reload_document(&path, current) {
            self.tabs.active.status_error = Some(format!("External reload failed: {err}"));
        }
        self.window.request_redraw();
    }

    fn offer_recovery(&mut self, path: &Path) {
        let Some(recovery) = safety::NamedRecovery::claim(safety::recovery_path(path)) else {
            return;
        };
        if !fs::symlink_metadata(recovery.path()).is_ok_and(|meta| meta.is_file()) {
            return;
        }
        // A newer disk timestamp is not evidence that the unsaved snapshot was
        // saved or superseded: Git, another editor, or sync can change the file.
        let choice = rfd::MessageDialog::new()
            .set_parent(&*self.window)
            .set_title("Recovered changes")
            .set_description(format!(
                "Unsaved recovery exists for {}. Open a separate recovered copy? The disk file will stay unchanged.",
                path.display()
            ))
            .set_buttons(rfd::MessageButtons::YesNoCancelCustom(
                "Recover Copy".into(),
                "Discard Snapshot".into(),
                "Keep for Later".into(),
            ))
            .show();
        use rfd::MessageDialogResult::{Custom, No, Yes};
        if choice == Yes || matches!(&choice, Custom(label) if label == "Recover Copy") {
            let result = recover_named_copy(recovery.path(), path, new_draft_path());
            match result {
                Ok(draft) => self.add_tab(draft, false),
                Err(err) => {
                    self.tabs.active.status_error =
                        Some(format!("Recovery kept on disk; could not open copy: {err}"));
                    self.window.request_redraw();
                }
            }
        } else if choice == No || matches!(&choice, Custom(label) if label == "Discard Snapshot") {
            if let Err(err) = fs::remove_file(recovery.path()) {
                self.tabs.active.status_error = Some(format!("Could not discard recovery: {err}"));
            }
        }
    }

    fn offer_untitled_recovery(&mut self) {
        let recovery = safety::recovery_path(Path::new("untitled"));
        if !recovery.exists() {
            return;
        }
        if rfd::MessageDialog::new()
            .set_parent(&*self.window)
            .set_title("Recovered changes")
            .set_description("Keep recovered changes from the previous untitled file?")
            .set_buttons(rfd::MessageButtons::YesNo)
            .show()
            == rfd::MessageDialogResult::Yes
        {
            if let Ok(buffer) = Buffer::open_path(&recovery) {
                self.tabs.active.buffer = buffer;
                self.tabs.active.saved_revision = usize::MAX;
                self.tabs.active.recovery_revision = Some(self.tabs.active.buffer.revision());
                self.tabs.active.draft_recovery = Some(recovery);
                self.tabs.active.status_error =
                    Some("recovered untitled changes; save to keep them".into());
            }
        } else {
            let _ = fs::remove_file(recovery);
        }
    }

    fn restore_drafts(&mut self) {
        let Ok(entries) = fs::read_dir(safety::support_dir().join("drafts")) else {
            return;
        };
        let mut paths: Vec<_> = entries
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| path.extension().is_some_and(|ext| ext == "txt"))
            // Recover Copy can already open a persisted draft before the
            // startup draft scan runs; never offer or open it a second time.
            .filter(|path| {
                !(0..self.tabs.len())
                    .any(|index| self.tabs.get(index).recovery_path().as_ref() == Some(path))
            })
            .collect();
        paths.sort();
        if paths.is_empty()
            || rfd::MessageDialog::new()
                .set_parent(&*self.window)
                .set_title("Recovered drafts")
                .set_description("Reopen unsaved drafts from the previous session?")
                .set_buttons(rfd::MessageButtons::OkCancel)
                .show()
                != rfd::MessageDialogResult::Ok
        {
            return;
        }
        for path in paths {
            if let Ok(buffer) = Buffer::open_path(&path) {
                let mut draft = Document::new(
                    buffer,
                    None,
                    false,
                    Some("Recovered draft. Save to keep it.".into()),
                );
                draft.draft_recovery = Some(path);
                draft.saved_revision = usize::MAX;
                draft.recovery_revision = Some(draft.buffer.revision());
                self.add_tab(draft, true);
            }
        }
    }

    fn save_recovery(&mut self) -> bool {
        match self.tabs.active.save_recovery() {
            Ok(written) => written,
            Err(err) => {
                eprintln!("could not save recovery: {err}");
                false
            }
        }
    }

    fn remember_position(&mut self) {
        if let Some(path) = self.tabs.active.path.clone() {
            let zoom = self.settings.font_size / DEFAULT_FONT_SIZE;
            self.session.borrow_mut().remember(
                path,
                Position {
                    caret: self.primary_head(),
                    x: self.tabs.active.scroll_x_px / zoom,
                    y: self.tabs.active.scroll_px / zoom,
                },
            );
        }
    }

    fn save_session(&mut self) {
        self.remember_position();
        let mut session = self.session.borrow_mut();
        session.active.clone_from(&self.tabs.active.path);
        session.roots = self.workspace_roots();
        if let Err(err) = session.write() {
            eprintln!("could not save session: {err}");
        }
    }

    // -- find / replace / goto ------------------------------------------------

    fn primary_head(&self) -> usize {
        self.tabs
            .active
            .buffer
            .selections()
            .first()
            .map(|s| s.head)
            .unwrap_or(0)
    }

    fn open_find(&mut self, replace_mode: bool) {
        self.terminal.focused = false;
        self.goto = None;
        self.preedit.clear();
        if !self.find_focused {
            self.find_return = Some((
                self.tabs.active.buffer.version(),
                self.tabs.active.buffer.selections().to_vec(),
            ));
        }
        self.find.replace_mode = replace_mode && !self.tabs.active.read_only;
        self.find.focus = Field::Query;
        self.find.select_all = true;
        // Seed Find from a single-line document selection on first entry.
        if !self.find_open {
            if let [sel] = self.tabs.active.buffer.selections() {
                if (1..=500).contains(&sel.len()) {
                    let text = self.tabs.active.buffer.slice(sel.start(), sel.end());
                    if !text.contains(['\n', '\r']) {
                        self.find.query = text;
                    }
                }
            }
        }
        if !self.find_open {
            self.refresh_find_after_edit();
        }
        self.find_open = true;
        self.find_focused = true;
        self.ensure_cursor_visible();
        self.window.request_redraw();
    }

    fn close_find(&mut self) {
        if !self.find_open && self.goto.is_none() {
            return;
        }
        self.find_open = false;
        self.find_focused = false;
        self.find.cancel_request();
        if let Some((version, sels)) = self.find_return.take() {
            if version == self.tabs.active.buffer.version() {
                self.tabs.active.buffer.set_selections(sels);
            }
        }
        self.goto = None;
        self.ensure_cursor_visible();
        self.window.request_redraw();
    }

    /// Select the current match and scroll it into view.
    fn goto_current_match(&mut self) {
        if let Some(m) = self.find.current() {
            self.tabs.active.buffer.set_selection(m.start, m.end);
            self.ensure_head_visible(m.start);
        }
        self.window.request_redraw();
    }

    /// ⌘G/⌘⇧G from normal mode: open the bar and jump to the current match
    /// (index 0 is already the first match at/after the caret).
    fn start_find_existing(&mut self, forward: bool) {
        if !self.find_open {
            self.open_find(false);
        }
        self.find_advance(forward);
    }

    fn handle_find_key(&mut self, ev: KeyEvent) {
        let cmd = self.modifiers_super || self.modifiers_control;
        let shift = self.modifiers_shift;
        let alt = self.modifiers_alt;

        // ⌘⌥ toggles: replace field, case, word, regex, preserve case.
        if cmd && alt {
            if let PhysicalKey::Code(code) = ev.physical_key {
                let control = match code {
                    KeyCode::KeyF if !self.tabs.active.read_only => {
                        Some(FindControl::ToggleReplace)
                    }
                    KeyCode::KeyC => Some(FindControl::Case),
                    KeyCode::KeyW => Some(FindControl::Word),
                    KeyCode::KeyR => Some(FindControl::Regex),
                    KeyCode::KeyP => Some(FindControl::PreserveCase),
                    KeyCode::Enter => Some(FindControl::ReplaceAll),
                    _ => None,
                };
                if let Some(control) = control {
                    return self.use_find_control(control);
                }
            }
        }

        match &ev.logical_key {
            Key::Named(NamedKey::Escape) => return self.close_find(),
            Key::Named(NamedKey::Enter) => {
                if cmd {
                    return self.do_replace_one();
                }
                return self.find_advance(!shift);
            }
            Key::Named(NamedKey::Tab) => {
                self.find.toggle_focus();
                self.window.request_redraw();
                return;
            }
            Key::Named(NamedKey::Backspace) => {
                if std::mem::take(&mut self.find.select_all) {
                    self.find.field_mut().clear();
                } else {
                    self.find.field_mut().pop();
                }
                if self.find.focus == Field::Query {
                    self.refresh_find_after_edit();
                }
                self.window.request_redraw();
                return;
            }
            Key::Named(NamedKey::ArrowUp) => return self.find_advance(false),
            Key::Named(NamedKey::ArrowDown) => return self.find_advance(true),
            _ => {}
        }
        if cmd {
            if let Key::Character(s) = &ev.logical_key {
                match s.as_ref() {
                    "f" | "F" => {
                        // Re-focus the query field (Sublime behavior) rather
                        // than closing the bar.
                        self.find.focus = Field::Query;
                        self.find.select_all = true;
                        self.window.request_redraw();
                        return;
                    }
                    "a" | "A" => {
                        self.find.select_all = true;
                        self.window.request_redraw();
                        return;
                    }
                    "c" | "C" | "x" | "X" if self.find.select_all => {
                        let text = self.find.field_mut().clone();
                        if !text.is_empty() {
                            match self
                                .clipboard()
                                .and_then(|clipboard| clipboard.set_text(text))
                            {
                                Ok(()) if s.eq_ignore_ascii_case("x") => {
                                    self.find.select_all = false;
                                    self.find.field_mut().clear();
                                    if self.find.focus == Field::Query {
                                        self.refresh_find_after_edit();
                                    }
                                    self.window.request_redraw();
                                }
                                Ok(()) => {}
                                Err(error) => self.clipboard_error(error),
                            }
                        }
                        return;
                    }
                    "g" | "G" => return self.find_advance(!shift),
                    _ => {}
                }
            }
            return; // swallow other shortcuts while the bar owns the keyboard
        }
        if let Some(text) = ev.text.as_deref() {
            self.insert_find_text(text);
        }
    }

    fn insert_find_text(&mut self, text: &str) {
        let line = text.split(char::is_control).next().unwrap_or_default();
        if line.is_empty() {
            return;
        }
        if std::mem::take(&mut self.find.select_all) {
            self.find.field_mut().clear();
        }
        self.find.field_mut().push_str(line);
        if self.find.focus == Field::Query {
            self.refresh_find_after_edit();
        }
        self.window.request_redraw();
    }

    fn handle_goto_key(&mut self, ev: KeyEvent) {
        let cmd = self.modifiers_super || self.modifiers_control;
        match &ev.logical_key {
            Key::Named(NamedKey::Escape) => {
                self.goto = None;
                self.window.request_redraw();
            }
            Key::Named(NamedKey::Enter) => self.apply_goto(),
            Key::Named(NamedKey::Backspace) => {
                if let Some(s) = self.goto.as_mut() {
                    s.pop();
                }
                self.window.request_redraw();
            }
            _ => {
                if cmd {
                    return;
                }
                if let Some(t) = ev.text.as_deref() {
                    let ok = t.chars().all(|c| c.is_ascii_digit() || c == ':');
                    if ok && !t.is_empty() {
                        if let Some(s) = self.goto.as_mut() {
                            s.push_str(t);
                        }
                        self.window.request_redraw();
                    }
                }
            }
        }
    }

    /// ⌘G / Enter while the find bar is open (or ⌘G from normal mode).
    fn find_advance(&mut self, forward: bool) {
        if !self.find_open {
            self.open_find(false);
            return;
        }
        self.request_find_action(if forward {
            FindAction::Next
        } else {
            FindAction::Previous
        });
    }

    fn request_find_action(&mut self, action: FindAction) {
        self.find.request(action);
        self.run_ready_find_action();
        self.window.request_redraw();
    }

    fn run_ready_find_action(&mut self) {
        match self.find.take_ready_action() {
            Some(FindAction::Next) => {
                self.find.next();
                self.goto_current_match();
            }
            Some(FindAction::Previous) => {
                self.find.prev();
                self.goto_current_match();
            }
            Some(FindAction::ReplaceAll) => self.apply_replace_all(),
            None => {}
        }
    }

    fn refresh_find_after_edit(&mut self) {
        let caret = self.primary_head();
        self.find.restart(&self.tabs.active.buffer, caret);
    }

    fn do_replace_one(&mut self) {
        if self.tabs.active.read_only {
            return;
        }
        match self.find.replace_one(&mut self.tabs.active.buffer) {
            Ok(_) => {
                self.post_edit();
                self.refresh_title();
            }
            Err(e) => self.tabs.active.status_error = Some(format!("replace: {e}")),
        }
        self.window.request_redraw();
    }

    fn do_replace_all(&mut self) {
        if self.tabs.active.read_only {
            return;
        }
        self.request_find_action(FindAction::ReplaceAll);
    }

    fn apply_replace_all(&mut self) {
        if self.find.truncated {
            self.tabs.active.status_error = Some(format!(
                "Too many matches (>{}). Refine the query.",
                self.find.cap
            ));
            return;
        }
        if self.find.total > crate::find::REPLACE_ALL_CONFIRM && !self.find.confirm_pending {
            self.find.confirm_pending = true;
            self.tabs.active.status_error = Some(format!(
                "replace all {} matches? press ⌘⌥↩ again",
                self.find.total
            ));
            self.window.request_redraw();
            return;
        }
        match self.find.replace_all(&mut self.tabs.active.buffer) {
            Ok(n) => {
                self.tabs.active.status_error = None;
                mark("nib:replace_all");
                self.post_edit();
                self.refresh_title();
                self.tabs.active.status_error = Some(format!("replaced {n} matches"));
            }
            Err(e) => self.tabs.active.status_error = Some(format!("replace all: {e}")),
        }
        self.window.request_redraw();
    }

    fn open_goto(&mut self) {
        self.terminal.focused = false;
        if self.find_open {
            self.close_find();
        }
        self.preedit.clear();
        self.goto = Some(String::new());
        self.window.request_redraw();
    }

    fn apply_goto(&mut self) {
        let Some(input) = self.goto.take() else {
            return;
        };
        match parse_goto(&input, &self.tabs.active.buffer) {
            Ok(offset) => {
                self.tabs.active.buffer.set_selection(offset, offset);
                self.tabs.active.status_error = None;
                self.ensure_cursor_visible();
            }
            Err(e) => {
                self.tabs.active.status_error = Some(e);
                self.goto = Some(input); // keep the bar open for correction
            }
        }
        self.window.request_redraw();
    }

    fn cancel_definition(&mut self) {
        if self.definition_pending.take().is_some() {
            self.window.request_redraw();
        }
    }

    fn go_to_definition(&mut self) {
        if !self.start_definition(self.primary_head(), true) {
            self.tabs.active.status_error =
                Some("Place the caret on a symbol in a supported source file.".into());
            self.window.request_redraw();
        }
    }

    fn start_definition(&mut self, offset: usize, from_caret: bool) -> bool {
        let document = &self.tabs.active;
        let Some(path) = document.path.as_ref() else {
            return false;
        };
        let Some(language) =
            syntax::Language::for_path(path).filter(|lang| definition::supports(*lang))
        else {
            return false;
        };
        if document.read_only || document.buffer.len_bytes() > definition::MAX_SOURCE_BYTES {
            return false;
        }
        let line = document.buffer.line_of_offset(offset);
        let Some((start, end)) = document.buffer.line_content_range(line) else {
            return false;
        };
        let text = document.buffer.slice(start, end);
        let Some(symbol) = definition::symbol_at(&text, offset - start, from_caret, language)
        else {
            return false;
        };
        let name = text[symbol.clone()].to_owned();
        let position = (line, text[..symbol.start].encode_utf16().count());
        let offset = start + symbol.start;
        let path = path.clone();
        let current = document.buffer.rope().clone();
        let root = self
            .workspace
            .as_ref()
            .and_then(|tree| tree.root_for(&path))
            .map(Path::to_path_buf);
        let open: Vec<_> = (0..self.tabs.len())
            .filter(|&index| index != self.tabs.index)
            .filter_map(|index| {
                let doc = self.tabs.get(index);
                let path = doc.path.as_ref()?;
                if root.as_ref().is_some_and(|root| !path.starts_with(root)) {
                    return None;
                }
                (syntax::Language::for_path(path) == Some(language)).then(|| {
                    let source = (!doc.read_only
                        && doc.buffer.len_bytes() <= definition::MAX_SOURCE_BYTES)
                        .then(|| doc.buffer.rope().clone());
                    (path.clone(), source)
                })
            })
            .collect();
        let proxy = self.event_proxy.clone();
        let id = self.window.id();
        let (sender, receiver) = mpsc::channel();
        self.definition_pending = Some(DefinitionRequest {
            name: name.clone(),
            result: receiver,
        });
        std::thread::spawn(move || {
            let open = open
                .into_iter()
                .map(|(path, source)| (path, source.map(|source| source.to_string())))
                .collect();
            let result = definition::resolve(
                (&path, &current.to_string(), offset),
                position,
                language,
                &name,
                root.as_deref(),
                open,
            );
            if sender.send(result).is_ok() {
                let _ = proxy.send_event(Wake::DefinitionReady(id));
            }
        });
        self.window.request_redraw();
        true
    }

    fn apply_definition(&mut self) {
        let Some(pending) = self.definition_pending.as_ref() else {
            return;
        };
        let Ok(result) = pending.result.try_recv() else {
            return;
        };
        let name = self.definition_pending.take().unwrap().name;
        self.window.request_redraw();
        let (path, position, fallback_offset) = match result {
            Lookup::Found(path, offset) => (path, None, Some(offset)),
            Lookup::Resolved(path, line, character) => (path, Some((line, character)), None),
            Lookup::Missing | Lookup::Ambiguous => {
                self.tabs.active.status_error = Some(if matches!(result, Lookup::Missing) {
                    format!("No definition found for {name}")
                } else {
                    format!("Multiple definitions found for {name}")
                });
                return;
            }
        };
        if self.tabs.active.path.as_ref() != Some(&path) {
            if path.is_dir() {
                self.tabs.active.status_error =
                    Some(format!("Definition of {name} moved. Try again."));
                return;
            }
            if !self.load_path(&path) {
                return;
            }
        }

        let buffer = &mut self.tabs.active.buffer;
        let offset = if let Some((line, character)) = position {
            buffer.line_content_range(line).and_then(|(start, end)| {
                definition::utf16_to_byte(&buffer.slice(start, end), character)
                    .map(|offset| start + offset)
            })
        } else {
            fallback_offset.filter(|&offset| buffer.slice(offset, offset + name.len()) == name)
        };
        if let Some(offset) = offset {
            buffer.set_selection(offset, offset);
            self.tabs.active.status_error = None;
            self.after_cursor_move();
        } else {
            self.tabs.active.status_error = Some(format!("Definition of {name} moved. Try again."));
        }
    }

    /// Option/Alt-click toggles a caret at `offset`.
    fn toggle_caret_at(&mut self, offset: usize) {
        let mut sels = self.tabs.active.buffer.selections().to_vec();
        if let Some(pos) = sels.iter().position(|s| s.is_caret() && s.head == offset) {
            if sels.len() > 1 {
                sels.remove(pos);
            }
        } else {
            sels.push(Selection::caret(offset));
        }
        self.tabs.active.buffer.set_selections(sels);
        self.blink_on = true;
        self.last_blink = Instant::now();
        self.window.request_redraw();
    }

    fn point_in_line(&mut self, pos: PhysicalPosition<f64>) -> Option<(usize, f32)> {
        let s = self.scale();
        let y = pos.y as f32 - self.editor_top();
        if y < 0.0 || pos.y as f32 >= self.editor_bottom() || (pos.x as f32) < self.tree_width() {
            return None;
        }
        let line = line_at_y(self.tabs.active.scroll_px, y, self.line_h_px());
        self.ensure_shaped(line);
        let x = pos.x as f32 - self.tree_width() - self.gutter_width() - TEXT_PAD * s;
        Some((line, x))
    }

    fn selection_from_point(&mut self, pos: PhysicalPosition<f64>) -> Option<usize> {
        let (line, x) = self.point_in_line(pos)?;
        if line >= self.tabs.active.buffer.len_lines() {
            return Some(self.tabs.active.buffer.len_bytes());
        }
        let x = (x + self.tabs.active.scroll_x_px).max(0.0);
        let approx = self.offset_for_x(line, x);
        // Choose the nearer grapheme boundary.
        let down = self.tabs.active.buffer.snap_down_grapheme(approx);
        let up = self.tabs.active.buffer.next_grapheme_boundary(down);
        let d_down = (self.x_for_offset(line, down) - x).abs();
        let d_up = (self.x_for_offset(line, up) - x).abs();
        Some(if d_up < d_down { up } else { down })
    }

    fn begin_text_selection(
        &mut self,
        pos: PhysicalPosition<f64>,
        offset: usize,
        previous_click: Option<TextClick>,
    ) {
        let (anchor, selection) = if self.modifiers_shift {
            let anchor = self
                .tabs
                .active
                .buffer
                .selections()
                .first()
                .map_or(offset, |s| s.anchor);
            (
                Selection::caret(anchor),
                Selection {
                    anchor,
                    head: offset,
                },
            )
        } else {
            let now = Instant::now();
            let count = previous_click
                .filter(|click| {
                    click.count < 3
                        && now.duration_since(click.when) <= multi_click_interval()
                        && (pos.x - click.pos.x).hypot(pos.y - click.pos.y)
                            <= 4.0 * f64::from(self.scale())
                })
                .map_or(1, |click| click.count + 1);
            self.text_click = Some(TextClick {
                when: now,
                pos,
                count,
            });
            let selection = if count == 1 {
                Selection::caret(offset)
            } else {
                self.text_selection_at(pos, count)
                    .unwrap_or_else(|| Selection::caret(offset))
            };
            (selection, selection)
        };
        self.mouse_selection = Some(anchor);
        self.tabs
            .active
            .buffer
            .set_selection(selection.anchor, selection.head);
        self.after_cursor_move();
    }

    fn text_selection_at(&mut self, pos: PhysicalPosition<f64>, clicks: u8) -> Option<Selection> {
        if clicks == 1 {
            return self.selection_from_point(pos).map(Selection::caret);
        }
        let (line, x) = self.point_in_line(pos)?;
        let buffer = &self.tabs.active.buffer;
        let Some((start, end)) = buffer.line_content_range(line) else {
            return Some(Selection::caret(buffer.len_bytes()));
        };
        if clicks == 3 {
            let next = buffer
                .line_content_range(line + 1)
                .map_or(end, |(start, _)| start);
            return Some(Selection::range(start, next));
        }
        let offset = self.offset_for_x(line, (x + self.tabs.active.scroll_x_px).max(0.0));
        Some(buffer.selection_at_word(offset))
    }

    fn definition_from_point(&mut self, pos: PhysicalPosition<f64>) -> bool {
        let Some((line, x)) = self.point_in_line(pos) else {
            return false;
        };
        if x < -TEXT_PAD * self.scale() || line >= self.tabs.active.buffer.len_lines() {
            return false;
        }
        let x = x + self.tabs.active.scroll_x_px;
        x >= 0.0 && self.start_definition(self.offset_for_x(line, x), false)
    }

    fn scrollbar(&self) -> Option<(f32, f32)> {
        let height = self.text_h_px();
        let total = self.tabs.active.buffer.len_lines() as f32 * self.line_h_px();
        if total <= height {
            return None;
        }
        let thumb = (height * height / total)
            .max(24.0 * self.scale())
            .min(height);
        let y =
            self.editor_top() + self.tabs.active.scroll_px / (total - height) * (height - thumb);
        Some((y, thumb))
    }

    fn drag_scrollbar(&mut self, y: f32, offset: f32) {
        if let Some((_, thumb)) = self.scrollbar() {
            let height = self.text_h_px();
            let fraction = (y - self.editor_top() - offset) / (height - thumb).max(1.0);
            self.tabs.active.scroll_px =
                fraction * (self.tabs.active.buffer.len_lines() as f32 * self.line_h_px() - height);
            self.clamp_scroll();
            self.window.request_redraw();
        }
    }

    fn handle(&mut self, event: WindowEvent) {
        match event {
            WindowEvent::Resized(size) => {
                let scale_changed = self.renderer.scale != self.window.scale_factor() as f32;
                self.renderer.scale = self.window.scale_factor() as f32;
                self.renderer.resize(size.width, size.height);
                if self.terminal.focused && self.terminal_bounds().is_none() {
                    self.terminal.focused = false;
                    self.preedit.clear();
                }
                self.reveal_active_tab();
                self.clamp_scroll();
                self.menu_cache.clear();
                self.tree_cache.clear();
                let visible = self.tree_visible_rows();
                if let Some(tree) = &mut self.workspace {
                    tree.scroll(0.0, visible);
                }
                if scale_changed {
                    self.cache.clear();
                    self.chrome_cache.clear();
                    self.preedit_cache = None;
                }
                self.window.request_redraw();
            }
            WindowEvent::Focused(true) => {
                self.refresh_branch();
                self.refresh_tree_if_changed();
                self.check_external_change();
                self.refresh_git_gutter();
                if self.focused_ms.is_none() {
                    self.focused_ms = Some(elapsed_ms());
                    mark("nib:window_focused");
                }
                self.window.request_redraw();
            }
            WindowEvent::Focused(false) => {
                self.force_commit_tree_rename();
                self.terminal.drag = None;
                self.terminal.finish_selection();
                #[cfg(target_os = "macos")]
                if let Some(preview) = &mut self.markdown_preview {
                    preview.drag_offset = None;
                }
                self.cancel_definition();
                if self.sidebar_drag.take().is_some() {
                    self.save_tree_settings();
                }
                self.tree_menu = None;
                self.window.request_redraw();
                self.mouse_down = false;
                self.text_click = None;
                self.mouse_selection = None;
                self.column_anchor = None;
                self.scrollbar_drag = None;
            }
            WindowEvent::CursorLeft { .. } => {
                self.cursor_pos = None;
                self.window.request_redraw();
            }
            WindowEvent::ModifiersChanged(m) => {
                self.modifiers_shift = m.state().shift_key();
                self.modifiers_super = m.state().super_key();
                self.modifiers_control = m.state().control_key();
                self.modifiers_alt = m.state().alt_key();
            }
            WindowEvent::CursorMoved { position, .. } => {
                let previous = self.cursor_pos.replace(position);
                if let Some(offset) = self.terminal.drag {
                    let available = (self.search_top() - self.editor_top()) / self.scale()
                        - self.minimum_editor_height()
                        - TEXT_PAD;
                    self.terminal.height = ((self.search_top() - position.y as f32 + offset)
                        / self.scale())
                    .clamp(TERMINAL_H, available.max(TERMINAL_H));
                    self.clamp_scroll();
                    self.window.request_redraw();
                    return;
                }
                if self.drag_tree_rename(position) {
                    return;
                }
                if self.drag_terminal_selection(position) {
                    return;
                }
                if let Some(offset) = self.sidebar_drag {
                    self.resize_sidebar(position.x as f32, offset);
                    return;
                }
                #[cfg(target_os = "macos")]
                if let Some(offset) = self
                    .markdown_preview
                    .as_ref()
                    .and_then(|preview| preview.drag_offset)
                {
                    self.resize_markdown_preview(position.x as f32, offset);
                    return;
                }
                self.move_tree_menu_pointer(position);
                let has_menu = self.menu_size().1 > 0.0 || self.tree_menu.is_some();
                let over_divider = !has_menu
                    && !self.mouse_down
                    && self.scrollbar_drag.is_none()
                    && (self.over_sidebar_divider(position) || self.over_preview_divider(position));
                let over_terminal_divider = !has_menu && self.over_terminal_divider(position);
                let over_location = !has_menu
                    && position.y as f32 >= self.renderer.height as f32 - STATUS_H * self.scale()
                    && self.status_position.contains(&(position.x as f32));
                let in_text = !has_menu && self.in_code_view(position);
                let in_terminal_text = !has_menu
                    && !self.over_terminal_control(position)
                    && self.in_terminal_text(position);
                let find_control = (!has_menu && position.y as f32 >= self.editor_bottom())
                    .then(|| self.find_control_at(position.x as f32, position.y as f32))
                    .flatten();
                let over_toolbar = (position.y as f32) < TOP_H * self.scale()
                    && self.toolbar_control_at(position.x as f32).is_some();
                self.window.set_cursor(if over_terminal_divider {
                    CursorIcon::NsResize
                } else if over_divider {
                    CursorIcon::EwResize
                } else if matches!(
                    find_control,
                    Some(FindControl::Query | FindControl::Replacement)
                ) {
                    CursorIcon::Text
                } else if over_toolbar
                    || over_location
                    || find_control.is_some()
                    || (!has_menu && self.over_terminal_control(position))
                {
                    CursorIcon::Pointer
                } else if in_text || in_terminal_text {
                    CursorIcon::Text
                } else {
                    CursorIcon::Default
                });
                if let Some(offset) = self.scrollbar_drag {
                    self.drag_scrollbar(position.y as f32, offset);
                    return;
                }
                let hover_can_change = !in_text
                    || previous.is_none_or(|pos| {
                        !self.in_code_view(pos) || self.over_sidebar_divider(pos)
                    })
                    || over_divider
                    || self.tabs.active.is_blank();
                if hover_can_change {
                    self.window.request_redraw();
                }
                if self.mouse_down {
                    if let Some(gesture) = &self.column_anchor {
                        let distance =
                            (position.x - gesture.origin.x).hypot(position.y - gesture.origin.y);
                        if !self.column_dragged && distance < 3.0 * f64::from(self.scale()) {
                            return;
                        }
                        self.column_dragged = true;
                        let anchor = gesture.anchor;
                        if let Some(offset) = self.selection_from_point(position) {
                            self.tabs
                                .active
                                .buffer
                                .add_cursors_in_column(anchor, offset);
                            self.blink_on = true;
                            self.last_blink = Instant::now();
                            self.window.request_redraw();
                        }
                    } else if let Some(anchor) = self.mouse_selection {
                        let clicks = self.text_click.as_ref().map_or(1, |click| click.count);
                        let Some(target) = self.text_selection_at(position, clicks) else {
                            return;
                        };
                        let selection = extend_mouse_selection(anchor, target);
                        let buffer = &mut self.tabs.active.buffer;
                        buffer.set_selection(selection.anchor, selection.head);
                        self.blink_on = true;
                        self.last_blink = Instant::now();
                        self.window.request_redraw();
                    }
                }
            }
            WindowEvent::MouseInput {
                state: ElementState::Pressed,
                button: MouseButton::Right,
                ..
            } => {
                if let Some(pos) = self.cursor_pos {
                    self.open_tree_menu(pos);
                }
            }
            WindowEvent::MouseInput {
                state,
                button: MouseButton::Left,
                ..
            } => match state {
                ElementState::Pressed => {
                    self.cancel_definition();
                    let previous_click = self.text_click.take();
                    if let Some(pos) = self.cursor_pos {
                        if self.tree_rename.is_some() {
                            if self.click_tree_rename(pos) {
                                return;
                            }
                            self.force_commit_tree_rename();
                        }
                        if self.click_tree_menu(pos)
                            || (cfg!(target_os = "macos")
                                && self.modifiers_control
                                && self.open_tree_menu(pos))
                        {
                            return;
                        }
                        if self.menu_size().1 == 0.0 && self.over_terminal_divider(pos) {
                            self.terminal.drag =
                                self.terminal_bounds().map(|bounds| pos.y as f32 - bounds.y);
                            self.window.set_cursor(CursorIcon::NsResize);
                            return;
                        }
                        if self.menu_size().1 == 0.0 && self.over_sidebar_divider(pos) {
                            self.sidebar_drag = Some(pos.x as f32 - self.tree_width());
                            self.window.set_cursor(CursorIcon::EwResize);
                            self.window.request_redraw();
                            return;
                        }
                        #[cfg(target_os = "macos")]
                        if self.menu_size().1 == 0.0 {
                            if self.over_markdown_divider(pos) {
                                let offset = pos.x as f32 - self.markdown_split_x();
                                self.markdown_preview.as_mut().unwrap().drag_offset = Some(offset);
                                self.window.set_cursor(CursorIcon::EwResize);
                                return;
                            }
                            if self.click_markdown_preview(pos) {
                                return;
                            }
                        }
                        if self.click_chrome(pos) || self.click_tree(pos) {
                            return;
                        }
                        if (pos.x as f32) >= self.editor_right() - SCROLLBAR_W * self.scale()
                            && (pos.y as f32) >= self.editor_top()
                            && (pos.y as f32) < self.editor_bottom()
                        {
                            if let Some((top, height)) = self.scrollbar() {
                                let relative = pos.y as f32 - top;
                                let offset = if (0.0..height).contains(&relative) {
                                    relative
                                } else {
                                    height / 2.0
                                };
                                self.scrollbar_drag = Some(offset);
                                self.drag_scrollbar(pos.y as f32, offset);
                            }
                            return;
                        }
                        if self.in_code_view(pos) {
                            let Some(offset) = self.selection_from_point(pos) else {
                                return;
                            };
                            self.mouse_down = true;
                            if self.modifiers_super || self.modifiers_control || self.modifiers_alt
                            {
                                // A modifier drag builds a column.
                                self.column_anchor = Some(ColumnGesture {
                                    anchor: offset,
                                    origin: pos,
                                    definition: !self.modifiers_alt,
                                });
                                self.column_dragged = false;
                            } else {
                                self.begin_text_selection(pos, offset, previous_click);
                            }
                        }
                    }
                }
                ElementState::Released => {
                    self.end_tree_rename_drag();
                    self.terminal.drag = None;
                    self.terminal.finish_selection();
                    #[cfg(target_os = "macos")]
                    if let Some(preview) = &mut self.markdown_preview {
                        preview.drag_offset = None;
                    }
                    if self.sidebar_drag.take().is_some() {
                        self.save_tree_settings();
                        self.window.request_redraw();
                    }
                    self.mouse_down = false;
                    self.mouse_selection = None;
                    self.scrollbar_drag = None;
                    if let Some(gesture) = self.column_anchor.take() {
                        if !self.column_dragged {
                            let jumped =
                                gesture.definition && self.definition_from_point(gesture.origin);
                            if !jumped {
                                self.toggle_caret_at(gesture.anchor);
                            }
                        }
                        self.column_dragged = false;
                    }
                }
            },
            WindowEvent::MouseWheel { delta, .. } => {
                if self.menu_size().1 > 0.0
                    || self.tree_menu.is_some()
                    || self.sidebar_drag.is_some()
                {
                    return;
                }
                let (dx, dy) = match delta {
                    MouseScrollDelta::LineDelta(x, y) => {
                        (x * 3.0 * self.line_h_px(), y * 3.0 * self.line_h_px())
                    }
                    MouseScrollDelta::PixelDelta(p) => (p.x as f32, p.y as f32),
                };
                if self.cursor_pos.is_some_and(|pos| {
                    self.split_x().is_some_and(|split| pos.x as f32 >= split)
                        && pos.y as f32 >= self.editor_top()
                        && (pos.y as f32) < self.editor_bottom()
                }) && self.scroll_split(dy)
                {
                    return;
                }
                let over_tree = self.cursor_pos.is_some_and(|pos| self.in_tree(pos));
                if over_tree {
                    self.force_commit_tree_rename();
                }
                if let Some(pos) = self.cursor_pos.filter(|pos| self.in_terminal(*pos)) {
                    self.scroll_terminal(dy, pos);
                    return;
                }
                let visible = self.tree_visible_rows();
                let row_h = self.tree_row_h();
                if let Some(tree) = self.workspace.as_mut().filter(|_| over_tree) {
                    tree.scroll(-dy / row_h, visible);
                    self.window.request_redraw();
                    return;
                }
                if self
                    .cursor_pos
                    .is_some_and(|pos| pos.y as f32 >= self.editor_bottom())
                {
                    return;
                }
                self.tabs.active.scroll_px -= dy;
                if dx != 0.0 {
                    let max_width = (self.first_line()
                        ..(self.first_line() + self.visible_count())
                            .min(self.tabs.active.buffer.len_lines()))
                        .filter_map(|line| self.cache.get(line))
                        .map(Self::buffer_width)
                        .fold(0.0, f32::max);
                    let max_x = (max_width - self.text_w_px()).max(self.tabs.active.scroll_x_px);
                    self.tabs.active.scroll_x_px =
                        (self.tabs.active.scroll_x_px - dx).clamp(0.0, max_x);
                }
                self.clamp_scroll();
                self.window.request_redraw();
            }
            WindowEvent::DroppedFile(path) => {
                // Drag a file from Finder onto the window.
                self.load_path(&path);
            }
            WindowEvent::KeyboardInput { event: ev, .. } => {
                if ev.state == ElementState::Pressed {
                    if ev.repeat && ev.logical_key == Key::Named(NamedKey::F12) {
                        return;
                    }
                    self.cancel_definition();
                    self.pending_input_start = Some(Instant::now());
                    self.text_click = None;
                    self.handle_key(ev);
                }
            }
            WindowEvent::Ime(_) if self.tree_menu.is_some() => {}
            WindowEvent::Ime(ime) => match ime {
                Ime::Commit(s) => {
                    mark("nib:ime_commit");
                    if self.tree_rename.is_some() {
                        self.preedit.clear();
                        self.insert_tree_rename_text(&s);
                        return;
                    }
                    if self.terminal_active() {
                        self.preedit.clear();
                        self.write_terminal(s.into_bytes());
                        return;
                    }
                    if self.insert_code_prompt(&s) {
                        self.window.request_redraw();
                        return;
                    }
                    if let Some(picker) = &mut self.quick_open {
                        picker.insert_text(&s);
                        self.menu_cache.clear();
                        self.window.request_redraw();
                        return;
                    }
                    if self.recent_picker.is_some()
                        || self.goto.is_some()
                        || self.toolbar_menu.is_some()
                    {
                        return;
                    }
                    if self.find_focused {
                        self.insert_find_text(&s);
                    } else if !self.tabs.active.read_only {
                        self.tabs.active.buffer.insert_str(&s);
                        self.post_edit();
                    }
                }
                Ime::Preedit(s, _) => {
                    if self.tree_rename.is_some() {
                        return; // commit-only, like the find bar
                    }
                    if self.terminal_active() {
                        self.preedit = s;
                        self.window.request_redraw();
                        return;
                    }
                    if self.find_focused
                        || self.goto.is_some()
                        || self.recent_picker.is_some()
                        || self.quick_open.is_some()
                        || self.toolbar_menu.is_some()
                        || self.tabs.active.read_only
                    {
                        return; // no preedit rendering in the bars yet
                    }
                    if s != self.preedit {
                        mark("nib:ime_preedit");
                    }
                    self.preedit = s;
                    self.window.request_redraw();
                }
                Ime::Enabled => mark("nib:ime_enabled"),
                Ime::Disabled => {
                    self.preedit.clear();
                    mark("nib:ime_disabled");
                }
            },
            WindowEvent::RedrawRequested => {
                self.draw();
                // Keep the find scan advancing while its bar is open.
                if self.find_open && !self.find.done {
                    self.window.request_redraw();
                }
            }
            _ => {}
        }
    }

    fn handle_key(&mut self, ev: KeyEvent) {
        if self.handle_tree_rename_key(&ev) {
            return;
        }
        if self.code_tools_prompt_active() {
            let primary = if cfg!(target_os = "macos") {
                self.modifiers_super
            } else {
                self.modifiers_control
            };
            if primary
                && matches!(&ev.logical_key, Key::Character(key) if key.eq_ignore_ascii_case("v"))
            {
                self.paste();
            } else {
                self.handle_code_prompt(&ev);
            }
            return;
        }
        if self.modifiers_control && ev.physical_key == PhysicalKey::Code(KeyCode::Backquote) {
            if !ev.repeat {
                if self.modifiers_shift {
                    self.new_terminal();
                } else {
                    self.toggle_terminal();
                }
            }
            return;
        }
        if self.terminal_key(&ev) {
            return;
        }
        let cmd = self.modifiers_super || self.modifiers_control;
        if self.tree_menu.is_some() {
            let window_command = cmd
                && !self.modifiers_alt
                && matches!(&ev.logical_key, Key::Character(key)
                    if key.eq_ignore_ascii_case("q") || (self.modifiers_shift
                        && (key.eq_ignore_ascii_case("n") || key.eq_ignore_ascii_case("w"))));
            if self.handle_tree_menu_key(ev.logical_key.clone(), window_command) {
                return;
            }
        }
        if cmd && !self.modifiers_alt {
            if self.modifiers_control && ev.logical_key == Key::Named(NamedKey::Tab) {
                let step = if self.modifiers_shift {
                    self.tabs.len() - 1
                } else {
                    1
                };
                return self.activate_tab((self.tabs.index + step) % self.tabs.len());
            }
            if let Key::Character(key) = &ev.logical_key {
                match key.to_ascii_lowercase().as_str() {
                    #[cfg(target_os = "macos")]
                    "m" if self.modifiers_shift && !ev.repeat => {
                        return self.run_action(commands::Command::ToggleMarkdownPreview);
                    }
                    "b" if !self.modifiers_shift => {
                        if !ev.repeat {
                            self.toggle_sidebar();
                        }
                        return;
                    }
                    "=" | "+" | "-" | "0" => {
                        if !ev.repeat {
                            let size = match key.as_ref() {
                                "=" | "+" => self.settings.font_size + 1.0,
                                "-" => self.settings.font_size - 1.0,
                                _ => DEFAULT_FONT_SIZE,
                            };
                            self.set_editor_font_size(size);
                        }
                        return;
                    }
                    "v" => {
                        if self.toolbar_menu.is_none() && self.recent_picker.is_none() {
                            self.paste();
                        }
                        return;
                    }
                    "p" | "t" | "e" | "w" | "q" | "o" | "n" | "s" if ev.repeat => return,
                    "f" if self.modifiers_shift => {
                        if !ev.repeat {
                            self.toggle_quick_open(SearchMode::Text);
                        }
                        return;
                    }
                    "p" if self.modifiers_shift => {
                        return self.toggle_quick_open(SearchMode::Commands);
                    }
                    "p" => return self.toggle_quick_open(SearchMode::Files),
                    "t" => return self.toggle_quick_open(SearchMode::Functions),
                    "e" => return self.toggle_recent_picker(),
                    "w" if self.modifiers_shift => return self.close_window(),
                    "w" => return self.close_tab(self.tabs.index),
                    "q" => {
                        let _ = self.event_proxy.send_event(Wake::Quit);
                        return;
                    }
                    "s" => return self.do_save(),
                    "n" if self.modifiers_shift => {
                        self.close_menus();
                        self.window.request_redraw();
                        return self.new_window(None);
                    }
                    "n" => return self.new_file(),
                    "o" => {
                        self.close_menus();
                        return if self.modifiers_shift {
                            self.pick_folder(false)
                        } else {
                            self.do_open()
                        };
                    }
                    _ => {}
                }
            }
        }
        if self.handle_project_search_key(&ev) {
            return;
        }
        if let Some(picker) = &mut self.quick_open {
            let previous_start = picker.visible_start();
            let mut query_changed = false;
            match ev.logical_key {
                Key::Named(NamedKey::Escape) => {
                    self.quick_open = None;
                    self.menu_cache.clear();
                    self.window.request_redraw();
                    return;
                }
                Key::Named(NamedKey::ArrowUp) => {
                    picker.selected = picker.selected.saturating_sub(1)
                }
                Key::Named(NamedKey::ArrowDown) => {
                    picker.selected =
                        (picker.selected + 1).min(picker.results.len().saturating_sub(1))
                }
                Key::Named(NamedKey::Enter) => {
                    let index = picker.selected;
                    return self.choose_quick(index);
                }
                Key::Named(NamedKey::Backspace) => {
                    query_changed = picker.query.pop().is_some();
                }
                _ if !cmd => {
                    if let Some(text) = ev.text.filter(|text| !text.chars().any(char::is_control)) {
                        picker.query.push_str(&text);
                        query_changed = true;
                    }
                }
                _ => {}
            }
            if query_changed {
                picker.filter();
            }
            if query_changed || previous_start != picker.visible_start() {
                self.menu_cache.clear();
            }
            self.window.request_redraw();
            return;
        }
        if let Some(picker) = &mut self.recent_picker {
            match ev.logical_key {
                Key::Named(NamedKey::Escape) => self.recent_picker = None,
                Key::Named(NamedKey::ArrowUp) => {
                    picker.selected = picker.selected.saturating_sub(1);
                }
                Key::Named(NamedKey::ArrowDown) => {
                    picker.selected =
                        (picker.selected + 1).min(picker.paths.len().saturating_sub(1));
                }
                Key::Named(NamedKey::Enter) => {
                    let selected = picker.selected;
                    return self.choose_recent(selected);
                }
                _ => return,
            }
            self.window.request_redraw();
            return;
        }
        if let Some(menu) = self.toolbar_menu {
            if cmd || ev.logical_key == Key::Named(NamedKey::Escape) {
                self.toolbar_menu = None;
                self.window.request_redraw();
            } else {
                match ev.logical_key {
                    Key::Named(NamedKey::ArrowUp) => {
                        self.toolbar_menu_row = self.toolbar_menu_row.saturating_sub(1);
                    }
                    Key::Named(NamedKey::ArrowDown) => {
                        self.toolbar_menu_row =
                            (self.toolbar_menu_row + 1).min(menu.actions().len() - 1);
                    }
                    Key::Named(NamedKey::Enter) => {
                        return self.choose_toolbar_action(self.toolbar_menu_row)
                    }
                    _ => {}
                }
                self.window.request_redraw();
            }
            if !cmd {
                return;
            }
        }
        if self.goto.is_some() {
            return self.handle_goto_key(ev);
        }
        if self.find_focused {
            return self.handle_find_key(ev);
        }
        if self.find_open && ev.logical_key == Key::Named(NamedKey::Escape) {
            return self.close_find();
        }
        if self.modifiers_control
            && !self.modifiers_alt
            && ev.physical_key == PhysicalKey::Code(KeyCode::Space)
        {
            return self.run_action(commands::Command::Completion);
        }
        let extend = self.modifiers_shift;

        // Cmd/Ctrl shortcuts first.
        if cmd {
            // ⌘⌥F opens replace; physical key so ⌥'s alternate glyph can't
            // hide it from the logical-key match below.
            if self.modifiers_alt && ev.physical_key == PhysicalKey::Code(KeyCode::KeyF) {
                return self.open_find(!self.tabs.active.read_only);
            }
            if let Key::Character(s) = &ev.logical_key {
                match s.as_ref() {
                    "/" => return self.toggle_comment(),
                    "f" | "F" => return self.open_find(false),
                    "g" | "G" => return self.start_find_existing(!extend),
                    "l" | "L" => return self.open_goto(),
                    "c" | "C" => return self.copy_selection(false),
                    "x" | "X" if !self.tabs.active.read_only => return self.copy_selection(true),
                    "a" | "A" => {
                        let n = self.tabs.active.buffer.len_bytes();
                        self.tabs.active.buffer.set_selection(0, n);
                        self.window.request_redraw();
                        return;
                    }
                    "z" if !self.tabs.active.read_only => {
                        self.tabs.active.buffer.undo();
                        return self.post_edit();
                    }
                    "Z" if !self.tabs.active.read_only => {
                        self.tabs.active.buffer.redo();
                        return self.post_edit();
                    }
                    "y" if !self.tabs.active.read_only => {
                        self.tabs.active.buffer.redo();
                        return self.post_edit();
                    }
                    "d" => {
                        if self.tabs.active.buffer.select_next_occurrence() {
                            return self.after_cursor_move();
                        }
                        return;
                    }
                    "D" => {
                        let ok = if extend {
                            self.tabs.active.buffer.select_all_occurrences()
                        } else {
                            self.tabs.active.buffer.select_next_occurrence()
                        };
                        if ok {
                            return self.after_cursor_move();
                        }
                        return;
                    }
                    "k" => {
                        if self.tabs.active.buffer.skip_occurrence() {
                            return self.after_cursor_move();
                        }
                        return;
                    }
                    "K" => {
                        // ⌘⇧K deletes lines; plain ⌘K skips an occurrence.
                        if extend {
                            if self.tabs.active.buffer.delete_lines() {
                                return self.post_edit();
                            }
                        } else if self.tabs.active.buffer.skip_occurrence() {
                            return self.after_cursor_move();
                        }
                        return;
                    }
                    "j" | "J" if !self.tabs.active.read_only => {
                        if self.tabs.active.buffer.join_lines() {
                            return self.post_edit();
                        }
                        return;
                    }
                    "u" if !self.tabs.active.read_only => {
                        if self
                            .tabs
                            .active
                            .buffer
                            .transform_selection_case(nib_core::CaseTransform::Upper)
                        {
                            return self.post_edit();
                        }
                        return;
                    }
                    "U" if !self.tabs.active.read_only => {
                        let mode = if extend {
                            nib_core::CaseTransform::Lower
                        } else {
                            nib_core::CaseTransform::Upper
                        };
                        if self.tabs.active.buffer.transform_selection_case(mode) {
                            return self.post_edit();
                        }
                        return;
                    }
                    _ => {}
                }
            }
        }

        match &ev.logical_key {
            Key::Named(NamedKey::F12) if !cmd && !extend && !self.modifiers_alt => {
                self.go_to_definition();
            }
            Key::Named(NamedKey::Backspace) if !self.tabs.active.read_only => {
                self.tabs.active.buffer.delete_backward();
                self.post_edit()
            }
            Key::Named(NamedKey::Delete) if !self.tabs.active.read_only => {
                self.tabs.active.buffer.delete_forward();
                self.post_edit()
            }
            Key::Named(NamedKey::Enter) if !self.tabs.active.read_only => {
                self.tabs.active.buffer.insert_indented_newline();
                self.post_edit()
            }
            Key::Named(NamedKey::Tab) if !self.tabs.active.read_only => {
                if extend
                    || self
                        .tabs
                        .active
                        .buffer
                        .selections()
                        .iter()
                        .any(|selection| !selection.is_caret())
                {
                    let doc = &mut self.tabs.active;
                    if doc
                        .buffer
                        .indent_lines_with(extend, &doc.indent.unit, doc.indent.width)
                    {
                        self.post_edit();
                    }
                } else {
                    let doc = &mut self.tabs.active;
                    doc.buffer.insert_str(&doc.indent.unit);
                    self.post_edit();
                }
            }
            Key::Named(NamedKey::ArrowLeft) => {
                if self.modifiers_alt && extend {
                    // ⌥⇧← shrink selection
                    if self.tabs.active.buffer.shrink_selection() {
                        self.after_cursor_move();
                    }
                } else if cmd {
                    self.tabs.active.buffer.move_to_line_start(extend);
                    self.after_cursor_move();
                } else {
                    self.tabs.active.buffer.move_left(extend);
                    self.after_cursor_move();
                }
            }
            Key::Named(NamedKey::ArrowRight) => {
                if self.modifiers_alt && extend {
                    // ⌥⇧→ expand selection
                    if self.tabs.active.buffer.expand_selection() {
                        self.after_cursor_move();
                    }
                } else if cmd {
                    self.tabs.active.buffer.move_to_line_end(extend);
                    self.after_cursor_move();
                } else {
                    self.tabs.active.buffer.move_right(extend);
                    self.after_cursor_move();
                }
            }
            Key::Named(NamedKey::ArrowUp) => {
                if self.modifiers_alt && extend {
                    // ⌥⇧↑ duplicate lines
                    if !self.tabs.active.read_only && self.tabs.active.buffer.duplicate_lines() {
                        self.post_edit();
                    }
                } else if self.modifiers_alt {
                    // ⌥↑ move lines up
                    if !self.tabs.active.read_only && self.tabs.active.buffer.move_lines_up() {
                        self.post_edit();
                    }
                } else if cmd {
                    // ⌘↑ add cursor above
                    if self.tabs.active.buffer.add_cursor_above() {
                        self.after_cursor_move();
                    }
                } else {
                    self.tabs.active.buffer.move_up(extend);
                    self.after_cursor_move();
                }
            }
            Key::Named(NamedKey::ArrowDown) => {
                if self.modifiers_alt && extend {
                    // ⌥⇧↓ duplicate lines
                    if !self.tabs.active.read_only && self.tabs.active.buffer.duplicate_lines() {
                        self.post_edit();
                    }
                } else if self.modifiers_alt {
                    // ⌥↓ move lines down
                    if !self.tabs.active.read_only && self.tabs.active.buffer.move_lines_down() {
                        self.post_edit();
                    }
                } else if cmd {
                    // ⌘↓ add cursor below (scroll the new caret into view)
                    if self.tabs.active.buffer.add_cursor_below() {
                        let head = self.tabs.active.buffer.selections().last().map(|s| s.head);
                        self.after_cursor_move();
                        if let Some(h) = head {
                            self.ensure_head_visible(h);
                            self.window.request_redraw();
                        }
                    }
                } else {
                    self.tabs.active.buffer.move_down(extend);
                    self.after_cursor_move();
                }
            }
            Key::Named(NamedKey::Home) => {
                self.tabs.active.buffer.move_to_line_start(extend);
                self.after_cursor_move();
            }
            Key::Named(NamedKey::End) => {
                self.tabs.active.buffer.move_to_line_end(extend);
                self.after_cursor_move();
            }
            Key::Named(NamedKey::Escape) => {
                let heads: Vec<Selection> = self
                    .tabs
                    .active
                    .buffer
                    .selections()
                    .iter()
                    .map(|s| Selection::caret(s.head))
                    .collect();
                self.tabs.active.buffer.set_selections(heads);
                self.window.request_redraw();
            }
            _ => {
                if !cmd && !self.tabs.active.read_only {
                    if let Some(t) = ev.text.as_deref() {
                        if !t.is_empty() && !t.chars().any(|c| c.is_control()) {
                            // Skip if this text is part of an IME commit that
                            // also arrives via Ime::Commit (winit on macOS
                            // sends one or the other; commit wins ties).
                            if self.preedit.is_empty() {
                                self.type_code(t);
                            }
                        }
                    }
                }
            }
        }
    }

    fn after_cursor_move(&mut self) {
        self.invalidate_code_tool_caret();
        self.preedit.clear();
        self.preedit_cache = None;
        self.blink_on = true;
        self.last_blink = Instant::now();
        self.ensure_cursor_visible();
        self.window.request_redraw();
    }
}

/// Requests handled on the window event loop.
#[derive(Debug)]
pub enum Wake {
    OpenPaths,
    NewWindow(WindowId, Option<PathBuf>),
    CloseWindow(WindowId),
    SetTheme(WindowId, Theme),
    #[cfg(target_os = "macos")]
    ShowSettings,
    DefinitionReady(WindowId),
    QuickOpenReady(WindowId),
    CodeToolsReady(WindowId),
    CodeEditsReady(WindowId),
    GitGutter(WindowId, u64, Vec<(usize, usize, bool)>),
    GitChanges(WindowId, Vec<(PathBuf, String)>),
    TerminalReady(WindowId, u64),
    #[cfg(target_os = "macos")]
    ToggleMarkdownPreview(WindowId),
    #[cfg(target_os = "macos")]
    MarkdownReady(WindowId, u64, String),
    Branch(WindowId, PathBuf, Option<String>),
    Quit,
    #[cfg(target_os = "macos")]
    QuitRequested,
}

struct App {
    // The most recently focused editor is last.
    editors: Vec<Editor>,
    initial_path: Option<PathBuf>,
    event_proxy: EventLoopProxy<Wake>,
    session: Rc<RefCell<Session>>,
    quitting: bool,
}

impl App {
    fn create_editor(
        &self,
        event_loop: &ActiveEventLoop,
        file: Option<PathBuf>,
        folders: Vec<PathBuf>,
    ) -> Result<Editor, winit::error::OsError> {
        let window = Arc::new(
            event_loop.create_window(
                Window::default_attributes()
                    .with_inner_size(LogicalSize::new(1280.0, 800.0))
                    .with_min_inner_size(LogicalSize::new(480.0, 350.0))
                    .with_title("Nib"),
            )?,
        );
        window.set_ime_allowed(true);
        let mut editor = Editor::new(
            window.clone(),
            file,
            folders,
            self.session.clone(),
            self.event_proxy.clone(),
        );
        editor.restore_position();
        window.request_redraw();
        Ok(editor)
    }

    fn editor(&mut self, id: WindowId) -> Option<&mut Editor> {
        self.editors.iter_mut().find(|ed| ed.window.id() == id)
    }

    fn close_window(&mut self, event_loop: &ActiveEventLoop, id: WindowId) {
        let Some(index) = self.editors.iter().position(|ed| ed.window.id() == id) else {
            return;
        };
        let editor = &mut self.editors[index];
        if !editor.confirm_close() {
            return;
        }
        editor.finish_close();
        if self.editors.len() == 1 {
            self.editors[index].save_session();
            self.quitting = true;
            event_loop.exit();
        }
        self.editors.remove(index);
        if let Some(editor) = self.editors.last_mut() {
            editor.save_session();
        }
    }

    fn confirm_quit(&mut self) -> bool {
        if self.quitting {
            return true;
        }
        for editor in self.editors.iter_mut().rev() {
            if !editor.confirm_close() {
                return false;
            }
        }
        for editor in &mut self.editors {
            editor.finish_close();
            editor.remember_position();
        }
        if let Some(editor) = self.editors.last_mut() {
            editor.save_session();
        }
        self.quitting = true;
        true
    }
}

impl ApplicationHandler<Wake> for App {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.quitting || !self.editors.is_empty() {
            return;
        }
        let mut queued = crate::macos_open::take_paths().into_iter();
        let explicit = self.initial_path.take().or_else(|| queued.next());
        let session = self.session.borrow();
        let restore_untitled = explicit.is_none() && session.active.is_none();
        let (file, folders) = match explicit {
            Some(folder) if folder.is_dir() => (None, vec![folder]),
            file => (
                file.or_else(|| session.active.clone().filter(|p| p.is_file())),
                session.roots.clone(),
            ),
        };
        drop(session);

        match self.create_editor(event_loop, file, folders) {
            Ok(mut editor) => {
                #[cfg(target_os = "macos")]
                crate::macos_update::install();
                if restore_untitled {
                    editor.offer_untitled_recovery();
                }
                editor.restore_drafts();
                for path in queued {
                    editor.load_path(&path);
                }
                editor.save_session();
                self.editors.push(editor);
            }
            Err(err) => {
                eprintln!("could not create window: {err}");
                event_loop.exit();
            }
        }
    }

    fn user_event(&mut self, event_loop: &ActiveEventLoop, event: Wake) {
        if self.quitting {
            return;
        }
        match event {
            Wake::OpenPaths => {
                // Keep launch-time paths queued until the first window exists.
                if let Some(editor) = self.editors.last_mut() {
                    for path in crate::macos_open::take_paths() {
                        editor.load_path(&path);
                    }
                }
            }
            Wake::NewWindow(source, folder) => {
                match self.create_editor(event_loop, None, folder.into_iter().collect()) {
                    Ok(mut editor) => {
                        editor.save_session();
                        self.editors.push(editor);
                    }
                    Err(err) => {
                        if let Some(editor) = self.editor(source) {
                            editor.tabs.active.status_error =
                                Some(format!("Could not open window: {err}"));
                            editor.window.request_redraw();
                        }
                    }
                }
            }
            Wake::CloseWindow(id) => self.close_window(event_loop, id),
            #[cfg(target_os = "macos")]
            Wake::ShowSettings => {
                if let Some(settings) = crate::macos_settings::edit(Settings::load()) {
                    if let Err(err) = settings.save() {
                        if let Some(editor) = self.editors.last_mut() {
                            editor.tabs.active.status_error =
                                Some(format!("Could not save settings: {err}"));
                            editor.window.request_redraw();
                        }
                        return;
                    }
                    for editor in &mut self.editors {
                        editor.apply_editor_font_size(settings.font_size);
                        editor.apply_theme(settings.theme);
                    }
                }
            }
            Wake::SetTheme(id, theme) => {
                if let Some(editor) = self.editor(id) {
                    let mut settings = Settings::load();
                    settings.theme = theme;
                    if let Err(err) = settings.save() {
                        editor.tabs.active.status_error =
                            Some(format!("Could not save theme: {err}"));
                        editor.window.request_redraw();
                        return;
                    }
                    for editor in &mut self.editors {
                        editor.apply_theme(theme);
                    }
                }
            }
            #[cfg(target_os = "macos")]
            Wake::ToggleMarkdownPreview(id) => {
                if let Some(editor) = self.editor(id) {
                    editor.split = None;
                    editor.toggle_markdown_preview();
                }
            }
            #[cfg(target_os = "macos")]
            Wake::MarkdownReady(editor, preview, body) => {
                if let Some(editor) = self.editor(editor) {
                    editor.apply_markdown_preview(preview, &body);
                }
            }
            Wake::DefinitionReady(id) => {
                if let Some(editor) = self.editor(id) {
                    editor.apply_definition();
                }
            }
            Wake::TerminalReady(id, terminal_id) => {
                if let Some(editor) = self.editor(id) {
                    editor.terminal_output_ready(terminal_id);
                }
            }
            Wake::Branch(id, dir, branch) => {
                if let Some(editor) = self
                    .editor(id)
                    .filter(|e| e.project_dir.as_ref() == Some(&dir))
                {
                    editor.branch = branch;
                    editor.window.request_redraw();
                }
            }
            Wake::GitGutter(id, generation, hunks) => {
                if let Some(editor) = self.editor(id) {
                    editor.set_git_gutter(generation, hunks);
                }
            }
            Wake::GitChanges(id, changes) => {
                if let Some(editor) = self.editor(id) {
                    editor.display_git_changes(changes);
                }
            }
            Wake::CodeEditsReady(id) => {
                if let Some(editor) = self.editor(id) {
                    editor.poll_code_edits();
                }
            }
            Wake::CodeToolsReady(id) => {
                if let Some(editor) = self.editor(id) {
                    editor.poll_code_tools();
                }
            }
            Wake::QuickOpenReady(id) => {
                if let Some(editor) = self.editor(id) {
                    if editor.quick_open.as_mut().is_some_and(QuickOpen::poll) {
                        editor.menu_cache.clear();
                        editor.window.request_redraw();
                    }
                }
            }
            Wake::Quit => {
                if self.confirm_quit() {
                    event_loop.exit();
                }
            }
            #[cfg(target_os = "macos")]
            Wake::QuitRequested => crate::macos_open::reply_to_quit(self.confirm_quit()),
        }
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, id: WindowId, event: WindowEvent) {
        if self.quitting {
            return;
        }
        if event == WindowEvent::CloseRequested {
            self.close_window(event_loop, id);
            return;
        }
        let Some(index) = self.editors.iter().position(|ed| ed.window.id() == id) else {
            return;
        };
        if event == WindowEvent::Focused(true) {
            let mut editor = self.editors.remove(index);
            editor.handle(event);
            editor.save_session();
            self.editors.push(editor);
        } else {
            let editor = &mut self.editors[index];
            editor.handle(event);
            if editor.should_exit {
                event_loop.exit();
            }
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        if self.quitting {
            return;
        }
        let now = Instant::now();
        let mut next_blink = now + BLINK;
        for editor in &mut self.editors {
            #[cfg(target_os = "macos")]
            if let Some(deadline) = editor.poll_markdown_preview(now) {
                next_blink = next_blink.min(deadline);
            }
            editor.refresh_git_if_idle(now);
            editor.poll_tree_if_idle(now);
            let recovery_due = |doc: &Document| {
                doc.needs_recovery()
                    && doc.last_edit.elapsed() >= Duration::from_secs(1)
                    && doc.last_recovery.elapsed() >= Duration::from_secs(1)
            };
            if recovery_due(&editor.tabs.active) && editor.save_recovery() {
                editor.remember_position();
                if let Err(err) = self.session.borrow().write() {
                    eprintln!("could not save session: {err}");
                }
            }
            if let Some(index) = (0..editor.tabs.len())
                .find(|&index| index != editor.tabs.index && recovery_due(editor.tabs.get(index)))
            {
                if let Err(err) = editor.tabs.get_mut(index).save_recovery() {
                    eprintln!("could not save recovery snapshot: {err}");
                }
            }
            if editor.last_blink.elapsed() >= BLINK {
                editor.blink_on = !editor.blink_on;
                editor.last_blink = now;
                editor.window.request_redraw();
            }
            next_blink = next_blink.min(editor.last_blink + BLINK);
        }
        event_loop.set_control_flow(ControlFlow::WaitUntil(next_blink));
    }
}

fn window_theme(theme: Theme) -> winit::window::Theme {
    match theme {
        Theme::Light => winit::window::Theme::Light,
        Theme::Dark => winit::window::Theme::Dark,
    }
}

fn new_draft_path() -> PathBuf {
    let time = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    safety::support_dir()
        .join("drafts")
        .join(format!("{time}-{}.txt", std::process::id()))
}

/// Persist a separate draft before retiring the named snapshot. On any read
/// or write error the original snapshot stays in place.
fn recover_named_copy(
    snapshot: &Path,
    original: &Path,
    destination: PathBuf,
) -> std::io::Result<Document> {
    let buffer = Buffer::open_path(snapshot)?;
    let mut draft = Document::new(
        buffer,
        None,
        false,
        Some(format!(
            "Recovered copy of {}. Save As to keep it.",
            original.display()
        )),
    );
    draft.saved_revision = usize::MAX;
    draft.draft_recovery = Some(destination);
    if !draft.save_recovery()? {
        return Err(std::io::Error::other("recovery exceeds snapshot limit"));
    }
    // If cleanup fails, retain the original snapshot rather than risking data loss.
    if let Err(err) = fs::remove_file(snapshot) {
        draft.status_error = Some(format!(
            "Recovered copy saved; original snapshot also retained: {err}"
        ));
    }
    Ok(draft)
}

pub fn run(initial_path: Option<PathBuf>) -> Result<(), Box<dyn std::error::Error>> {
    let _ = crate::t0();
    mark("nib:process_start");
    if let Err(err) = safety::protect_private_storage() {
        eprintln!("could not protect Nib private storage: {err}");
    }
    let event_loop = winit::event_loop::EventLoop::<Wake>::with_user_event().build()?;
    mark("nib:event_loop_created");
    crate::macos_open::install(event_loop.create_proxy());
    let mut app = App {
        editors: Vec::new(),
        initial_path,
        event_proxy: event_loop.create_proxy(),
        session: Rc::new(RefCell::new(Session::read())),
        quitting: false,
    };
    event_loop.run_app(&mut app)?;
    mark("nib:event_loop_returned");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mouse_range_drag_keeps_the_first_word_and_tracks_direction() {
        let anchor = Selection::range(10, 14);
        assert_eq!(
            extend_mouse_selection(anchor, Selection::range(3, 7)),
            Selection {
                anchor: 14,
                head: 3
            }
        );
        assert_eq!(
            extend_mouse_selection(anchor, Selection::range(17, 22)),
            Selection::range(10, 22)
        );
        assert_eq!(extend_mouse_selection(anchor, Selection::caret(12)), anchor);
    }

    #[test]
    fn recovery_keeps_newer_disk_contents_and_persists_the_unsaved_copy() -> std::io::Result<()> {
        let folder = tempfile::tempdir()?;
        let snapshot = folder.path().join("snapshot.txt");
        let original = folder.path().join("source.rs");
        let destination = folder.path().join("drafts").join("recovered.txt");
        fs::write(&snapshot, "unsaved edits")?;
        fs::File::options()
            .write(true)
            .open(&snapshot)?
            .set_modified(std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(1))?;
        fs::write(&original, "new disk contents")?;
        assert!(fs::metadata(&original)?.modified()? > fs::metadata(&snapshot)?.modified()?);
        let draft = recover_named_copy(&snapshot, &original, destination.clone())?;
        assert_eq!(fs::read_to_string(&original)?, "new disk contents");
        assert_eq!(fs::read_to_string(&destination)?, "unsaved edits");
        assert_eq!(draft.buffer.text(), "unsaved edits");
        assert!(draft.path.is_none());
        assert!(draft.is_modified());
        assert!(!snapshot.exists());
        Ok(())
    }

    #[test]
    fn failed_recovery_transfer_keeps_original_snapshot() -> std::io::Result<()> {
        let folder = tempfile::tempdir()?;
        let snapshot = folder.path().join("snapshot.txt");
        let original = folder.path().join("source.rs");
        let destination = folder.path().join("not-a-file");
        fs::write(&snapshot, "unsaved edits")?;
        fs::write(&original, "disk contents")?;
        fs::create_dir(&destination)?;
        assert!(recover_named_copy(&snapshot, &original, destination).is_err());
        assert_eq!(fs::read_to_string(&snapshot)?, "unsaved edits");
        assert_eq!(fs::read_to_string(&original)?, "disk contents");
        Ok(())
    }

    #[test]
    fn recovery_writes_only_when_the_snapshot_changes() -> std::io::Result<()> {
        let folder = tempfile::tempdir()?;
        let recovery = folder.path().join("draft.txt");
        let mut draft = Document::blank();
        draft.draft_recovery = Some(recovery.clone());
        draft.buffer.insert_str("first");
        assert!(draft.save_recovery()?);
        assert_eq!(fs::read_to_string(&recovery)?, "first");
        assert!(!draft.save_recovery()?);

        draft.buffer.insert_str(" second");
        assert!(draft.save_recovery()?);
        assert_eq!(fs::read_to_string(&recovery)?, "first second");
        assert!(draft.buffer.undo());
        assert!(draft.save_recovery()?);
        assert_eq!(fs::read_to_string(&recovery)?, "first");

        draft.clear_recovery();
        assert!(!recovery.exists());
        assert!(draft.save_recovery()?);
        Ok(())
    }

    #[test]
    fn failed_recovery_write_can_be_retried_for_the_same_revision() -> std::io::Result<()> {
        let folder = tempfile::tempdir()?;
        let recovery = folder.path().join("draft.txt");
        fs::create_dir(&recovery)?;
        let mut draft = Document::blank();
        draft.draft_recovery = Some(recovery.clone());
        draft.buffer.insert_str("draft contents");
        assert!(draft.save_recovery().is_err());
        fs::remove_dir(&recovery)?;
        assert!(draft.save_recovery()?);
        assert_eq!(fs::read_to_string(&recovery)?, "draft contents");
        Ok(())
    }

    #[test]
    fn closing_another_copy_of_a_file_keeps_the_owned_recovery() -> std::io::Result<()> {
        let folder = tempfile::tempdir()?;
        let source = folder.path().join("file.txt");
        let snapshot = folder.path().join("recovery.txt");
        let mut original = Document::new(Buffer::new(), Some(source.clone()), false, None);
        original.named_recovery = safety::NamedRecovery::claim(snapshot.clone());
        original.buffer.insert_str("unsaved changes");
        assert!(original.save_recovery()?);
        assert!(safety::NamedRecovery::claim(snapshot.clone()).is_none());

        let mut other = Document::new(Buffer::new(), Some(source), false, None);
        other.clear_recovery();
        assert_eq!(fs::read_to_string(&snapshot)?, "unsaved changes");
        original.clear_recovery();
        assert!(!snapshot.exists());
        assert!(safety::NamedRecovery::claim(snapshot).is_some());
        Ok(())
    }

    #[test]
    fn reload_keeps_edits_and_recovery_until_the_disk_read_succeeds() -> std::io::Result<()> {
        let folder = tempfile::tempdir()?;
        let path = folder.path().join("source.rs");
        let recovery = folder.path().join("draft.txt");
        fs::write(&path, "disk contents")?;
        let stamp = safety::file_stamp(&path)?;
        let mut draft = Document::blank();
        draft.draft_recovery = Some(recovery.clone());
        draft.buffer.insert_str("unsaved edits");
        draft.buffer.set_selection(3, 3);
        assert!(draft.save_recovery()?);

        assert!(draft
            .reload(&folder.path().join("missing.rs"), stamp)
            .is_err());
        assert!(draft.is_modified());
        assert_eq!(draft.buffer.text(), "unsaved edits");
        assert_eq!(fs::read_to_string(&recovery)?, "unsaved edits");

        draft.reload(&path, stamp)?;
        assert_eq!(draft.buffer.text(), "disk contents");
        assert_eq!(draft.buffer.selections(), &[Selection::caret(3)]);
        assert!(!draft.is_modified());
        assert!(!recovery.exists());
        Ok(())
    }

    #[test]
    fn switching_and_closing_tabs_preserves_edits_and_undo_history() {
        let mut tabs = Tabs::new(Document::blank());
        tabs.open(
            Document::new(
                Buffer::from_text("original"),
                Some("first.rs".into()),
                false,
                None,
            ),
            true,
        );
        assert_eq!(tabs.len(), 1);
        tabs.active.buffer.insert_str("draft ");
        tabs.active.scroll_px = 42.0;
        tabs.open(Document::blank(), false);
        tabs.active.buffer.insert_str("other draft");
        tabs.select(0);
        assert_eq!(tabs.active.buffer.text(), "draft original");
        assert_eq!(tabs.active.scroll_px, 42.0);
        assert!(tabs.active.is_modified());
        assert!(tabs.active.buffer.undo());
        assert!(!tabs.active.is_modified());
        tabs.select(1);
        tabs.remove(0);
        assert_eq!(tabs.active.buffer.text(), "other draft");
        assert_eq!(tabs.index, 0);
        tabs.remove(0);
        assert!(tabs.active.is_blank());
    }

    #[test]
    fn embedded_faces_and_spacing_match_the_editor_at_each_scale() {
        let mut fs = Renderer::embedded_fonts();
        for s in [1.0, 1.5, 2.0] {
            let title = Editor::make_label_buffer(&mut fs, "my-project", UI_FONT, s, Weight::BOLD);
            let field = Editor::make_ui_buffer(&mut fs, "Search files and commands", s);
            let status = Editor::make_ui_buffer_at_size(&mut fs, "TypeScript", 12.0, s);
            let code = Editor::shape_line(
                &mut fs,
                "main.ts",
                DEFAULT_FONT_SIZE * s,
                DEFAULT_FONT_SIZE * 1.8 * s,
                None,
                Theme::Dark,
            );
            for (buffer, family, weight) in [
                (&title, "Inter", Weight::BOLD),
                (&field, "Inter", Weight::NORMAL),
                (&status, "Inter", Weight::NORMAL),
                (&code, "JetBrains Mono", Weight::NORMAL),
            ] {
                let glyph = &buffer.layout_runs().next().unwrap().glyphs[0];
                let face = fs.db().face(glyph.font_id).unwrap();
                assert!(face.families.iter().any(|(name, _)| name == family));
                assert_eq!(face.weight, weight);
            }
            assert!(Editor::buffer_width(&field) < 205.0 * s);
            assert!((code.metrics().line_height - 25.2 * s).abs() < 0.001);
            assert!((Editor::buffer_width(&code) - 7.0 * 8.4 * s).abs() < 0.1);
        }
    }

    #[test]
    fn syntax_colors_reach_glyphs_without_changing_byte_positions() {
        let mut fs = Renderer::embedded_fonts();
        let text = "let café = 42; // note";
        let plain = Editor::shape_line(&mut fs, text, DEFAULT_FONT_SIZE, LINE_H, None, Theme::Dark);
        let colored = Editor::shape_line(
            &mut fs,
            text,
            DEFAULT_FONT_SIZE,
            LINE_H,
            syntax::Language::for_path(Path::new("main.rs")),
            Theme::Dark,
        );
        let plain_run = plain.layout_runs().next().unwrap();
        let colored_run = colored.layout_runs().next().unwrap();
        assert_eq!(colored_run.text, text);
        assert_eq!(colored_run.glyphs.len(), plain_run.glyphs.len());
        for (colored, plain) in colored_run.glyphs.iter().zip(plain_run.glyphs) {
            assert_eq!(
                (colored.start, colored.end, colored.x),
                (plain.start, plain.end, plain.x)
            );
        }
        assert!(colored_run.glyphs[0].color_opt.is_some());
        assert!(colored_run
            .glyphs
            .iter()
            .find(|g| g.start == 4)
            .unwrap()
            .color_opt
            .is_none());
    }
}
