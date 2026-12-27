use super::*;
use crate::workspace::{delete_entry, move_entry, relocated_path, rename_target};
use std::collections::HashSet;
use std::io::{self, Write};

const MIN_SIDEBAR_WIDTH: f32 = 128.0;
const DEFAULT_SIDEBAR_WIDTH: f32 = 220.0;
pub(super) const DEFAULT_TREE_FONT_SIZE: f32 = 13.0;
const MIN_TREE_FONT_SIZE: f32 = 10.0;
const MAX_TREE_FONT_SIZE: f32 = 22.0;

pub(super) struct SidebarSettings {
    pub(super) width: f32,
    pub(super) font_size: f32,
}

impl Default for SidebarSettings {
    fn default() -> Self {
        Self {
            width: DEFAULT_SIDEBAR_WIDTH,
            font_size: DEFAULT_TREE_FONT_SIZE,
        }
    }
}

impl SidebarSettings {
    pub(super) fn load() -> Self {
        let text =
            fs::read_to_string(safety::support_dir().join("sidebar.txt")).unwrap_or_default();
        let mut values = text
            .split_whitespace()
            .map(|value| value.parse::<f32>().ok().filter(|size| size.is_finite()));
        let mut settings = Self::default();
        if let Some(Some(width)) = values.next() {
            settings.width = width.max(MIN_SIDEBAR_WIDTH);
        }
        if let Some(Some(font_size)) = values.next() {
            settings.font_size = font_size.clamp(MIN_TREE_FONT_SIZE, MAX_TREE_FONT_SIZE);
        }
        settings
    }

    fn save(&self) -> io::Result<()> {
        safety::atomic_write_private(&safety::support_dir().join("sidebar.txt"), |file| {
            writeln!(file, "{} {}", self.width, self.font_size)
        })
    }
}

const MENU_ITEM_H: f32 = 29.0;
const MENU_INSET: f32 = 5.0;
const DELETE_LABEL: &str = if cfg!(target_os = "macos") {
    "Move to Trash…"
} else {
    "Delete…"
};

#[derive(Clone, Copy)]
enum Action {
    NewFile,
    NewFolder,
    CopyPath,
    CopyRelativePath,
    Rename,
    Move,
    Delete,
    RemoveFolder,
    Refresh,
    LargerText,
    SmallerText,
}

const ITEM_ACTIONS: &[(Action, &str)] = &[
    (Action::NewFile, "New File Here…"),
    (Action::NewFolder, "New Folder Here…"),
    (Action::CopyPath, "Copy Path"),
    (Action::CopyRelativePath, "Copy Relative Path"),
    (Action::Rename, "Rename"),
    (Action::Move, "Move to Folder…"),
    (Action::Delete, DELETE_LABEL),
    (Action::Refresh, "Refresh File Tree"),
    (Action::LargerText, "Larger Tree Text"),
    (Action::SmallerText, "Smaller Tree Text"),
];
const ROOT_ACTIONS: &[(Action, &str)] = &[
    (Action::NewFile, "New File Here…"),
    (Action::NewFolder, "New Folder Here…"),
    (Action::CopyPath, "Copy Path"),
    (Action::CopyRelativePath, "Copy Relative Path"),
    (Action::RemoveFolder, "Remove from Workspace"),
    (Action::Refresh, "Refresh File Tree"),
    (Action::LargerText, "Larger Tree Text"),
    (Action::SmallerText, "Smaller Tree Text"),
];

pub(super) struct TreeMenu {
    pub(super) path: PathBuf,
    origin: PhysicalPosition<f64>,
    actions: &'static [(Action, &'static str)],
    selected: Option<usize>,
}

impl TreeMenu {
    fn bounds(&self, width: f32, height: f32, scale: f32) -> TextBounds {
        let w = (210.0 * scale).ceil() as i32;
        let h =
            ((2.0 * MENU_INSET + self.actions.len() as f32 * MENU_ITEM_H) * scale).ceil() as i32;
        let left = (self.origin.x as i32).clamp(0, (width as i32 - w).max(0));
        let top = (self.origin.y as i32).clamp(0, (height as i32 - h).max(0));
        TextBounds {
            left,
            top,
            right: left + w,
            bottom: top + h,
        }
    }

    fn item_at(&self, pos: PhysicalPosition<f64>, bounds: TextBounds, s: f32) -> Option<usize> {
        if (bounds.left as f64..bounds.right as f64).contains(&pos.x) {
            let y = (pos.y as f32 - bounds.top as f32) / s - MENU_INSET;
            if (0.0..self.actions.len() as f32 * MENU_ITEM_H).contains(&y) {
                return Some((y / MENU_ITEM_H) as usize);
            }
        }
        None
    }
}

/// Inline rename state for one tree row: the edited name plus a byte-offset
/// selection (`anchor`..`head`). Files start with the stem selected, like
/// Finder, so typing replaces the name without touching the extension.
pub(super) struct TreeRename {
    pub(super) path: PathBuf,
    pub(super) text: String,
    anchor: usize,
    pub(super) head: usize,
    dragging: bool,
}

impl TreeRename {
    fn new(path: PathBuf, directory: bool) -> Self {
        let text = path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        let head = if directory {
            text.len()
        } else {
            match text.rfind('.') {
                Some(0) | None => text.len(),
                Some(dot) => dot,
            }
        };
        Self {
            path,
            text,
            anchor: 0,
            head,
            dragging: false,
        }
    }

    pub(super) fn selection(&self) -> (usize, usize) {
        (self.anchor.min(self.head), self.anchor.max(self.head))
    }

