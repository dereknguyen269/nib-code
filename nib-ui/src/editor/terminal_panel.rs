use super::*;
use crate::terminal::{self, Snapshot, Terminal};

const HEADER: f32 = 34.0;
const TAB_ROW: f32 = 29.0;
const FONT_SIZE: f32 = 13.0;
const ROW_HEIGHT: f32 = 20.0;
const CELL_WIDTH: f32 = 7.8;
const FOREGROUND: Color = Color::rgb(215, 218, 224);

pub(super) struct TerminalPanel {
    sessions: Vec<TerminalTab>,
    active: usize,
    next_id: u64,
    pub focused: bool,
    pub height: f32,
    pub drag: Option<f32>,
    pub dirty: bool,
    snapshot: Option<Snapshot>,
    buffers: Vec<CbBuffer>,
    preedit: Option<CbBuffer>,
    layout: (u16, u16, f32),
    selection: Option<TerminalSelection>,
    selecting: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct CellPos {
    pub row: usize,
    pub col: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct TerminalSelection {
    pub anchor: CellPos,
    pub head: CellPos,
}

impl TerminalSelection {
    fn ordered(self) -> (CellPos, CellPos) {
        if self.anchor <= self.head {
            (self.anchor, self.head)
        } else {
            (self.head, self.anchor)
        }
    }

    fn contains(self, row: usize, col: usize) -> bool {
        let (start, end) = self.ordered();
        (start.row, start.col) <= (row, col) && (row, col) <= (end.row, end.col)
    }
}

struct TerminalTab {
    id: u64,
    session: Option<Terminal>,
    error: Option<String>,
    wheel_remainder: f32,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum TerminalControl {
    New,
    Copy,
    Restart,
    Hide,
}

impl TerminalControl {
    fn label(self) -> &'static str {
        match self {
            Self::New => "+ New",
            Self::Copy => "Copy",
            Self::Restart => "Restart",
            Self::Hide => "Hide",
        }
    }
}

impl TerminalPanel {
    fn current(&self) -> Option<&TerminalTab> {
        self.sessions.get(self.active)
    }

    fn current_mut(&mut self) -> Option<&mut TerminalTab> {
        self.sessions.get_mut(self.active)
    }

    fn session(&self) -> Option<&Terminal> {
        self.current()?.session.as_ref()
    }

    #[cfg(target_os = "macos")]
    pub(super) fn invalidate_font(&mut self) {
        self.invalidate();
    }

    fn invalidate(&mut self) {
        self.dirty = true;
        self.snapshot = None;
        self.preedit = None;
        self.buffers.clear();
        self.selection = None;
        self.selecting = false;
    }

    pub(super) fn begin_selection(&mut self, cell: CellPos) {
        self.selection = Some(TerminalSelection {
            anchor: cell,
            head: cell,
        });
        self.selecting = true;
    }

    pub(super) fn update_selection(&mut self, cell: CellPos) {
        if self.selecting {
            if let Some(selection) = &mut self.selection {
                selection.head = cell;
            }
        }
    }

    pub(super) fn finish_selection(&mut self) {
        if self.selecting {
            self.selecting = false;
            if self
                .selection
                .is_some_and(|selection| selection.anchor == selection.head)
            {
                self.selection = None;
            }
        }
    }

    pub(super) fn selecting(&self) -> bool {
        self.selecting
    }

    pub(super) fn clear_selection(&mut self) {
        self.selection = None;
        self.selecting = false;
    }

    fn push(&mut self) {
        let id = self.next_id;
        self.next_id += 1;
        self.sessions.push(TerminalTab {
            id,
            session: None,
            error: None,
            wheel_remainder: 0.0,
        });
        self.active = self.sessions.len() - 1;
        self.invalidate();
    }

    fn select(&mut self, index: usize) {
        if index < self.sessions.len() && index != self.active {
            self.active = index;
            self.invalidate();
        }
    }

    fn close(&mut self, index: usize) {
        if index >= self.sessions.len() {
            return;
        }
        self.sessions.remove(index);
        if index < self.active {
            self.active -= 1;
        }
        self.active = self.active.min(self.sessions.len().saturating_sub(1));
        self.invalidate();
    }
}

impl Default for TerminalPanel {
    fn default() -> Self {
        Self {
            sessions: Vec::new(),
            active: 0,
            next_id: 1,
            focused: false,
            height: 260.0,
            drag: None,
            dirty: true,
            snapshot: None,
            buffers: Vec::new(),
            preedit: None,
            layout: (0, 0, 0.0),
            selection: None,
            selecting: false,
        }
    }
}

impl Editor {
    pub(super) fn terminal_bounds(&self) -> Option<Bounds> {
        let height = self.terminal_height();
        (height > 0.0).then(|| {
            Bounds::new(
                self.tree_width(),
                self.search_top() - height,
                self.editor_right() - self.tree_width(),
                height,
            )
        })
    }

    fn terminal_cell_at(&self, pos: PhysicalPosition<f64>) -> Option<CellPos> {
        let body = self.terminal_body()?;
        let cells = &self.terminal.snapshot.as_ref()?.cells;
        let rows = cells.len();
        let cols = cells.first().map_or(0, Vec::len);
        if rows == 0 || cols == 0 {
            return None;
        }
        let s = self.scale();
        let mut col = ((pos.x as f32 - body.x) / (CELL_WIDTH * s))
            .floor()
            .clamp(0.0, (cols - 1) as f32) as usize;
        let row = ((pos.y as f32 - body.y) / (ROW_HEIGHT * s))
            .floor()
            .clamp(0.0, (rows - 1) as f32) as usize;
        if col > 0 && cells[row][col].is_wide_continuation() {
            col -= 1;
        }
        Some(CellPos { row, col })
    }

    pub(super) fn in_terminal_text(&self, pos: PhysicalPosition<f64>) -> bool {
        let Some(body) = self.terminal_body() else {
            return false;
        };
        body.contains(pos.x as f32, pos.y as f32)
            && self
                .terminal
                .snapshot
                .as_ref()
                .is_some_and(|snapshot| !snapshot.cells.is_empty() && !snapshot.cells[0].is_empty())
    }

    pub(super) fn start_terminal_selection(&mut self, pos: PhysicalPosition<f64>) -> bool {
        let Some(cell) = self.terminal_cell_at(pos) else {
            return false;
        };
        self.terminal.begin_selection(cell);
        self.window.request_redraw();
        true
    }

    pub(super) fn drag_terminal_selection(&mut self, pos: PhysicalPosition<f64>) -> bool {
        if !self.terminal.selecting() {
            return false;
        }
        if let Some(cell) = self.terminal_cell_at(pos) {
            self.terminal.update_selection(cell);
            self.window.request_redraw();
        }
        true
    }

    pub(super) fn terminal_selection_text(&self) -> Option<String> {
        let selection = self.terminal.selection?;
        let snapshot = self.terminal.snapshot.as_ref()?;
        Some(selected_text(&snapshot.cells, selection))
    }

    pub(super) fn terminal_body(&self) -> Option<Bounds> {
        let panel = self.terminal_bounds()?;
        let s = self.scale();
        Some(Bounds::new(
            panel.x + 12.0 * s,
            panel.y + (HEADER + TAB_ROW + 5.0) * s,
            (panel.w - 24.0 * s).max(1.0),
            (panel.h - (HEADER + TAB_ROW + 10.0) * s).max(1.0),
        ))
    }

    fn terminal_grid(&self) -> (u16, u16) {
        let Some(body) = self.terminal_body() else {
            return (10, 80);
        };
        (
            ((body.h / (ROW_HEIGHT * self.scale())).floor() as u16).clamp(1, 200),
            ((body.w / (CELL_WIDTH * self.scale())).floor() as u16).clamp(1, 500),
        )
    }

    pub(super) fn terminal_active(&self) -> bool {
        self.terminal.focused
            && self.terminal_bounds().is_some()
            && self.menu_size().1 == 0.0
            && self.tree_menu.is_none()
            && !self.find_focused
            && self.goto.is_none()
    }

    pub(super) fn in_terminal(&self, pos: PhysicalPosition<f64>) -> bool {
        self.terminal_bounds()
            .is_some_and(|bounds| bounds.contains(pos.x as f32, pos.y as f32))
    }

    pub(super) fn scroll_terminal(&mut self, delta: f32, pos: PhysicalPosition<f64>) {
        self.terminal.clear_selection();
        let scale = self.scale();
        let (rows, cols) = self.terminal_grid();
        // Pointer cell for mouse reports; apps that track the mouse ignore
        // reports outside their scrollable pane anyway.
        let cell = self.terminal_body().map(|body| {
            let col = ((pos.x as f32 - body.x) / (CELL_WIDTH * scale)).floor() as i32;
            let row = ((pos.y as f32 - body.y) / (ROW_HEIGHT * scale)).floor() as i32;
            (
                row.clamp(0, i32::from(rows) - 1) as u16,
                col.clamp(0, i32::from(cols) - 1) as u16,
            )
        });
        let Some(tab) = self.terminal.current_mut() else {
            return;
        };
        tab.wheel_remainder += delta / (ROW_HEIGHT * scale);
        let lines = tab.wheel_remainder.trunc() as i32;
        if lines == 0 {
            return;
        }
        tab.wheel_remainder -= lines as f32;
        let Some(session) = &tab.session else {
            return;
        };
        // Alternate-screen TUIs (opencode, Codex, ...) have no scrollback:
        // forward the wheel to the app, which scrolls its own viewport.
        let forwarded = cell
            .map(|(row, col)| terminal::wheel_bytes(lines, row, col, session.input_modes()))
            .filter(|bytes| !bytes.is_empty());
        match forwarded {
            Some(bytes) => {
                let _ = session.write(bytes);
            }
            None => session.scroll(lines),
        }
        self.terminal.dirty = true;
        self.window.request_redraw();
    }

    pub(super) fn over_terminal_divider(&self, pos: PhysicalPosition<f64>) -> bool {
        self.terminal_bounds().is_some_and(|bounds| {
            pos.x as f32 >= bounds.x
                && pos.x as f32 <= bounds.right()
                && (pos.y as f32 - bounds.y).abs() <= 4.0 * self.scale()
        })
    }

    pub(super) fn toggle_terminal(&mut self) {
        self.terminal_open = !self.terminal_open;
        self.terminal.focused = self.terminal_open;
        if !self.terminal_open {
            self.terminal.clear_selection();
        }
        self.preedit.clear();
        if self.terminal_open {
            self.close_menus();
            self.close_find();
            if self.terminal.sessions.is_empty() {
                self.new_terminal();
            }
        }
        self.ensure_cursor_visible();
        self.window.request_redraw();
    }

    pub(super) fn new_terminal(&mut self) {
        self.close_menus();
        self.close_find();
        self.preedit.clear();
        self.terminal_open = true;
        self.terminal.focused = true;
        self.terminal.push();
        self.start_terminal();
        self.ensure_cursor_visible();
        self.window.request_redraw();
    }

    fn start_terminal(&mut self) {
        let Some(tab) = self.terminal.current_mut() else {
            return;
        };
        tab.session = None;
        tab.error = None;
        tab.wheel_remainder = 0.0;
        let terminal_id = tab.id;
        self.terminal.invalidate();
        let directory = self
            .project_dir
            .clone()
            .or_else(|| std::env::current_dir().ok())
            .or_else(|| std::env::var_os("HOME").map(PathBuf::from));
        let Some(directory) = directory else {
            self.terminal.current_mut().unwrap().error = Some(
                "Could not determine a working directory. Open a folder and press Restart.".into(),
            );
            return;
        };
        let proxy = self.event_proxy.clone();
        let id = self.window.id();
        let (rows, cols) = self.terminal_grid();
        match Terminal::spawn(&directory, rows, cols, move || {
            let _ = proxy.send_event(Wake::TerminalReady(id, terminal_id));
        }) {
            Ok(session) => {
                self.terminal.current_mut().unwrap().session = Some(session);
            }
            Err(error) => {
                self.terminal.current_mut().unwrap().error =
                    Some(format!("Could not start terminal: {error}"))
            }
        }
        self.terminal.dirty = true;
        self.terminal.focused = true;
    }

    fn terminal_buttons(&self) -> Option<[(TerminalControl, Bounds); 4]> {
        let panel = self.terminal_bounds()?;
        let s = self.scale();
        let y = panel.y + 3.0 * s;
        Some([
            (
                TerminalControl::New,
                Bounds::new(panel.right() - 238.0 * s, y, 52.0 * s, 28.0 * s),
            ),
            (
                TerminalControl::Copy,
                Bounds::new(panel.right() - 182.0 * s, y, 50.0 * s, 28.0 * s),
            ),
            (
                TerminalControl::Restart,
                Bounds::new(panel.right() - 128.0 * s, y, 64.0 * s, 28.0 * s),
            ),
            (
                TerminalControl::Hide,
                Bounds::new(panel.right() - 60.0 * s, y, 52.0 * s, 28.0 * s),
            ),
        ])
    }

    pub(super) fn over_terminal_control(&self, pos: PhysicalPosition<f64>) -> bool {
        let (x, y) = (pos.x as f32, pos.y as f32);
        self.terminal_buttons()
            .is_some_and(|buttons| buttons.iter().any(|(_, bounds)| bounds.contains(x, y)))
            || self.terminal_bounds().is_some_and(|panel| {
                let tabs = tab_strip(
                    panel,
                    self.scale(),
                    self.terminal.sessions.len(),
                    self.terminal.active,
                );
                tabs.tabs.iter().any(|(_, bounds)| bounds.contains(x, y))
                    || tabs.navigation.is_some_and(|(previous, next)| {
                        previous.contains(x, y) || next.contains(x, y)
                    })
            })
    }

    pub(super) fn terminal_output_ready(&mut self, terminal_id: u64) {
        if self
            .terminal
            .current()
            .is_some_and(|tab| tab.id == terminal_id)
        {
            self.terminal.dirty = true;
            if self.terminal_open {
                self.window.request_redraw();
            }
        }
    }

    fn select_terminal(&mut self, index: usize) {
        self.preedit.clear();
        self.terminal.select(index);
        self.terminal.focused = true;
        self.blink_on = true;
        self.last_blink = Instant::now();
        self.window.request_redraw();
    }

    fn close_terminal(&mut self, index: usize) {
        self.preedit.clear();
        self.terminal.close(index);
        if self.terminal.sessions.is_empty() {
            self.terminal_open = false;
            self.terminal.focused = false;
        }
        self.clamp_scroll();
        self.window.request_redraw();
    }

    pub(super) fn click_terminal(&mut self, pos: PhysicalPosition<f64>) -> bool {
        if !self.in_terminal(pos) {
            return false;
        }
        self.terminal.focused = true;
        self.preedit.clear();
        self.find_focused = false;
        self.find_return = None;
        self.goto = None;
        if let Some(buttons) = self.terminal_buttons() {
            if let Some((control, _)) = buttons
                .into_iter()
                .find(|(_, bounds)| bounds.contains(pos.x as f32, pos.y as f32))
            {
                match control {
                    TerminalControl::New => self.new_terminal(),
                    TerminalControl::Copy => self.copy_terminal(),
                    TerminalControl::Restart => self.start_terminal(),
                    TerminalControl::Hide => self.toggle_terminal(),
                }
                self.window.request_redraw();
                return true;
            }
        }
        let tabs = tab_strip(
            self.terminal_bounds().unwrap(),
            self.scale(),
            self.terminal.sessions.len(),
            self.terminal.active,
        );
        if let Some((index, bounds)) = tabs
            .tabs
            .into_iter()
            .find(|(_, bounds)| bounds.contains(pos.x as f32, pos.y as f32))
        {
            if tab_close(bounds, self.scale()).contains(pos.x as f32, pos.y as f32) {
                self.close_terminal(index);
            } else {
                self.select_terminal(index);
            }
        } else if let Some((previous, next)) = tabs.navigation {
            if previous.contains(pos.x as f32, pos.y as f32) {
                self.select_terminal(self.terminal.active.saturating_sub(1));
            } else if next.contains(pos.x as f32, pos.y as f32) {
                self.select_terminal(
                    (self.terminal.active + 1).min(self.terminal.sessions.len().saturating_sub(1)),
                );
            }
        }
        if self.in_terminal_text(pos) {
            self.start_terminal_selection(pos);
        }
        self.window.request_redraw();
        true
    }

    fn copy_terminal(&mut self) {
        let text = self.terminal_selection_text().or_else(|| {
            self.terminal
                .session()
                .map(|session| session.snapshot().contents)
        });
        let Some(text) = text else {
            return;
        };
        if let Err(error) = self
            .clipboard()
            .and_then(|clipboard| clipboard.set_text(text))
        {
            self.clipboard_error(error);
        }
    }

    pub(super) fn write_terminal(&mut self, bytes: Vec<u8>) {
        self.terminal.clear_selection();
        if let Some(session) = self.terminal.session() {
            if let Err(error) = session.write(bytes) {
                self.terminal.current_mut().unwrap().error = Some(error);
            } else {
                self.terminal.current_mut().unwrap().error = None;
            }
        }
        self.terminal.dirty = true;
        self.blink_on = true;
        self.last_blink = Instant::now();
        self.window.request_redraw();
    }

    pub(super) fn paste_terminal(&mut self, text: &str) {
        let bracketed = self
            .terminal
            .session()
            .is_some_and(|session| session.input_modes().bracketed_paste);
        self.write_terminal(terminal::paste_bytes(text, bracketed));
    }

    /// Returns true when input belongs to the terminal, before editor shortcuts see it.
    pub(super) fn terminal_key(&mut self, ev: &KeyEvent) -> bool {
        if !self.terminal_active() {
            return false;
        }
        if self.modifiers_control
            && matches!(
                ev.logical_key,
                Key::Named(NamedKey::PageUp | NamedKey::PageDown)
            )
        {
            let count = self.terminal.sessions.len();
            if count > 0 {
                let step = if ev.logical_key == Key::Named(NamedKey::PageUp) {
                    count - 1
                } else {
                    1
                };
                self.select_terminal((self.terminal.active + step) % count);
            }
            return true;
        }
        let shortcut = if cfg!(target_os = "macos") {
            self.modifiers_super
        } else {
            self.modifiers_control && self.modifiers_shift
        };
        if shortcut {
            if let Key::Character(key) = &ev.logical_key {
                match key.to_ascii_lowercase().as_str() {
                    "c" => {
                        self.copy_terminal();
                        return true;
                    }
                    "v" => {
                        self.paste();
                        return true;
                    }
                    // These continue through the normal window and workspace shortcuts.
                    "p" | "b" | "q" | "w" | "n" | "o" | "s" | "f" | "l" | "t" | "e" | "=" | "+"
                    | "-" | "0" | "m" => return false,
                    _ => {}
                }
            }
            return true;
        }
        if self.modifiers_shift
            && matches!(
                ev.logical_key,
                Key::Named(NamedKey::PageUp | NamedKey::PageDown)
            )
        {
            if let Some(session) = self.terminal.session() {
                let up = ev.logical_key == Key::Named(NamedKey::PageUp);
                if session.input_modes().alternate_screen {
                    // No local scrollback to page in the alternate screen;
                    // let the app page its own content (Codex/opencode bind
                    // PageUp/PageDown to transcript scrolling).
                    let _ = session.write(if up {
                        b"\x1b[5~".to_vec()
                    } else {
                        b"\x1b[6~".to_vec()
                    });
                } else {
                    let rows = self.terminal_grid().0 as i32;
                    session.scroll(if up { rows } else { -rows });
                }
                self.terminal.dirty = true;
                self.window.request_redraw();
            }
            return true;
        }
        if !self.preedit.is_empty() {
            return true;
        }
        let application = self
            .terminal
            .session()
            .is_some_and(|session| session.input_modes().application_cursor);
        if let Some(bytes) = terminal::key_bytes(
            &ev.logical_key,
            ev.text.as_deref(),
            self.modifiers_control,
            self.modifiers_alt,
            self.modifiers_shift,
            application,
        ) {
            self.write_terminal(bytes);
        }
        true
    }

    pub(super) fn prepare_terminal(&mut self) {
        if self.terminal_bounds().is_none() {
            return;
        }
        let (rows, cols) = self.terminal_grid();
        let s = self.scale();
        let changed = self.terminal.layout != (rows, cols, s);
        if changed {
            for tab in &mut self.terminal.sessions {
                if let Some(session) = &mut tab.session {
                    if let Err(error) = session.resize(rows, cols) {
                        tab.error = Some(format!("Could not resize terminal: {error}"));
                    }
                }
            }
        }
        if self.terminal.dirty || changed {
            let next = self.terminal.session().map(Terminal::render_snapshot);
            let old = self.terminal.snapshot.take();
            let old_buffers = std::mem::take(&mut self.terminal.buffers);
            if let (Some(snapshot), Some(fs)) = (&next, self.renderer.font_system.as_mut()) {
                let mut old_buffers = old_buffers.into_iter();
                self.terminal.buffers = snapshot
                    .cells
                    .iter()
                    .enumerate()
                    .map(|(index, row)| {
                        let previous = old_buffers.next();
                        if !changed && old.as_ref().and_then(|s| s.cells.get(index)) == Some(row) {
                            if let Some(buffer) = previous {
                                return buffer;
                            }
                        }
                        shape_row(fs, row, s)
                    })
                    .collect();
            }
            self.terminal.snapshot = next;
            self.terminal.layout = (rows, cols, s);
            self.terminal.dirty = false;
        }
        self.terminal.preedit = if self.terminal_active() && !self.preedit.is_empty() {
            self.renderer.font_system.as_mut().map(|fs| {
                Self::shape_line(
                    fs,
                    &self.preedit,
                    FONT_SIZE * s,
                    ROW_HEIGHT * s,
                    None,
                    Theme::Dark,
                )
            })
        } else {
            None
        };
    }

    pub(super) fn draw_terminal(&self, rects: &mut Vec<Rect>, labels: &mut Vec<Label>) {
        let Some(panel) = self.terminal_bounds() else {
            return;
        };
        let s = self.scale();
        let p = self.palette;
        panel.fill(rects, 0.0, terminal_background());
        Bounds::new(panel.x, panel.y, panel.w, HEADER * s).fill(rects, 0.0, p.panel);
        Bounds::new(panel.x, panel.y, panel.w, s).fill(
            rects,
            0.0,
            if self.terminal_active() {
                p.accent
            } else {
                p.border
            },
        );
        let buttons = self.terminal_buttons().unwrap();
        let title_right = buttons[0].1.x - 8.0 * s;
        let title = if panel.w < 440.0 * s {
            "Terminal".into()
        } else {
            let directory = self
                .terminal
                .session()
                .map(|session| session.directory.display().to_string())
                .unwrap_or_default();
            format!(
                "Terminal  ·  {}",
                fit_monospace(
                    &directory,
                    ((title_right - panel.x) / (7.0 * s) - 14.0).max(0.0) as usize
                )
            )
        };
        let message = self
            .terminal
            .current()
            .and_then(|tab| tab.error.as_deref())
            .or_else(|| self.terminal.snapshot.as_ref()?.status.as_deref());
        let title = message.map_or(title, |message| {
            fit_monospace(
                message,
                ((title_right - panel.x - 12.0 * s) / (7.0 * s)).max(0.0) as usize,
            )
        });
        labels.push(
            Bounds::new(
                panel.x + 12.0 * s,
                panel.y,
                (title_right - panel.x - 12.0 * s).max(0.0),
                HEADER * s,
            )
            .label(title, if message.is_some() { p.warning } else { p.text })
            .styled(LabelStyle::Strong),
        );
        for (control, button) in buttons {
            if self.hovered(button) {
                button.fill(rects, 4.0 * s, p.hover);
            }
            labels.push(button.label(control.label(), p.muted).centered());
        }
        let strip = Bounds::new(panel.x, panel.y + HEADER * s, panel.w, TAB_ROW * s);
        strip.fill(rects, 0.0, p.panel);
        let tabs = tab_strip(panel, s, self.terminal.sessions.len(), self.terminal.active);
        for (index, bounds) in tabs.tabs {
            let tab = &self.terminal.sessions[index];
            if index == self.terminal.active {
                bounds.fill(rects, 0.0, p.selected);
                Bounds::new(bounds.x, bounds.bottom() - 2.0 * s, bounds.w, 2.0 * s)
                    .fill(rects, 0.0, p.accent);
            } else if self.hovered(bounds) {
                bounds.fill(rects, 0.0, p.hover);
            }
            let close = tab_close(bounds, s);
            labels.push(
                Bounds::new(
                    bounds.x + 9.0 * s,
                    bounds.y,
                    (bounds.w - 34.0 * s).max(0.0),
                    bounds.h,
                )
                .label(
                    format!("Terminal {}", tab.id),
                    if index == self.terminal.active {
                        p.text
                    } else {
                        p.muted
                    },
                ),
            );
            if self.hovered(close) {
                close.fill(rects, 4.0 * s, p.hover);
            }
            labels.push(close.label("×", p.muted).centered());
        }
        if let Some((previous, next)) = tabs.navigation {
            for (bounds, text) in [(previous, "‹"), (next, "›")] {
                if self.hovered(bounds) {
                    bounds.fill(rects, 4.0 * s, p.hover);
                }
                labels.push(bounds.label(text, p.muted).centered());
            }
        }
        let body = self.terminal_body().unwrap();
        if let Some(snapshot) = &self.terminal.snapshot {
            let selection = self.terminal.selection;
            for (row, cells) in snapshot.cells.iter().enumerate() {
                for (col, cell) in cells.iter().enumerate() {
                    let (_, bg) = cell_colors(cell);
                    let x = body.x + col as f32 * CELL_WIDTH * s;
                    let y = body.y + row as f32 * ROW_HEIGHT * s;
                    if bg != terminal_background() {
                        rects.push(Rect::new(x, y, CELL_WIDTH * s, ROW_HEIGHT * s, bg));
                    }
                    let selected = selection.is_some_and(|selection| {
                        selection.contains(row, col)
                            || (cell.is_wide_continuation()
                                && col > 0
                                && selection.contains(row, col - 1))
                    });
                    if selected {
                        rects.push(Rect::new(x, y, CELL_WIDTH * s, ROW_HEIGHT * s, p.selection));
                    }
                    if cell.underline() {
                        rects.push(Rect::new(
                            x,
                            y + (ROW_HEIGHT - 2.0) * s,
                            CELL_WIDTH * s,
                            s,
                            color_fill(cell_colors(cell).0),
                        ));
                    }
                }
            }
            if self.terminal_active() && self.blink_on {
                if let Some((row, col)) = snapshot.cursor {
                    rects.push(Rect::new(
                        body.x
                            + col as f32 * CELL_WIDTH * s
                            + self
                                .terminal
                                .preedit
                                .as_ref()
                                .map_or(0.0, Self::buffer_width),
                        body.y + row as f32 * ROW_HEIGHT * s,
                        2.0 * s,
                        ROW_HEIGHT * s,
                        p.caret,
                    ));
                }
            }
            if let (Some(preedit), Some((row, col))) = (&self.terminal.preedit, snapshot.cursor) {
                let x = body.x + col as f32 * CELL_WIDTH * s;
                let width = Self::buffer_width(preedit).min((body.right() - x).max(0.0));
                rects.push(Rect::new(
                    x,
                    body.y + (row as f32 * ROW_HEIGHT + ROW_HEIGHT - 2.0) * s,
                    width,
                    s,
                    p.caret,
                ));
            }
            if snapshot.scrolled {
                labels.push(
                    Bounds::new(
                        body.right() - 180.0 * s,
                        panel.bottom() - 24.0 * s,
                        175.0 * s,
                        20.0 * s,
                    )
                    .label("Scrollback · type to return", Color::rgb(154, 161, 173))
                    .right_aligned(),
                );
            }
        }
    }
}

struct TabStrip {
    tabs: Vec<(usize, Bounds)>,
    navigation: Option<(Bounds, Bounds)>,
}

fn tab_strip(panel: Bounds, scale: f32, count: usize, active: usize) -> TabStrip {
    if count == 0 {
        return TabStrip {
            tabs: Vec::new(),
            navigation: None,
        };
    }
    let available = (panel.w - 16.0 * scale).max(scale);
    let overflow = count as f32 * 120.0 * scale > available;
    let navigation_width = if overflow { 56.0 * scale } else { 0.0 };
    let width = (available - navigation_width).max(scale);
    let visible = ((width / (120.0 * scale)).floor() as usize)
        .max(1)
        .min(count);
    let first = active.min(count - 1) / visible * visible;
    let tab_width = (width / visible as f32).min(150.0 * scale);
    let top = panel.y + HEADER * scale;
    TabStrip {
        tabs: (first..(first + visible).min(count))
            .enumerate()
            .map(|(slot, index)| {
                let origin = panel.x + 8.0 * scale;
                let left = (origin + slot as f32 * tab_width).round();
                let right = (origin + (slot + 1) as f32 * tab_width)
                    .round()
                    .min((origin + width).floor());
                (index, Bounds::new(left, top, right - left, TAB_ROW * scale))
            })
            .collect(),
        navigation: overflow.then(|| {
            (
                Bounds::new(
                    panel.right() - 64.0 * scale,
                    top,
                    28.0 * scale,
                    TAB_ROW * scale,
                ),
                Bounds::new(
                    panel.right() - 36.0 * scale,
                    top,
                    28.0 * scale,
                    TAB_ROW * scale,
                ),
            )
        }),
    }
}

fn tab_close(tab: Bounds, scale: f32) -> Bounds {
    Bounds::new(
        tab.right() - 24.0 * scale,
        tab.y + 3.0 * scale,
        20.0 * scale,
        tab.h - 6.0 * scale,
    )
}

fn shape_row(fs: &mut FontSystem, row: &[vt100::Cell], scale: f32) -> CbBuffer {
    let font_size = FONT_SIZE * scale;
    let mut buffer = CbBuffer::new(fs, Metrics::new(font_size, ROW_HEIGHT * scale));
    buffer.set_wrap(fs, Wrap::None);
    // cosmic-text rounds monospace advances to a whole number of em widths
    // per font size, which at fractional scales would drift off the
    // CELL_WIDTH grid; pre-scale the request so the rounded advance lands
    // exactly on it.
    let cell = CELL_WIDTH * scale;
    buffer.set_monospace_width(fs, Some(cell * font_size / font_size.round()));
    let attrs = Attrs::new().family(Family::Monospace);
    buffer.set_rich_text(
        fs,
        row.iter()
            .filter(|cell| !cell.is_wide_continuation())
            .map(|cell| {
                let (fg, _) = cell_colors(cell);
                (
                    if cell.has_contents() {
                        cell.contents()
                    } else {
                        " "
                    },
                    attrs
                        .clone()
                        .color(fg)
                        .weight(if cell.bold() {
                            Weight::BOLD
                        } else {
                            Weight::NORMAL
                        })
                        .style(if cell.italic() {
                            glyphon::Style::Italic
                        } else {
                            glyphon::Style::Normal
                        }),
                )
            }),
        &attrs,
        Shaping::Advanced,
        None,
    );
    buffer.shape_until_scroll(fs, false);
    buffer
}

impl TerminalPanel {
    pub(super) fn areas(&self, body: Bounds, s: f32) -> Vec<TextArea<'_>> {
        let bounds = TextBounds {
            left: body.x.ceil() as i32,
            top: body.y.ceil() as i32,
            right: body.right().floor() as i32,
            bottom: body.bottom().floor() as i32,
        };
        let mut areas: Vec<_> = self
            .buffers
            .iter()
            .enumerate()
            .map(|(row, buffer)| TextArea {
                buffer,
                left: body.x,
                top: body.y + row as f32 * ROW_HEIGHT * s,
                scale: 1.0,
                bounds,
                default_color: FOREGROUND,
                custom_glyphs: &[],
            })
            .collect();
        if let (Some(buffer), Some((row, col))) = (
            &self.preedit,
            self.snapshot.as_ref().and_then(|snapshot| snapshot.cursor),
        ) {
            areas.push(TextArea {
                buffer,
                left: body.x + col as f32 * CELL_WIDTH * s,
                top: body.y + row as f32 * ROW_HEIGHT * s,
                scale: 1.0,
                bounds,
                default_color: FOREGROUND,
                custom_glyphs: &[],
            });
        }
        areas
    }
}

fn selected_text(cells: &[Vec<vt100::Cell>], selection: TerminalSelection) -> String {
    let (start, end) = selection.ordered();
    let mut lines = Vec::new();
    for row in start.row..=end.row {
        let Some(row_cells) = cells.get(row) else {
            continue;
        };
        if row_cells.is_empty() {
            lines.push(String::new());
            continue;
        }
        let first = if row == start.row {
            start.col.min(row_cells.len() - 1)
        } else {
            0
        };
        let last = if row == end.row {
            end.col.min(row_cells.len() - 1)
        } else {
            row_cells.len() - 1
        };
        let mut line = String::new();
        if first <= last {
            for cell in &row_cells[first..=last] {
                if cell.is_wide_continuation() {
                    continue;
                }
                if cell.has_contents() {
                    line.push_str(cell.contents());
                } else {
                    line.push(' ');
                }
            }
        }
        lines.push(line.trim_end_matches(' ').to_owned());
    }
    lines.join("\n")
}

fn terminal_background() -> [f32; 4] {
    color_fill(Color::rgb(22, 24, 29))
}

fn color_fill(color: Color) -> [f32; 4] {
    let channel = |c: u8| {
        let c = f32::from(c) / 255.0;
        if c <= 0.04045 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    };
    [
        channel(color.r()),
        channel(color.g()),
        channel(color.b()),
        1.0,
    ]
}

fn ansi_color(color: vt100::Color, default: Color, bold: bool) -> Color {
    match color {
        vt100::Color::Default => default,
        vt100::Color::Rgb(r, g, b) => Color::rgb(r, g, b),
        vt100::Color::Idx(mut index) => {
            if bold && index < 8 {
                index += 8;
            }
            const BASE: [u32; 16] = [
                0x20232b, 0xe06c75, 0x98c379, 0xe5c07b, 0x61afef, 0xc678dd, 0x56b6c2, 0xd7dae0,
                0x858d9b, 0xff8a92, 0xb5e890, 0xffdb96, 0x8ab4ff, 0xe1a2f3, 0x7cdae5, 0xffffff,
            ];
            if index < 16 {
                let hex = BASE[index as usize];
                Color::rgb((hex >> 16) as u8, (hex >> 8) as u8, hex as u8)
            } else if index < 232 {
                let value = index - 16;
                let component = |x| if x == 0 { 0 } else { 55 + x * 40 };
                Color::rgb(
                    component(value / 36),
                    component(value / 6 % 6),
                    component(value % 6),
                )
            } else {
                let gray = 8 + (index - 232) * 10;
                Color::rgb(gray, gray, gray)
            }
        }
    }
}

fn cell_colors(cell: &vt100::Cell) -> (Color, [f32; 4]) {
    let mut fg = ansi_color(cell.fgcolor(), FOREGROUND, cell.bold());
    let mut bg = ansi_color(cell.bgcolor(), Color::rgb(22, 24, 29), false);
    if cell.inverse() {
        std::mem::swap(&mut fg, &mut bg);
    }
    if cell.dim() {
        fg = Color::rgb(fg.r() / 2, fg.g() / 2, fg.b() / 2);
    }
    (fg, color_fill(bg))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn screen_cells(parser: &mut vt100::Parser) -> Vec<Vec<vt100::Cell>> {
        let screen = parser.screen();
        let (rows, cols) = screen.size();
        (0..rows)
            .map(|row| {
                (0..cols)
                    .filter_map(|col| screen.cell(row, col).cloned())
                    .collect()
            })
            .collect()
    }

    #[test]
    fn terminal_selection_copies_rows_and_handles_wide_cells() {
        let mut parser = vt100::Parser::new(4, 16, 0);
        parser.process("hello world\r\nsecond line\r\nđi tiếng".as_bytes());
        let cells = screen_cells(&mut parser);
        let selection = TerminalSelection {
            anchor: CellPos { row: 0, col: 6 },
            head: CellPos { row: 1, col: 5 },
        };
        assert_eq!(selected_text(&cells, selection), "world\nsecond");
        let reversed = TerminalSelection {
            anchor: selection.head,
            head: selection.anchor,
        };
        assert_eq!(selected_text(&cells, reversed), "world\nsecond");
        let wide = TerminalSelection {
            anchor: CellPos { row: 2, col: 0 },
            head: CellPos { row: 2, col: 7 },
        };
        assert_eq!(selected_text(&cells, wide), "đi tiếng");
    }

    #[test]
    fn terminal_selection_drag_survives_motion_and_clears_single_clicks() {
        let mut panel = TerminalPanel::default();
        panel.begin_selection(CellPos { row: 0, col: 1 });
        panel.update_selection(CellPos { row: 0, col: 3 });
        assert!(panel.selecting());
        assert_eq!(
            panel.selection.unwrap().ordered(),
            (CellPos { row: 0, col: 1 }, CellPos { row: 0, col: 3 })
        );
        panel.finish_selection();
        assert!(!panel.selecting());
        assert!(panel.selection.is_some());
        panel.begin_selection(CellPos { row: 1, col: 2 });
        panel.finish_selection();
        assert!(panel.selection.is_none());
    }

    #[test]
    fn switching_terminals_preserves_their_errors_and_scroll_state() {
        let mut panel = TerminalPanel::default();
        panel.push();
        panel.current_mut().unwrap().error = Some("first shell".into());
        panel.current_mut().unwrap().wheel_remainder = 0.75;
        panel.push();
        panel.current_mut().unwrap().error = Some("second shell".into());
        assert_eq!(panel.current().unwrap().id, 2);
        panel.select(0);
        assert_eq!(
            panel.current().unwrap().error.as_deref(),
            Some("first shell")
        );
        assert_eq!(panel.current().unwrap().wheel_remainder, 0.75);
        panel.select(1);
        assert_eq!(
            panel.current().unwrap().error.as_deref(),
            Some("second shell")
        );
        panel.select(100);
        assert_eq!(panel.current().unwrap().id, 2);
    }

    #[test]
    fn closing_terminals_preserves_the_selected_session_and_never_reuses_ids() {
        let mut panel = TerminalPanel::default();
        for _ in 0..3 {
            panel.push();
        }
        panel.close(0);
        assert_eq!(panel.current().unwrap().id, 3);
        assert_eq!(panel.active, 1);
        panel.close(1);
        assert_eq!(panel.current().unwrap().id, 2);
        panel.close(0);
        assert!(panel.current().is_none());
        panel.close(0);
        panel.push();
        assert_eq!(panel.current().unwrap().id, 4);
        panel.push();
        panel.select(0);
        panel.close(0);
        assert_eq!(panel.current().unwrap().id, 5);
    }

    #[test]
    fn terminal_tabs_keep_the_active_tab_visible_without_overlapping_controls() {
        for scale in [1.0, 1.5, 2.0] {
            for width in [300.0, 320.0, 480.0, 960.0, 1920.0] {
                let panel = Bounds::new(100.0 * scale, 250.0 * scale, width * scale, 260.0 * scale);
                for count in [1, 2, 3, 8, 30] {
                    for active in 0..count {
                        let strip = tab_strip(panel, scale, count, active);
                        assert!(strip.tabs.iter().any(|(index, _)| *index == active));
                        let right = strip
                            .navigation
                            .map_or(panel.right(), |(previous, _)| previous.x);
                        let mut previous_right = panel.x;
                        for (_, tab) in strip.tabs {
                            assert!(tab.x >= previous_right && tab.right() <= right, "scale {scale}, width {width}, count {count}, active {active}, tab {}..{}, previous {previous_right}, limit {right}", tab.x, tab.right());
                            let close = tab_close(tab, scale);
                            assert!(close.x >= tab.x && close.right() <= tab.right());
                            previous_right = tab.right();
                        }
                        if let Some((previous, next)) = strip.navigation {
                            assert!(previous.right() <= next.x && next.right() <= panel.right());
                        }
                    }
                }
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn terminal_tabs_route_input_to_independent_shells_and_close_only_one() {
        use portable_pty::CommandBuilder;
        let directory = tempfile::tempdir().unwrap();
        let mut panel = TerminalPanel::default();
        for label in ["FIRST", "SECOND"] {
            let mut command = CommandBuilder::new("/bin/sh");
            command.cwd(directory.path());
            command.env("NIB_TEST_SHELL", label);
            command.args(["-c", "stty -echo; printf '%s_READY\\n' \"$NIB_TEST_SHELL\"; while IFS= read -r line; do printf '%s:%s\\n' \"$NIB_TEST_SHELL\" \"$line\"; done"]);
            let session =
                Terminal::spawn_command(directory.path(), 8, 80, command, Arc::new(|| {})).unwrap();
            panel.push();
            panel.current_mut().unwrap().session = Some(session);
        }
        fn wait_for(panel: &TerminalPanel, index: usize, text: &str) -> String {
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                let contents = panel.sessions[index]
                    .session
                    .as_ref()
                    .unwrap()
                    .snapshot()
                    .contents;
                if contents.contains(text) {
                    return contents;
                }
                assert!(Instant::now() < deadline, "missing {text}: {contents}");
                std::thread::sleep(Duration::from_millis(10));
            }
        }
        wait_for(&panel, 0, "FIRST_READY");
        wait_for(&panel, 1, "SECOND_READY");
        panel.select(0);
        panel.session().unwrap().write(b"alpha\r".to_vec()).unwrap();
        panel.select(1);
        panel.session().unwrap().write(b"beta\r".to_vec()).unwrap();
        let first = wait_for(&panel, 0, "FIRST:alpha");
        let second = wait_for(&panel, 1, "SECOND:beta");
        assert!(!first.contains("beta") && !second.contains("alpha"));
        panel.close(0);
        assert_eq!(panel.current().unwrap().id, 2);
        panel
            .session()
            .unwrap()
            .write(b"still-running\r".to_vec())
            .unwrap();
        wait_for(&panel, 0, "SECOND:still-running");
    }

    #[test]
    fn colored_terminal_text_keeps_its_cell_positions_at_each_display_scale() {
        let mut fonts = Renderer::embedded_fonts();
        let mut parser = vt100::Parser::new(1, 30, 0);
        parser.process("tiếng \x1b[1;31mviệt\x1b[0m => done".as_bytes());
        let row: Vec<_> = (0..30)
            .map(|col| parser.screen().cell(0, col).unwrap().clone())
            .collect();
        for scale in [1.0, 1.5, 2.0] {
            let buffer = shape_row(&mut fonts, &row, scale);
            let run = buffer.layout_runs().next().unwrap();
            assert!(
                (Editor::buffer_width(&buffer) - 30.0 * CELL_WIDTH * scale).abs() < 0.1,
                "width {}, scale {}, glyphs {:?}",
                Editor::buffer_width(&buffer),
                scale,
                run.glyphs
                    .iter()
                    .map(|g| (g.start, g.end, g.x, g.w))
                    .collect::<Vec<_>>()
            );
            let red = run
                .glyphs
                .iter()
                .find(|glyph| glyph.start == "tiếng ".len())
                .unwrap();
            assert_eq!(
                red.color_opt,
                Some(ansi_color(vt100::Color::Idx(1), FOREGROUND, true))
            );
            assert!((red.x - 6.0 * CELL_WIDTH * scale).abs() < 0.1);
            assert_eq!(fonts.db().face(red.font_id).unwrap().weight, Weight::BOLD);
        }
    }
}
