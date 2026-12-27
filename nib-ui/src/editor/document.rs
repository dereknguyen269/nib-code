//! Open documents, tabs, session persistence, and crash recovery.
use super::*;

pub(super) fn open_document(path: &Path) -> std::io::Result<(Buffer, bool, Option<&'static str>)> {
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

fn configure_undo_budget(buffer: &mut Buffer) {
    if let Some(mib) = std::env::var("NIB_UNDO_BUDGET_MB")
        .ok()
        .and_then(|value| value.parse::<usize>().ok())
        .filter(|value| (1..=4096).contains(value))
    {
        buffer.set_undo_budget(mib.saturating_mul(1024 * 1024));
    }
}

struct RecoveryJob {
    revision: usize,
    handle: Option<std::thread::JoinHandle<std::io::Result<()>>>,
}
impl Drop for RecoveryJob {
    fn drop(&mut self) {
        // Keep the named snapshot claimed until the worker has stopped.
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

pub(super) struct Document {
    pub(super) id: u64,
    pub(super) generation: u64,
    pub(super) buffer: Buffer,
    pub(super) indent: code_edit::Indentation,
    pub(super) path: Option<PathBuf>,
    pub(super) saved_revision: usize,
    pub(super) file_stamp: Option<safety::FileStamp>,
    pub(super) read_only: bool,
    pub(super) last_edit: Instant,
    pub(super) last_recovery: Instant,
    pub(super) recovery_revision: Option<usize>,
    pub(super) status_error: Option<String>,
    pub(super) scroll_px: f32,
    pub(super) scroll_x_px: f32,
    pub(super) draft_recovery: Option<PathBuf>,
    recovery_job: Option<RecoveryJob>,
    pub(super) named_recovery: Option<safety::NamedRecovery>,
}

impl Document {
    pub(super) fn new(
        mut buffer: Buffer,
        path: Option<PathBuf>,
        read_only: bool,
        status_error: Option<String>,
    ) -> Self {
        static NEXT_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let now = Instant::now();
        configure_undo_budget(&mut buffer);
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
            recovery_job: None,
            named_recovery: None,
        }
    }

    pub(super) fn blank() -> Self {
        Self::new(Buffer::new(), None, false, None)
    }

    pub(super) fn is_modified(&self) -> bool {
        self.buffer.revision() != self.saved_revision
    }

    pub(super) fn is_blank(&self) -> bool {
        self.path.is_none()
            && self.buffer.is_empty()
            && !self.is_modified()
            && !self.buffer.can_redo()
    }

    pub(super) fn name(&self) -> std::borrow::Cow<'_, str> {
        self.path
            .as_deref()
            .and_then(Path::file_name)
            .map(|name| name.to_string_lossy())
            .unwrap_or_else(|| "Untitled".into())
    }

    pub(super) fn recovery_path(&self) -> Option<PathBuf> {
        self.named_recovery
            .as_ref()
            .map(|snapshot| snapshot.path().to_path_buf())
            .or_else(|| self.draft_recovery.clone())
    }

    pub(super) fn needs_recovery(&self) -> bool {
        self.is_modified()
            && self.recovery_revision != Some(self.buffer.revision())
            && self.buffer.len_bytes() <= 20 * 1024 * 1024
    }

    pub(super) fn clear_recovery(&mut self) {
        // Explicit save/discard/close must not race a worker that could recreate
        // a snapshot after it was removed.
        let _ = self.finish_recovery();
        self.recovery_revision = None;
        if let Some(path) = self.recovery_path() {
            let _ = fs::remove_file(path);
        }
        self.named_recovery = None;
    }

    fn recovery_target(&mut self) -> PathBuf {
        if self.recovery_path().is_none() {
            self.named_recovery = self
                .path
                .as_deref()
                .map(safety::recovery_path)
                .filter(|path| !path.exists())
                .and_then(safety::NamedRecovery::claim);
        }
        self.recovery_path().unwrap_or_else(|| {
            let path = new_draft_path();
            self.draft_recovery = Some(path.clone());
            path
        })
    }

    /// Idle writes use a cheap copy-on-write rope snapshot. One worker per
    /// document; explicit save/close drains it before removing recovery files.
    pub(super) fn start_recovery(&mut self) -> bool {
        if self.recovery_job.is_some() || !self.needs_recovery() {
            return false;
        }
        self.last_recovery = Instant::now();
        let target = self.recovery_target();
        let rope = self.buffer.rope().clone();
        let revision = self.buffer.revision();
        let handle = std::thread::spawn(move || {
            safety::atomic_write_private(&target, |file| rope.write_to(file))
        });
        self.recovery_job = Some(RecoveryJob {
            revision,
            handle: Some(handle),
        });
        true
    }

    pub(super) fn poll_recovery(&mut self) -> std::io::Result<bool> {
        if self
            .recovery_job
            .as_ref()
            .and_then(|j| j.handle.as_ref())
            .is_some_and(|j| j.is_finished())
        {
            self.finish_recovery()
        } else {
            Ok(false)
        }
    }

    pub(super) fn finish_recovery(&mut self) -> std::io::Result<bool> {
        let Some(mut job) = self.recovery_job.take() else {
            return Ok(false);
        };
        job.handle
            .take()
            .unwrap()
            .join()
            .map_err(|_| std::io::Error::other("recovery worker stopped"))??;
        self.recovery_revision = Some(job.revision);
        Ok(true)
    }

    pub(super) fn save_recovery(&mut self) -> std::io::Result<bool> {
        let finished = self.finish_recovery()?;
        if !self.needs_recovery() {
            return Ok(finished);
        }
        self.last_recovery = Instant::now();
        let target = self.recovery_target();
        safety::atomic_write_private(&target, |file| self.buffer.write_to(file))?;
        self.recovery_revision = Some(self.buffer.revision());
        Ok(true)
    }

    pub(super) fn reload(&mut self, path: &Path, stamp: safety::FileStamp) -> std::io::Result<()> {
        let (mut buffer, read_only, status) = open_document(path)?;
        configure_undo_budget(&mut buffer);
        if let Some(selection) = self.buffer.selections().first() {
            buffer.set_selection(selection.head, selection.head);
        }
        if self.recovery_revision.is_some() || self.recovery_job.is_some() {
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

pub(super) struct Tabs {
    pub(super) active: Document,
    pub(super) index: usize,
    // The active slot is empty because `active` owns the document directly.
    parked: Vec<Option<Document>>,
}

impl Tabs {
    pub(super) fn new(active: Document) -> Self {
        Self {
            active,
            index: 0,
            parked: vec![None],
        }
    }

    pub(super) fn len(&self) -> usize {
        self.parked.len()
    }

    pub(super) fn get(&self, index: usize) -> &Document {
        self.parked[index].as_ref().unwrap_or(&self.active)
    }

    pub(super) fn get_mut(&mut self, index: usize) -> &mut Document {
        self.parked[index].as_mut().unwrap_or(&mut self.active)
    }

    pub(super) fn reorder(&mut self, from: usize, to: usize) {
        if from >= self.len() || to >= self.len() || from == to {
            return;
        }
        let entry = self.parked.remove(from);
        self.parked.insert(to, entry);
        self.index = self
            .parked
            .iter()
            .position(Option::is_none)
            .expect("one active tab");
    }

    pub(super) fn select(&mut self, index: usize) {
        let document = self.parked[index].take().unwrap();
        self.parked[self.index] = Some(std::mem::replace(&mut self.active, document));
        self.index = index;
    }

    pub(super) fn open(&mut self, document: Document, reuse_blank: bool) {
        if reuse_blank && self.active.is_blank() {
            self.active = document;
        } else {
            self.parked[self.index] = Some(std::mem::replace(&mut self.active, document));
            self.index = self.len();
            self.parked.push(None);
        }
    }

    pub(super) fn remove(&mut self, index: usize) {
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

impl Editor {
    pub(super) fn load_path(&mut self, p: &Path) -> bool {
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

    pub(super) fn tab_for_path(&self, path: &Path) -> Option<usize> {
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

    pub(super) fn reload_from_disk(&mut self) {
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

    pub(super) fn reload_document(
        &mut self,
        path: &Path,
        stamp: safety::FileStamp,
    ) -> std::io::Result<()> {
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

    pub(super) fn check_external_change(&mut self) {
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

    pub(super) fn offer_recovery(&mut self, path: &Path) {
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

    pub(super) fn offer_untitled_recovery(&mut self) {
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

    pub(super) fn restore_drafts(&mut self) {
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

    /// Restore the named documents of the last workspace, without loading
    /// unbounded data or changing the existing crash-recovery workflow.
    pub(super) fn restore_named_tabs(
        &mut self,
        saved: Vec<(PathBuf, Position)>,
        active: Option<PathBuf>,
        sidebar: bool,
        split: Option<(PathBuf, f32)>,
    ) {
        self.sidebar_open = sidebar;
        let zoom = self.settings.font_size / DEFAULT_FONT_SIZE;
        let mut remaining = 256 * 1024 * 1024u64;
        let mut skipped = 0;
        let mut order = Vec::new();
        for (path, position) in saved {
            let Some(meta) = fs::metadata(&path).ok().filter(|meta| meta.is_file()) else {
                skipped += 1;
                continue;
            };
            if self.tab_for_path(&path).is_none() {
                if meta.len() > remaining {
                    skipped += 1;
                    continue;
                }
                remaining -= meta.len();
                if !self.load_path(&path) {
                    skipped += 1;
                    continue;
                }
            }
            if let Some(index) = self.tab_for_path(&path) {
                let tab = self.tabs.get_mut(index);
                tab.buffer.set_selection(position.caret, position.caret);
                tab.scroll_px = position.y * zoom;
                tab.scroll_x_px = position.x * zoom;
                if !order.contains(&path) {
                    order.push(path);
                }
            }
        }
        for (to, path) in order.iter().enumerate() {
            if let Some(from) = self.tab_for_path(path) {
                self.tabs.reorder(from, to);
            }
        }
        if let Some(index) = active.as_deref().and_then(|path| self.tab_for_path(path)) {
            self.activate_tab(index);
        }
        if let Some((path, fraction)) = split {
            self.restore_split(&path, fraction);
        }
        self.reveal_active_tab();
        self.clamp_scroll();
        if skipped > 0 {
            self.tabs.active.status_error = Some(format!("{skipped} previous tab(s) could not be restored (missing files or startup memory limit)."));
        }
    }

    pub(super) fn remember_position(&mut self) {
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

    pub(super) fn save_session(&mut self) {
        self.remember_position();
        let mut session = self.session.borrow_mut();
        session.active.clone_from(&self.tabs.active.path);
        session.roots = self.workspace_roots();
        session.sidebar_open = self.sidebar_open;
        let zoom = self.settings.font_size / DEFAULT_FONT_SIZE;
        session.tabs = (0..self.tabs.len())
            .filter_map(|index| {
                let tab = self.tabs.get(index);
                let path = tab.path.clone()?;
                Some((
                    path,
                    Position {
                        caret: tab.buffer.selections().first().map_or(0, |sel| sel.head),
                        x: tab.scroll_x_px / zoom,
                        y: tab.scroll_px / zoom,
                    },
                ))
            })
            .take(crate::session::OPEN_TAB_LIMIT)
            .collect();
        session.split = self.split_session();
        if let Err(err) = session.write() {
            eprintln!("could not save session: {err}");
        }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reordering_preserves_active_document_and_dirty_buffers() {
        let mut tabs = Tabs::new(Document::blank());
        tabs.active.buffer.insert_str("first");
        tabs.open(Document::blank(), false);
        tabs.active.buffer.insert_str("second");
        tabs.open(Document::blank(), false);
        tabs.active.buffer.insert_str("third");
        let active = tabs.active.id;
        tabs.reorder(2, 0);
        assert_eq!(tabs.index, 0);
        assert_eq!(tabs.active.id, active);
        assert_eq!(tabs.get(1).buffer.slice(0, 5), "first");
        assert_eq!(tabs.get(2).buffer.slice(0, 6), "second");
        tabs.reorder(2, 0);
        assert_eq!(tabs.index, 1);
        assert_eq!(tabs.active.id, active);
        assert_eq!(tabs.active.buffer.slice(0, 5), "third");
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
    fn idle_recovery_finishes_before_clear_or_newer_write() -> std::io::Result<()> {
        let temp = tempfile::tempdir()?;
        let target = temp.path().join("draft.txt");
        let mut doc = Document::blank();
        doc.draft_recovery = Some(target.clone());
        doc.buffer.insert_str("first");
        assert!(doc.start_recovery());
        doc.buffer.insert_str(" second");
        assert!(doc.save_recovery()?);
        assert_eq!(fs::read_to_string(&target)?, "first second");
        doc.buffer.insert_str(" third");
        assert!(doc.start_recovery());
        doc.clear_recovery();
        assert!(!target.exists());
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
}