    fn selected_text(&self) -> &str {
        let (start, end) = self.selection();
        &self.text[start..end]
    }

    fn collapse(&mut self, pos: usize) {
        let pos = clamp_boundary(&self.text, pos);
        self.anchor = pos;
        self.head = pos;
    }

    fn replace_selection(&mut self, insert: &str) {
        let (start, end) = self.selection();
        self.text.replace_range(start..end, insert);
        self.collapse(start + insert.len());
    }

    fn delete_backward(&mut self) {
        let (start, end) = self.selection();
        if start != end {
            self.text.replace_range(start..end, "");
            self.collapse(start);
        } else if start > 0 {
            let prev = prev_boundary(&self.text, start);
            self.text.replace_range(prev..start, "");
            self.collapse(prev);
        }
    }

    fn delete_forward(&mut self) {
        let (start, end) = self.selection();
        if start != end {
            self.text.replace_range(start..end, "");
            self.collapse(start);
        } else if end < self.text.len() {
            let next = next_boundary(&self.text, end);
            self.text.replace_range(end..next, "");
            self.collapse(end);
        }
    }

    fn move_left(&mut self, extend: bool) {
        if extend {
            self.head = prev_boundary(&self.text, self.head);
        } else {
            let (start, end) = self.selection();
            self.collapse(if start != end {
                start
            } else {
                prev_boundary(&self.text, self.head)
            });
        }
    }

    fn move_right(&mut self, extend: bool) {
        if extend {
            self.head = next_boundary(&self.text, self.head);
        } else {
            let (start, end) = self.selection();
            self.collapse(if start != end {
                end
            } else {
                next_boundary(&self.text, self.head)
            });
        }
    }

    fn move_home(&mut self, extend: bool) {
        if extend {
            self.head = 0;
        } else {
            self.collapse(0);
        }
    }

    fn move_end(&mut self, extend: bool) {
        if extend {
            self.head = self.text.len();
        } else {
            let len = self.text.len();
            self.collapse(len);
        }
    }

    fn select_all(&mut self) {
        self.anchor = 0;
        self.head = self.text.len();
    }
}

fn clamp_boundary(text: &str, mut pos: usize) -> usize {
    pos = pos.min(text.len());
    while !text.is_char_boundary(pos) {
        pos -= 1;
    }
    pos
}

fn prev_boundary(text: &str, pos: usize) -> usize {
    let pos = clamp_boundary(text, pos);
    use unicode_segmentation::UnicodeSegmentation;
    text.grapheme_indices(true)
        .map(|(index, _)| index)
        .take_while(|&index| index < pos)
        .last()
        .unwrap_or(0)
}

fn next_boundary(text: &str, pos: usize) -> usize {
    use unicode_segmentation::UnicodeSegmentation;
    let pos = clamp_boundary(text, pos);
    text.grapheme_indices(true)
        .map(|(index, _)| index)
        .find(|&index| index > pos)
        .unwrap_or(text.len())
}

fn rename_insert(text: &str) -> String {
    text.chars()
        .filter(|c| !c.is_control() && *c != '/')
        .filter(|c| !(cfg!(windows) && *c == '\\'))
        .collect()
}

impl Editor {
    pub(super) fn focus_explorer(&mut self) {
        self.close_menus();
        self.close_find();
        self.terminal.focused = false;
        self.sidebar_open = true;
        self.reveal_active_file();
        self.tree_focus = self.workspace.as_ref().and_then(|tree| {
            self.tabs
                .active
                .path
                .as_ref()
                .filter(|path| tree.rows.iter().any(|row| &row.path == *path))
                .cloned()
                .or_else(|| tree.rows.first().map(|row| row.path.clone()))
        });
        self.window.request_redraw();
    }

    pub(super) fn handle_explorer_key(&mut self, key: &Key) -> bool {
        let Some(path) = self.tree_focus.clone() else {
            return false;
        };
        if self.tree_width() == 0.0 || matches!(key, Key::Named(NamedKey::Escape | NamedKey::Tab)) {
            self.tree_focus = None;
            self.window.request_redraw();
            return true;
        }
        let visible = self.tree_visible_rows();
        let Some(tree) = &mut self.workspace else {
            self.tree_focus = None;
            return false;
        };
        let Some(index) = tree.rows.iter().position(|row| row.path == path) else {
            self.tree_focus = None;
            return false;
        };
        let row = &tree.rows[index];
        let target = match key {
            Key::Named(NamedKey::ArrowUp) => index.saturating_sub(1),
            Key::Named(NamedKey::ArrowDown) => (index + 1).min(tree.rows.len() - 1),
            Key::Named(NamedKey::Home) => 0,
            Key::Named(NamedKey::End) => tree.rows.len() - 1,
            Key::Named(NamedKey::ArrowLeft) if row.expanded => {
                if let Err(err) = tree.toggle(index) {
                    self.tabs.active.status_error = Some(err.to_string());
                }
                index
            }
            Key::Named(NamedKey::ArrowLeft) => (0..index)
                .rev()
                .find(|&i| tree.rows[i].depth < row.depth)
                .unwrap_or(index),
            Key::Named(NamedKey::ArrowRight | NamedKey::Enter) if row.directory => {
                if !row.expanded {
                    if let Err(err) = tree.toggle(index) {
                        self.tabs.active.status_error = Some(err.to_string());
                    }
                    index
                } else if matches!(key, Key::Named(NamedKey::ArrowRight))
                    && index + 1 < tree.rows.len()
                    && tree.rows[index + 1].depth > tree.rows[index].depth
                {
                    index + 1
                } else {
                    index
                }
            }
            Key::Named(NamedKey::Enter) => {
                self.tree_focus = None;
                self.load_path(&path);
                return true;
            }
            Key::Named(NamedKey::F2) => {
                if row.depth > 0 {
                    self.start_tree_rename(&path);
                }
                return true;
            }
            _ => return true,
        };
        let target_path = tree.rows[target].path.clone();
        let _ = tree.reveal(&target_path, visible);
        self.tree_focus = Some(target_path);
        self.tree_cache.clear();
        self.window.request_redraw();
        true
    }

