use super::*;
#[cfg(target_os = "macos")]
use crate::workspace::rename_target;
use crate::workspace::{delete_entry, move_entry, relocated_path};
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
        safety::atomic_write(&safety::support_dir().join("sidebar.txt"), |file| {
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
    (Action::CopyPath, "Copy Path"),
    (Action::CopyRelativePath, "Copy Relative Path"),
    (Action::Rename, "Rename…"),
    (Action::Move, "Move to Folder…"),
    (Action::Delete, DELETE_LABEL),
    (Action::Refresh, "Refresh File Tree"),
    (Action::LargerText, "Larger Tree Text"),
    (Action::SmallerText, "Smaller Tree Text"),
];
const ROOT_ACTIONS: &[(Action, &str)] = &[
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

impl Editor {
    pub(super) fn in_tree(&self, pos: PhysicalPosition<f64>) -> bool {
        (0.0..self.tree_width() as f64).contains(&pos.x)
            && (self.tree_top() as f64
                ..(self.renderer.height as f32 - STATUS_H * self.scale()) as f64)
                .contains(&pos.y)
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
    }

    fn apply_tree_action(&mut self, action: Action, path: &Path) {
        let result = match action {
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
            Action::Rename => prompt_rename(path).and_then(|target| {
                if let Some(target) = target {
                    self.relocate_tree_entry(path, &target)?;
                }
                Ok(())
            }),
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

#[cfg(target_os = "macos")]
fn prompt_rename(path: &Path) -> io::Result<Option<PathBuf>> {
    use objc2::MainThreadMarker;
    use objc2_app_kit::{NSAlert, NSAlertFirstButtonReturn, NSTextField};
    use objc2_foundation::{NSSize, NSString};

    let mtm = MainThreadMarker::new().expect("file tree input runs on the main thread");
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let alert = NSAlert::new(mtm);
    alert.setMessageText(&NSString::from_str("Rename"));
    let field = NSTextField::textFieldWithString(&NSString::from_str(&name), mtm);
    field.setFrameSize(NSSize::new(320.0, 24.0));
    alert.setAccessoryView(Some(&field));
    alert.addButtonWithTitle(&NSString::from_str("Rename"));
    alert.addButtonWithTitle(&NSString::from_str("Cancel"));
    alert.layout();
    alert.window().setInitialFirstResponder(Some(&field));
    if alert.runModal() != NSAlertFirstButtonReturn {
        return Ok(None);
    }
    let input = field.stringValue().to_string();
    if input == name {
        return Ok(None);
    }
    rename_target(path, &input).map(Some)
}

#[cfg(not(target_os = "macos"))]
fn prompt_rename(path: &Path) -> io::Result<Option<PathBuf>> {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let Some(parent) = path.parent() else {
        return Ok(None);
    };
    let Some(target) = rfd::FileDialog::new()
        .set_title("Rename")
        .set_directory(parent)
        .set_file_name(name.as_ref())
        .save_file()
    else {
        return Ok(None);
    };
    if target.parent() != Some(parent) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Use Move to Folder to change folders.",
        ));
    }
    Ok(Some(target))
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