    pub(super) fn reveal_active_file(&mut self) {
        let visible = self.tree_visible_rows();
        if let (Some(tree), Some(path)) = (&mut self.workspace, &self.tabs.active.path) {
            match tree.reveal(path, visible) {
                Ok(true) => self.tree_cache.clear(),
                Ok(false) => {}
                Err(err) => self.tabs.active.status_error = Some(format!("Explorer: {err}")),
            }
        }
    }

    pub(super) fn in_tree(&self, pos: PhysicalPosition<f64>) -> bool {
        (0.0..self.tree_width() as f64).contains(&pos.x)
            && (self.tree_top() as f64..self.search_top() as f64).contains(&pos.y)
    }

    pub(super) fn tree_row_at(&self, pos: PhysicalPosition<f64>) -> Option<usize> {
        let tree = self.workspace.as_ref()?;
        if !self.in_tree(pos) {
            return None;
        }
        let slot = ((pos.y as f32 - self.tree_top()) / self.tree_row_h()) as usize;
        let index = tree.first_row() + slot;
        (slot < self.tree_visible_rows() && index < tree.rows.len()).then_some(index)
    }

    pub(super) fn over_sidebar_divider(&self, pos: PhysicalPosition<f64>) -> bool {
        let width = self.tree_width();
        width > 0.0
            && (pos.x as f32 - width).abs() <= 5.0 * self.scale()
            && (TOP_H * self.scale()..self.renderer.height as f32 - STATUS_H * self.scale())
                .contains(&(pos.y as f32))
    }

    pub(super) fn resize_sidebar(&mut self, x: f32, grab_offset: f32) {
        let max = self.max_tree_width() / self.scale();
        let width = ((x - grab_offset) / self.scale()).clamp(MIN_SIDEBAR_WIDTH.min(max), max);
        if (self.tree_width() - width * self.scale()).abs() >= 1.0 {
            self.sidebar.width = width;
            self.tree_cache.clear();
            self.reveal_active_tab();
            self.ensure_cursor_visible();
            self.window.request_redraw();
        }
    }

    pub(super) fn save_tree_settings(&mut self) {
        if let Err(err) = self.sidebar.save() {
            self.tabs.active.status_error = Some(format!("Could not save sidebar settings: {err}"));
        }
    }

    pub(super) fn zoom_tree(&mut self, step: f32) {
        let size = (self.sidebar.font_size + step).clamp(MIN_TREE_FONT_SIZE, MAX_TREE_FONT_SIZE);
        if size != self.sidebar.font_size {
            self.sidebar.font_size = size;
            self.tree_cache.clear();
            let visible = self.tree_visible_rows();
            if let Some(tree) = &mut self.workspace {
                tree.scroll(0.0, visible);
            }
            self.save_tree_settings();
            self.window.request_redraw();
        }
    }

    pub(super) fn open_tree_menu(&mut self, pos: PhysicalPosition<f64>) -> bool {
        self.force_commit_tree_rename();
        let Some(row) = self
            .tree_row_at(pos)
            .and_then(|index| self.workspace.as_ref()?.rows.get(index))
        else {
            if self.tree_menu.take().is_some() {
                self.window.request_redraw();
                return true;
            }
            return false;
        };
        let menu = TreeMenu {
            path: row.path.clone(),
            origin: pos,
            actions: if row.depth == 0 {
                ROOT_ACTIONS
            } else {
                ITEM_ACTIONS
            },
            selected: None,
        };
        self.close_menus();
        self.preedit.clear();
        self.tree_menu = Some(menu);
        self.window.set_cursor(CursorIcon::Default);
        self.window.request_redraw();
        true
    }

    pub(super) fn move_tree_menu_pointer(&mut self, pos: PhysicalPosition<f64>) {
        let s = self.scale();
        if let Some(menu) = &mut self.tree_menu {
            let bounds = menu.bounds(self.renderer.width as f32, self.renderer.height as f32, s);
            menu.selected = menu.item_at(pos, bounds, s);
        }
    }

    pub(super) fn click_tree_menu(&mut self, pos: PhysicalPosition<f64>) -> bool {
        let Some(menu) = self.tree_menu.take() else {
            return false;
        };
        let s = self.scale();
        let bounds = menu.bounds(self.renderer.width as f32, self.renderer.height as f32, s);
        if let Some(index) = menu.item_at(pos, bounds, s) {
            self.apply_tree_action(menu.actions[index].0, &menu.path);
        }
        self.window.request_redraw();
        true
    }

    pub(super) fn handle_tree_menu_key(&mut self, key: Key, window_command: bool) -> bool {
        let Some(menu) = &mut self.tree_menu else {
            return false;
        };
        if window_command {
            self.tree_menu = None;
            return false;
        }
        let last = menu.actions.len() - 1;
        match key {
            Key::Named(NamedKey::Escape) => self.tree_menu = None,
            Key::Named(NamedKey::ArrowUp) => {
                menu.selected = Some(menu.selected.map_or(last, |i| i.saturating_sub(1)));
            }
            Key::Named(NamedKey::ArrowDown) => {
                menu.selected = Some(menu.selected.map_or(0, |i| (i + 1).min(last)));
            }
            Key::Named(NamedKey::Enter) => {
                let menu = self.tree_menu.take().unwrap();
                if let Some(index) = menu.selected {
                    self.apply_tree_action(menu.actions[index].0, &menu.path);
                }
            }
            _ => {}
        }
        self.window.request_redraw();
        true
    }

    fn start_tree_rename(&mut self, path: &Path) {
        self.preedit.clear();
        let directory = path.is_dir();
        self.tree_rename = Some(TreeRename::new(path.to_path_buf(), directory));
        self.tree_rename_buffer = None;
        let visible = self.tree_visible_rows();
        if let Some(tree) = &mut self.workspace {
            if let Some(index) = tree.rows.iter().position(|row| row.path == path) {
                let first = tree.first_row();
                let delta = if index < first {
                    index as f32 - first as f32
                } else if index >= first + visible {
                    (index + 1).saturating_sub(first + visible) as f32
                } else {
                    0.0
                };
                if delta != 0.0 {
                    tree.scroll(delta, visible);
                }
            }
        }
        self.tree_cache.retain(|index, _| {
            self.workspace
                .as_ref()
                .is_none_or(|tree| tree.rows.get(*index).is_some_and(|row| row.path != path))
        });
        self.window.request_redraw();
    }

    pub(super) fn commit_tree_rename(&mut self) {
        self.finish_tree_rename(true);
    }

    /// Blur-style commit: closes the editor even when the name is rejected.
    pub(super) fn force_commit_tree_rename(&mut self) {
        self.finish_tree_rename(false);
    }

    fn finish_tree_rename(&mut self, reopen_on_error: bool) {
        let Some(rename) = self.tree_rename.take() else {
            return;
        };
        self.tree_rename_buffer = None;
        self.preedit.clear();
        let original = rename.path.file_name().unwrap_or_default();
        if rename.text == original.to_string_lossy() {
            self.window.request_redraw();
            return;
        }
        let result = rename_target(&rename.path, &rename.text)
            .and_then(|target| self.relocate_tree_entry(&rename.path, &target));
        if let Err(err) = result {
            self.tabs.active.status_error = Some(format!("{} · {err}", original.to_string_lossy()));
            if reopen_on_error {
                self.tree_rename = Some(rename);
            }
        }
        self.window.request_redraw();
    }

    fn cancel_tree_rename(&mut self) {
        self.tree_rename = None;
        self.tree_rename_buffer = None;
        self.preedit.clear();
        self.window.request_redraw();
    }

    fn tree_rename_row(&self) -> Option<(usize, Bounds)> {
        let rename = self.tree_rename.as_ref()?;
        let tree = self.workspace.as_ref()?;
        let index = tree.rows.iter().position(|row| row.path == rename.path)?;
        let slot = index.checked_sub(tree.first_row())?;
        if slot >= self.tree_visible_rows() {
            return None;
        }
        let y = self.tree_top() + slot as f32 * self.tree_row_h();
        Some((
            index,
            Bounds::new(0.0, y, self.tree_width(), self.tree_row_h()),
        ))
    }

    pub(super) fn tree_rename_text_left(&self, depth: usize, directory: bool) -> f32 {
        self.tree_icon_x(depth) + if directory { 16.0 } else { 8.0 } * self.scale()
    }

    fn tree_rename_offset_at(&self, pos: PhysicalPosition<f64>) -> Option<usize> {
        let rename = self.tree_rename.as_ref()?;
        let (index, bounds) = self.tree_rename_row()?;
        if !bounds.contains(pos.x as f32, pos.y as f32) {
            return None;
        }
        let row = &self.workspace.as_ref()?.rows[index];
        let left = self.tree_rename_text_left(row.depth, row.directory);
        let local = pos.x as f32 - left;
        let buffer = &self.tree_rename_buffer.as_ref()?.3;
        let mut offset = rename.text.len();
        'runs: for run in buffer.layout_runs() {
            for glyph in run.glyphs {
                if local < glyph.x + glyph.w / 2.0 {
                    offset = glyph.start;
                    break 'runs;
                }
            }
        }
        if local <= 0.0 {
            offset = 0;
        }
        Some(clamp_boundary(&rename.text, offset))
    }

    /// Click inside the rename row: place the cursor and start a drag.
    /// Returns true when the click was consumed by the rename field.
    pub(super) fn click_tree_rename(&mut self, pos: PhysicalPosition<f64>) -> bool {
        let Some(offset) = self.tree_rename_offset_at(pos) else {
            return false;
        };
        if let Some(rename) = &mut self.tree_rename {
            rename.collapse(offset);
            rename.dragging = true;
        }
        self.window.request_redraw();
        true
    }

    pub(super) fn drag_tree_rename(&mut self, pos: PhysicalPosition<f64>) -> bool {
        if !self
            .tree_rename
            .as_ref()
            .is_some_and(|rename| rename.dragging)
        {
            return false;
        }
        if let Some(offset) = self.tree_rename_offset_at(pos) {
            self.tree_rename.as_mut().unwrap().head = offset;
        }
        self.window.request_redraw();
        true
    }

    pub(super) fn end_tree_rename_drag(&mut self) {
        if let Some(rename) = &mut self.tree_rename {
            rename.dragging = false;
        }
    }

    pub(super) fn insert_tree_rename_text(&mut self, text: &str) {
        let insert = rename_insert(text);
        if let Some(rename) = &mut self.tree_rename {
            rename.replace_selection(&insert);
        }
        self.window.request_redraw();
    }

    /// Returns true when the key was consumed by the inline rename field.
    /// Unrelated shortcuts commit the rename and fall through to normal
    /// shortcut handling.
    pub(super) fn handle_tree_rename_key(&mut self, ev: &KeyEvent) -> bool {
        if self.tree_rename.is_none() {
            return false;
        }
        let cmd = self.modifiers_super || self.modifiers_control;
        if cmd && !self.modifiers_alt {
            if let Key::Character(key) = &ev.logical_key {
                match key.to_ascii_lowercase().as_str() {
                    "a" => {
                        self.tree_rename.as_mut().unwrap().select_all();
                        self.window.request_redraw();
                        return true;
                    }
                    "c" => {
                        let text = self
                            .tree_rename
                            .as_ref()
                            .unwrap()
                            .selected_text()
                            .to_owned();
                        if !text.is_empty() {
                            if let Err(err) = self
                                .clipboard()
                                .and_then(|clipboard| clipboard.set_text(text))
                            {
                                self.clipboard_error(err);
                            }
                        }
                        return true;
                    }
                    "x" => {
                        let text = self
                            .tree_rename
                            .as_ref()
                            .unwrap()
                            .selected_text()
                            .to_owned();
                        if !text.is_empty() {
                            if let Err(err) = self
                                .clipboard()
                                .and_then(|clipboard| clipboard.set_text(text))
                            {
                                self.clipboard_error(err);
                                return true;
                            }
                            self.tree_rename.as_mut().unwrap().replace_selection("");
                        }
                        self.window.request_redraw();
                        return true;
                    }
                    "v" => {
                        match self.clipboard().and_then(arboard::Clipboard::get_text) {
                            Ok(text) => self.insert_tree_rename_text(&text),
                            Err(arboard::Error::ContentNotAvailable) => {}
                            Err(err) => self.clipboard_error(err),
                        }
                        return true;
                    }
                    _ => {
                        self.force_commit_tree_rename();
                        return false;
                    }
                }
            }
            self.force_commit_tree_rename();
            return false;
        }
        if self.modifiers_control {
            self.force_commit_tree_rename();
            return false;
        }
        let extend = self.modifiers_shift;
        match &ev.logical_key {
            Key::Named(NamedKey::Escape) => {
                self.cancel_tree_rename();
            }
            Key::Named(NamedKey::Enter) | Key::Named(NamedKey::Tab) => {
                self.commit_tree_rename();
                return true;
            }
            Key::Named(NamedKey::Backspace) => {
                self.tree_rename.as_mut().unwrap().delete_backward();
            }
            Key::Named(NamedKey::Delete) => {
                self.tree_rename.as_mut().unwrap().delete_forward();
            }
            Key::Named(NamedKey::ArrowLeft) => {
                self.tree_rename.as_mut().unwrap().move_left(extend);
            }
            Key::Named(NamedKey::ArrowRight) => {
                self.tree_rename.as_mut().unwrap().move_right(extend);
            }
            Key::Named(NamedKey::Home) => {
                self.tree_rename.as_mut().unwrap().move_home(extend);
            }
            Key::Named(NamedKey::End) => {
                self.tree_rename.as_mut().unwrap().move_end(extend);
            }
            _ => {
                if let Some(text) = ev.text.as_deref() {
                    self.insert_tree_rename_text(text);
                } else if let Key::Character(text) = &ev.logical_key {
                    self.insert_tree_rename_text(text);
                }
                return true;
            }
        }
        self.window.request_redraw();
        true
    }

    pub(super) fn draw_tree_menu(&self, rects: &mut Vec<Rect>) -> (Option<TextBounds>, Vec<Label>) {
        let Some(menu) = &self.tree_menu else {
            return (None, Vec::new());
        };
        let s = self.scale();
        let bounds = menu.bounds(self.renderer.width as f32, self.renderer.height as f32, s);
        let left = bounds.left as f32;
        let top = bounds.top as f32;
        let width = (bounds.right - bounds.left) as f32;
        let height = (bounds.bottom - bounds.top) as f32;
        let panel = Bounds::new(left, top, width, height);
        Bounds::new(left + 2.0 * s, top + 4.0 * s, width, height).fill(
            rects,
            8.0 * s,
            self.palette.shadow,
        );
        panel.fill(rects, 7.0 * s, self.palette.border);
        panel.inset(s, s).fill(rects, 6.0 * s, self.palette.panel);
        let labels = menu
            .actions
            .iter()
            .enumerate()
            .map(|(i, (action, label))| {
                let y = top + (MENU_INSET + i as f32 * MENU_ITEM_H) * s;
                if menu.selected == Some(i) {
                    Bounds::new(
                        left + 4.0 * s,
                        y + s,
                        width - 8.0 * s,
                        (MENU_ITEM_H - 2.0) * s,
                    )
                    .fill(rects, 4.0 * s, self.palette.selection);
                }
                let color = if matches!(action, Action::Delete) {
                    self.palette.warning
                } else {
                    self.palette.text
                };
                Label::new(
                    *label,
                    left + 13.0 * s,
                    y,
                    bounds.right as f32 - 8.0 * s,
                    y + MENU_ITEM_H * s,
                    color,
                )
            })
            .collect();
        (Some(bounds), labels)
    }

    pub(super) fn label_area<'a>(cache: &'a LabelCache, label: &Label) -> Option<TextArea<'a>> {
        let buffer = cache.get(&label.style)?.get(&label.text)?;
        let bounds = label.bounds;
        if bounds.left >= bounds.right || bounds.top >= bounds.bottom {
            return None;
        }
        let align = match label.alignment {
            Alignment::Left => 0.0,
            Alignment::Center => 0.5,
            Alignment::Right => 1.0,
        };
        let width = (bounds.right - bounds.left) as f32;
        let left = bounds.left as f32
            + if align > 0.0 {
                (width - Self::buffer_width(buffer)).max(0.0) * align
            } else {
                0.0
            };
        Some(TextArea {
            buffer,
            left,
            top: (bounds.top + bounds.bottom) as f32 / 2.0 - buffer.metrics().line_height / 2.0,
            scale: 1.0,
            bounds,
            default_color: label.color,
            custom_glyphs: &[],
        })
    }

    pub(super) fn refresh_tree(&mut self, moved: Option<(&Path, &Path)>) {
        let visible = self.tree_visible_rows();
        if let Some(tree) = &mut self.workspace {
            if let Err(err) = tree.refresh(moved, visible) {
                self.tabs.active.status_error =
                    Some(format!("Could not refresh the file tree: {err}"));
            }
        }
        self.tree_cache.clear();
        let rename_gone = self.tree_rename.as_ref().is_some_and(|rename| {
            moved.is_none_or(|(from, _)| rename.path == from)
                && self
                    .workspace
                    .as_ref()
                    .is_none_or(|tree| !tree.rows.iter().any(|row| row.path == rename.path))
        });
        if rename_gone {
            self.tree_rename = None;
            self.tree_rename_buffer = None;
        }
    }

    /// Re-read the listing when files or folders were added or removed on
    /// disk outside the editor (another app, git, or the built-in terminal),
    /// so the user need not choose Refresh File Tree by hand.
    pub(super) fn refresh_tree_if_changed(&mut self) {
        if self.tree_rename.is_some() {
            return;
        }
        let visible = self.tree_visible_rows();
        if let Some(tree) = &mut self.workspace {
            match tree.refresh_changed(visible) {
                Ok(false) => {}
                Ok(true) => {
                    self.tree_cache.clear();
                    self.window.request_redraw();
                }
                Err(err) => {
                    self.tabs.active.status_error =
                        Some(format!("Could not refresh file tree: {err}"));
                    self.tree_cache.clear();
                    self.window.request_redraw();
                }
            }
        }
    }

    pub(super) fn poll_tree_if_idle(&mut self, now: Instant) {
        if now.duration_since(self.last_tree_check) >= Duration::from_secs(1) {
            self.last_tree_check = now;
            self.refresh_tree_if_changed();
        }
    }

    fn apply_tree_action(&mut self, action: Action, path: &Path) {
        let result = match action {
            Action::NewFile | Action::NewFolder => {
                let folder = if path.is_dir() {
                    path
                } else {
                    path.parent().unwrap_or(path)
                };
                let is_dir = matches!(action, Action::NewFolder);
                let dialog = rfd::FileDialog::new()
                    .set_parent(&*self.window)
                    .set_directory(folder)
                    .set_title(if is_dir {
                        "Create Folder"
                    } else {
                        "Create File"
                    })
                    .set_file_name(if is_dir { "New Folder" } else { "untitled.txt" });
                if let Some(destination) = dialog.save_file() {
                    let result = if is_dir {
                        fs::create_dir(&destination)
                    } else {
                        fs::OpenOptions::new()
                            .write(true)
                            .create_new(true)
                            .open(&destination)
                            .map(drop)
                    };
                    if result.is_ok() {
                        self.refresh_tree(None);
                        if !is_dir {
                            self.load_path(&destination);
                        } else {
                            let visible = self.tree_visible_rows();
                            if let Some(tree) = &mut self.workspace {
                                let _ = tree.reveal(&destination, visible);
                            }
                            self.tree_cache.clear();
                        }
                    }
                    result
                } else {
                    Ok(())
                }
            }
            Action::CopyPath | Action::CopyRelativePath => {
                let relative = matches!(action, Action::CopyRelativePath);
                let path = if relative {
                    self.workspace
                        .as_ref()
                        .and_then(|tree| path.strip_prefix(tree.root_for(path)?).ok())
                        .unwrap_or(path)
                } else {
                    path
                };
                let Some(text) = path.to_str() else {
                    self.tabs.active.status_error =
                        Some("This path contains bytes that cannot be copied as text.".into());
                    return;
                };
                let text = if text.is_empty() { "." } else { text };
                match self
                    .clipboard()
                    .and_then(|clipboard| clipboard.set_text(text))
                {
                    Ok(()) => self.tabs.active.status_error = Some("Path copied.".into()),
                    Err(err) => self.clipboard_error(err),
                }
                return;
            }
            Action::Rename => {
                self.start_tree_rename(path);
                return;
            }
            Action::Move => {
                let dialog = rfd::FileDialog::new()
                    .set_parent(&*self.window)
                    .set_title("Move to Folder");
                let dialog = if let Some(parent) = path.parent() {
                    dialog.set_directory(parent)
                } else {
                    dialog
                };
                if let (Some(folder), Some(name)) = (dialog.pick_folder(), path.file_name()) {
                    let folder = self
                        .workspace
                        .as_ref()
                        .and_then(|tree| {
                            tree.roots().find_map(|root| {
                                let canonical = fs::canonicalize(root).ok()?;
                                relocated_path(&folder, &canonical, root)
                            })
                        })
                        .unwrap_or(folder);
                    self.relocate_tree_entry(path, &folder.join(name))
                } else {
                    Ok(())
                }
            }
            Action::Delete => self.delete_tree_entry(path),
            Action::RemoveFolder => {
                let visible = self.tree_visible_rows();
                if let Some(tree) = &mut self.workspace {
                    tree.remove(path);
                    tree.scroll(0.0, visible);
                    if tree.rows.is_empty() {
                        self.workspace = None;
                    }
                }
                self.tree_cache.clear();
                self.cancel_definition();
                self.refresh_title();
                self.save_session();
                return;
            }
            Action::Refresh => {
                self.tabs.active.status_error = None;
                self.refresh_tree(None);
                return;
            }
            Action::LargerText => return self.zoom_tree(1.0),
            Action::SmallerText => return self.zoom_tree(-1.0),
        };
        if let Err(err) = result {
            self.tabs.active.status_error = Some(format!(
                "{} · {err}",
                path.file_name().unwrap_or_default().to_string_lossy()
            ));
        }
    }

    fn relocate_tree_entry(&mut self, from: &Path, to: &Path) -> io::Result<()> {
        if from == to {
            return Ok(());
        }
        let source = EntryPaths::new(from);
        let mapped = self.matching_tabs(&source, to);
        let destination = EntryPaths::new(to);
        let occupied_tab = (0..self.tabs.len()).any(|index| {
            self.tabs.get(index).path.as_deref().is_some_and(|path| {
                destination.rebase(path, to).is_some() && !mapped.iter().any(|(i, _)| *i == index)
            })
        });
        if occupied_tab {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "The destination is already open in a tab.",
            ));
        }
        let recent = self
            .session
            .borrow()
            .recent
            .iter()
            .map(|(path, _)| source.rebase(path, to))
            .collect::<Vec<_>>();
        move_entry(from, to)?;
        let mut recovery_error = None;
        for (index, path) in mapped {
            let document = self.tabs.get_mut(index);
            if let Err(err) = document.rebind_tree_path(Some(path)) {
                recovery_error.get_or_insert(err);
            }
        }
        let mut session = self.session.borrow_mut();
        for ((path, _), new_path) in session.recent.iter_mut().zip(recent) {
            if let Some(new_path) = new_path {
                *path = new_path;
            }
        }
        let mut seen = HashSet::new();
        session.recent.retain(|(path, _)| seen.insert(path.clone()));
        drop(session);
        if self
            .tabs
            .active
            .path
            .as_deref()
            .is_some_and(|path| path.starts_with(to))
        {
            self.update_syntax();
        }
        self.refresh_tree(Some((from, to)));
        self.refresh_title();
        self.save_session();
        self.tabs.active.status_error = Some(match recovery_error {
            Some(err) => format!("Moved. The recovery copy could not be updated: {err}"),
            None if from.parent() == to.parent() => {
                format!(
                    "Renamed to {}",
                    to.file_name().unwrap_or_default().to_string_lossy()
                )
            }
            None => format!("Moved to {}", to.display()),
        });
        Ok(())
    }

    fn delete_tree_entry(&mut self, path: &Path) -> io::Result<()> {
        let source = EntryPaths::new(path);
        let mapped = self.matching_tabs(&source, path);
        let has_edits = mapped
            .iter()
            .any(|(index, _)| self.tabs.get(*index).is_modified());
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        let prompt = if cfg!(target_os = "macos") {
            format!("Move “{name}” to Trash?")
        } else {
            format!("Permanently delete “{name}” and its contents?")
        };
        let prompt = if has_edits {
            format!("{prompt}\n\nUnsaved changes will stay open in untitled tabs.")
        } else {
            prompt
        };
        if rfd::MessageDialog::new()
            .set_parent(&*self.window)
            .set_title("Delete from Workspace")
            .set_description(prompt)
            .set_buttons(rfd::MessageButtons::YesNo)
            .show()
            != rfd::MessageDialogResult::Yes
        {
            return Ok(());
        }
        // Resolve aliases before touching the disk so deleted parents are still available.
        let stale: HashSet<_> = self
            .session
            .borrow()
            .recent
            .iter()
            .filter(|(recent, _)| source.rebase(recent, path).is_some())
            .map(|(recent, _)| recent.clone())
            .collect();
        if let Err(err) = delete_entry(path) {
            self.refresh_tree(None);
            return Err(err);
        }
        let active_changed = mapped.iter().any(|(index, _)| *index == self.tabs.index);
        let mut recovery_error = None;
        for (index, _) in mapped.into_iter().rev() {
            let document = self.tabs.get_mut(index);
            if document.is_modified() {
                if let Err(err) = document.rebind_tree_path(None) {
                    recovery_error.get_or_insert(err);
                }
            } else {
                if document.recovery_revision.is_some() {
                    document.clear_recovery();
                }
                self.tabs.remove(index);
            }
        }
        self.session
            .borrow_mut()
            .recent
            .retain(|(path, _)| !stale.contains(path));
        if active_changed {
            self.reset_document_ui();
        } else {
            self.reveal_active_tab();
        }
        self.save_session();
        self.tabs.active.status_error = Some(match recovery_error {
            Some(err) => format!("Deleted. The recovery copy could not be updated: {err}"),
            None if cfg!(target_os = "macos") => format!("Moved “{name}” to Trash."),
            None => format!("Deleted “{name}”."),
        });
        self.refresh_tree(None);
        Ok(())
    }

    fn matching_tabs(&self, source: &EntryPaths<'_>, to: &Path) -> Vec<(usize, PathBuf)> {
        (0..self.tabs.len())
            .filter_map(|index| {
                let path = self.tabs.get(index).path.as_deref()?;
                Some((index, source.rebase(path, to)?))
            })
            .collect()
    }
}

impl Document {
    fn rebind_tree_path(&mut self, path: Option<PathBuf>) -> io::Result<()> {
        if let Err(err) = self.finish_recovery() {
            eprintln!("could not save recovery before moving file: {err}");
        }
        let previous_recovery = self.named_recovery.take();
        if path.is_none() {
            self.file_stamp = None;
            // The restored tab has no on-disk version, even after undo to the former save point.
            self.saved_revision = usize::MAX;
        }
        self.path = path;
        self.recovery_revision = None;
        match self.save_recovery() {
            Ok(true) => {
                if let Some(previous) = previous_recovery {
                    let _ = fs::remove_file(previous.path());
                }
                Ok(())
            }
            result => {
                self.named_recovery = previous_recovery;
                result.map(|_| ())
            }
        }
    }
}

struct EntryPaths<'a> {
    path: &'a Path,
    resolved: Option<PathBuf>,
}

impl<'a> EntryPaths<'a> {
    fn new(path: &'a Path) -> Self {
        Self {
            path,
            resolved: resolve_parent(path),
        }
    }

    fn rebase(&self, path: &Path, to: &Path) -> Option<PathBuf> {
        relocated_path(path, self.path, to)
            .or_else(|| relocated_path(&resolve_parent(path)?, self.resolved.as_deref()?, to))
    }
}

fn resolve_parent(path: &Path) -> Option<PathBuf> {
    // Resolve aliases in parent components while preserving the directory entry itself.
    Some(
        fs::canonicalize(path.parent()?)
            .ok()?
            .join(path.file_name()?),
    )
}

pub(super) fn clip_menu(
    area: TextArea<'_>,
    menu: TextBounds,
) -> impl Iterator<Item = TextArea<'_>> {
    let b = area.bounds;
    let top = b.top.max(menu.top);
    let bottom = b.bottom.min(menu.bottom);
    if top >= bottom || b.right <= menu.left || b.left >= menu.right {
        return [Some(area), None, None, None].into_iter().flatten();
    }
    [
        TextBounds { bottom: top, ..b },
        TextBounds { top: bottom, ..b },
        TextBounds {
            top,
            bottom,
            right: menu.left,
            ..b
        },
        TextBounds {
            top,
            bottom,
            left: menu.right,
            ..b
        },
    ]
    .map(|bounds| {
        (bounds.left < bounds.right && bounds.top < bounds.bottom).then(|| TextArea {
            bounds,
            ..area.clone()
        })
    })
    .into_iter()
    .flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deleting_a_dirty_file_keeps_its_undo_history_and_writes_a_draft() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let mut doc = Document::new(
            Buffer::from_text("before"),
            Some(temp.path().join("deleted.rs")),
            false,
            None,
        );
        let draft = temp.path().join("draft.txt");
        doc.draft_recovery = Some(draft.clone());
        doc.buffer.set_selection(6, 6);
        doc.buffer.insert_str(" and after");
        doc.rebind_tree_path(None)?;
        assert!(doc.path.is_none());
        assert_eq!(fs::read_to_string(draft)?, "before and after");
        assert!(doc.buffer.undo());
        assert_eq!(doc.buffer.text(), "before");
        assert!(doc.is_modified());
        Ok(())
    }

    #[test]
    fn inline_rename_selects_the_stem_of_files() {
        let file = TreeRename::new(PathBuf::from("/x/main.rs"), false);
        assert_eq!(file.selection(), (0, 4));
        let dotfile = TreeRename::new(PathBuf::from("/x/.gitignore"), false);
        assert_eq!(dotfile.selection(), (0, ".gitignore".len()));
        let plain = TreeRename::new(PathBuf::from("/x/Makefile"), false);
        assert_eq!(plain.selection(), (0, "Makefile".len()));
        let folder = TreeRename::new(PathBuf::from("/x/my.folder"), true);
        assert_eq!(folder.selection(), (0, "my.folder".len()));
    }

    #[test]
    fn inline_rename_editing_replaces_selection_and_moves() {
        let mut rename = TreeRename::new(PathBuf::from("/x/main.rs"), false);
        rename.replace_selection("lib");
        assert_eq!(rename.text, "lib.rs");
        assert_eq!(rename.selection(), (3, 3));
        rename.delete_backward();
        assert_eq!(rename.text, "li.rs");
        rename.move_left(false);
        assert_eq!(rename.selection(), (1, 1));
        rename.move_right(true);
        assert_eq!(rename.selection(), (1, 2));
        rename.delete_forward();
        assert_eq!(rename.text, "l.rs");
        rename.select_all();
        rename.replace_selection("tiếng mới.rs");
        assert_eq!(rename.text, "tiếng mới.rs");
        rename.move_home(false);
        rename.move_right(false);
        assert_eq!(rename.selection(), ("t".len(), "t".len()));
        rename.delete_forward();
        assert_eq!(rename.text, "tếng mới.rs");
    }

    #[test]
    fn popup_hit_testing_uses_its_position_after_clamping_to_the_window() {
        let menu = TreeMenu {
            path: PathBuf::new(),
            origin: PhysicalPosition::new(880.0, 690.0),
            actions: ITEM_ACTIONS,
            selected: None,
        };
        let bounds = menu.bounds(960.0, 700.0, 2.0);
        assert_eq!((bounds.right, bounds.bottom), (960, 700));
        let inside = PhysicalPosition::new(bounds.left as f64 + 12.0, bounds.top as f64 + 12.0);
        assert_eq!(menu.item_at(inside, bounds, 2.0), Some(0));
        assert_eq!(
            menu.item_at(PhysicalPosition::new(960.0, 690.0), bounds, 2.0),
            None
        );
    }
}
