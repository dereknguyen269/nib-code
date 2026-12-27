use super::*;
use crate::definition::semantic::tools::{self, Action, Edit, Item, Reply};
use std::collections::BTreeMap;

type Version = (u64, u64, u64);
type Snapshot = HashMap<PathBuf, Version>;
type ByteEdit = (usize, usize, String);

#[derive(Default)]
pub(super) struct CodeTools {
    pending: Option<mpsc::Receiver<Result<Reply, String>>>,
    pending_edits: Option<mpsc::Receiver<Result<EditPlan, String>>>,
    context: Option<Context>,
    prompt: Option<String>,
    items: Vec<Option<Item>>,
    diagnostics: HashMap<usize, String>,
    diagnostic_document: Option<Version>,
    item_document: Option<Version>,
    item_caret: Option<Selection>,
}

struct Context {
    origin: Version,
    caret: Option<Selection>,
    open: Snapshot,
    action: Action,
    started: std::time::SystemTime,
}

fn doc_version(doc: &Document) -> Version {
    (doc.id, doc.generation, doc.buffer.version())
}

impl Context {
    fn applies_to(&self, doc: &Document) -> bool {
        self.origin == doc_version(doc)
            && self
                .caret
                .is_none_or(|caret| doc.buffer.selections().first() == Some(&caret))
    }
}

fn byte_offset(buffer: &Buffer, (line, column): (usize, usize)) -> Option<usize> {
    let (start, end) = buffer.line_content_range(line)?;
    let mut units = 0;
    for (offset, ch) in buffer.slice(start, end).char_indices() {
        if units == column {
            return Some(start + offset);
        }
        units += ch.len_utf16();
        if units > column {
            return None;
        }
    }
    (units == column).then_some(end)
}

impl Editor {
    pub(super) fn code_status(&self, line: usize) -> Option<String> {
        if let Some(prompt) = &self.code_tools.prompt {
            return Some(format!(
                "Rename symbol to: {prompt}▏  Enter Rename · Esc Cancel"
            ));
        }
        if let Some(picker) = self
            .quick_open
            .as_ref()
            .filter(|picker| picker.mode == SearchMode::Text)
        {
            if picker.search_error || picker.limited() {
                return None;
            }
            return Some(if picker.previewing {
                "Enter Jump · Shift+Enter Apply Preview · Esc Close".into()
            } else if picker.replacement_input.is_some() {
                "Enter Preview · Esc Back".into()
            } else {
                format!(
                    "{}Alt+R Regex · {}Alt+C Case · Shift+Enter Replace",
                    MOD_KEY, MOD_KEY
                )
            });
        }
        if self.code_tools.pending_edits.is_some() {
            return Some("Checking files before applying edits…".into());
        }
        if self.code_tools.pending.is_some() {
            return Some("Waiting for language tools…".into());
        }
        if self.has_diagnostic(line) {
            return self.code_tools.diagnostics.get(&line).cloned();
        }
        None
    }

    pub(super) fn show_problems(&mut self) {
        let Some(path) = self.tabs.active.path.clone() else {
            return;
        };
        if self.code_tools.diagnostic_document != Some(doc_version(&self.tabs.active)) {
            self.run_code_tool(Action::Diagnose);
            return;
        }
        let mut problems: Vec<_> = self.code_tools.diagnostics.iter().collect();
        problems.sort_unstable_by_key(|(line, _)| **line);
        if problems.is_empty() {
            self.tabs.active.status_error = Some("No problems in current file.".into());
            self.window.request_redraw();
            return;
        }
        let items = problems
            .into_iter()
            .map(|(&line, message)| Item {
                label: format!("Line {} · {}", line + 1, message),
                location: Some(tools::Location {
                    path: path.clone(),
                    start: (line, 0),
                    end: (line, 0),
                }),
                edit: None,
            })
            .collect();
        self.show_items(items);
    }

    pub(super) fn has_diagnostic(&self, line: usize) -> bool {
        self.code_tools.diagnostic_document == Some(doc_version(&self.tabs.active))
            && self.code_tools.diagnostics.contains_key(&line)
    }

    pub(super) fn rename_prompt(&mut self) {
        if self.tabs.active.read_only {
            return;
        }
        self.close_menus();
        self.close_find();
        self.terminal.focused = false;
        self.code_tools.prompt = Some(String::new());
        self.window.request_redraw();
    }

    pub(super) fn code_tools_prompt_active(&self) -> bool {
        self.code_tools.prompt.is_some()
    }

    pub(super) fn insert_code_prompt(&mut self, text: &str) -> bool {
        if let Some(prompt) = &mut self.code_tools.prompt {
            prompt.extend(
                text.chars()
                    .take_while(|ch| !ch.is_control())
                    .take(256usize.saturating_sub(prompt.chars().count())),
            );
            true
        } else {
            false
        }
    }

    pub(super) fn handle_code_prompt(&mut self, event: &KeyEvent) -> bool {
        let Some(prompt) = &mut self.code_tools.prompt else {
            return false;
        };
        match &event.logical_key {
            Key::Named(NamedKey::Escape) => self.code_tools.prompt = None,
            Key::Named(NamedKey::Backspace) => {
                prompt.pop();
            }
            Key::Named(NamedKey::Enter) => {
                if !prompt.trim().is_empty() {
                    let name = self.code_tools.prompt.take().unwrap();
                    self.run_code_tool(Action::Rename(name));
                }
            }
            _ => {
                if let Some(text) = event
                    .text
                    .as_deref()
                    .filter(|text| !text.chars().any(char::is_control))
                {
                    prompt.push_str(text);
                }
            }
        }
        self.window.request_redraw();
        true
    }

    pub(super) fn run_code_tool(&mut self, action: Action) {
        if self.code_tools.pending.is_some() || self.code_tools.pending_edits.is_some() {
            return;
        }
        self.terminal.focused = false;
        if self.find_open || self.goto.is_some() {
            self.find_return = None;
            self.close_find();
        }
        let doc = &self.tabs.active;
        let (Some(path), Some(language)) = (doc.path.clone(), self.syntax) else {
            self.tabs.active.status_error = Some("Open a supported source file first.".into());
            return;
        };
        if doc.read_only || doc.buffer.len_bytes() > definition::MAX_SOURCE_BYTES {
            self.tabs.active.status_error =
                Some("Language tools require an editable source file up to 2 MiB.".into());
            return;
        }
        let head = self.primary_head();
        let line = doc.buffer.line_of_offset(head);
        let col = doc
            .buffer
            .slice(doc.buffer.line_start(line).unwrap(), head)
            .encode_utf16()
            .count();
        let origin = doc_version(doc);
        let caret = match action {
            Action::Complete | Action::Hover | Action::References | Action::Rename(_) => {
                doc.buffer.selections().first().copied()
            }
            Action::Diagnose | Action::Format { .. } => None,
        };
        let source = doc.buffer.rope().clone();
        let roots = self.workspace_roots();
        let root = roots
            .iter()
            .filter(|root| path.starts_with(root))
            .max_by_key(|root| root.components().count())
            .cloned();
        let Some(trusted_root) = self.authorize_language_tool(&path, root.as_deref(), language)
        else {
            self.tabs.active.status_error = Some(
                "Language tools require a trusted project. Use Reset Workspace Trust to change your choice.".into(),
            );
            self.window.request_redraw();
            return;
        };
        let pool = self.trust.pool.clone();
        let pool_generation = pool.generation();
        let mut open = Vec::new();
        let mut versions = HashMap::new();
        for index in 0..self.tabs.len() {
            let doc = self.tabs.get(index);
            if let Some(file) = doc.path.as_ref() {
                versions.insert(file.clone(), doc_version(doc));
                if *file != path
                    && !doc.read_only
                    && doc.buffer.len_bytes() <= definition::MAX_SOURCE_BYTES
                    && syntax::Language::for_path(file) == Some(language)
                {
                    open.push((file.clone(), doc.buffer.rope().clone()));
                }
            }
        }
        let (sender, receiver) = mpsc::channel();
        let proxy = self.event_proxy.clone();
        let id = self.window.id();
        // This flag is only needed when applying a rename result.
        let context_action = match &action {
            Action::Rename(name) => Action::Rename(name.clone()),
            Action::Diagnose => Action::Diagnose,
            _ => Action::Hover,
        };
        self.code_tools.context = Some(Context {
            origin,
            caret,
            open: versions,
            action: context_action,
            started: std::time::SystemTime::now(),
        });
        self.code_tools.pending = Some(receiver);
        self.tabs.active.status_error = None;
        std::thread::spawn(move || {
            let open = open
                .into_iter()
                .map(|(path, rope)| (path, Some(rope.to_string())))
                .collect();
            let result = tools::request(
                &path,
                &source.to_string(),
                (line, col),
                language,
                definition::semantic::ToolScope {
                    workspace: root.as_deref(),
                    approved_root: &trusted_root,
                    pool: Some((&pool, pool_generation)),
                },
                &open,
                &action,
            );
            let _ = sender.send(result);
            let _ = proxy.send_event(Wake::CodeToolsReady(id));
        });
        self.window.request_redraw();
    }

    pub(super) fn invalidate_code_tool_caret(&mut self) {
        if self.code_tools.context.as_ref().is_some_and(|context| {
            context.caret.is_some() && !context.applies_to(&self.tabs.active)
        }) {
            self.code_tools.context = None;
        }
    }

    pub(super) fn poll_code_tools(&mut self) {
        let Some(receiver) = &self.code_tools.pending else {
            return;
        };
        let reply = match receiver.try_recv() {
            Ok(reply) => reply,
            Err(mpsc::TryRecvError::Empty) => return,
            Err(mpsc::TryRecvError::Disconnected) => {
                Err("Language tools stopped unexpectedly.".into())
            }
        };
        self.code_tools.pending = None;
        let Some(context) = self.code_tools.context.take() else {
            self.window.request_redraw();
            return;
        };
        if !context.applies_to(&self.tabs.active)
            || (context.caret.is_some()
                && (self.quick_open.is_some()
                    || self.toolbar_menu.is_some()
                    || self.recent_picker.is_some()
                    || self.find_open
                    || self.goto.is_some()
                    || self.code_tools.prompt.is_some()
                    || self.terminal_active()))
        {
            self.window.request_redraw();
            return;
        }
        let result = match reply {
            Ok(Reply::Items(items)) => {
                if matches!(context.action, Action::Diagnose) {
                    self.code_tools.diagnostic_document = Some(context.origin);
                    self.code_tools.diagnostics = items
                        .iter()
                        .filter_map(|item| {
                            let line = item.location.as_ref()?.start.0;
                            Some((line, item.label.lines().next()?.to_owned()))
                        })
                        .collect();
                }
                self.show_code_items(items);
                self.code_tools.item_caret = context.caret;
                Ok(())
            }
            Ok(Reply::Hover(text)) if !text.trim().is_empty() => {
                self.show_code_items(
                    text.lines()
                        .filter(|line| !line.trim().is_empty())
                        .take(100)
                        .map(|line| Item {
                            label: line.into(),
                            location: None,
                            edit: None,
                        })
                        .collect(),
                );
                Ok(())
            }
            Ok(Reply::Hover(_)) => Err("No information at the caret.".into()),
            Ok(Reply::Edits(edits)) => self.stage_language_edits(edits, context),
            Err(error) => Err(error),
        };
        if let Err(error) = result {
            self.tabs.active.status_error = Some(error);
        }
        self.window.request_redraw();
    }

    fn show_code_items(&mut self, items: Vec<Item>) {
        if items.is_empty() {
            self.tabs.active.status_error = Some("No results from the language server.".into());
            return;
        }
        self.show_items(items);
    }

    pub(super) fn show_items(&mut self, items: Vec<Item>) {
        self.close_menus();
        self.close_find();
        self.terminal.focused = false;
        self.quick_open = Some(QuickOpen::items(
            items
                .iter()
                .map(|item| item.label.replace(['\r', '\n'], " ")),
        ));
        self.code_tools.items = items.into_iter().map(Some).collect();
        self.code_tools.item_document = Some(doc_version(&self.tabs.active));
        self.code_tools.item_caret = None;
        self.window.request_redraw();
    }

    pub(super) fn choose_code_item(&mut self, index: usize) {
        let Some(item) = self.code_tools.items.get_mut(index).and_then(Option::take) else {
            return;
        };
        if let Some(edit) = item.edit {
            let doc = &mut self.tabs.active;
            if self.code_tools.item_document == Some(doc_version(doc))
                && self.code_tools.item_caret == doc.buffer.selections().first().copied()
                && !doc.read_only
                && doc.path.as_ref() == Some(&edit.location.path)
            {
                if let Some((start, end)) = byte_offset(&doc.buffer, edit.location.start)
                    .zip(byte_offset(&doc.buffer, edit.location.end))
                    .filter(|(start, end)| start <= end)
                {
                    doc.buffer.replace_range(start, end, &edit.text);
                    self.post_edit();
                }
            }
        } else if let Some(location) = item.location {
            if self.load_path(&location.path) {
                let doc = &mut self.tabs.active;
                if let Some(start) = byte_offset(&doc.buffer, location.start) {
                    let end = byte_offset(&doc.buffer, location.end)
                        .unwrap_or(start)
                        .max(start);
                    doc.buffer.set_selection(start, end);
                    self.after_cursor_move();
                }
            }
        }
        self.window.request_redraw();
    }

    fn stage_language_edits(&mut self, edits: Vec<Edit>, context: Context) -> Result<(), String> {
        if edits.is_empty() {
            return Err("The language server returned no edits.".into());
        }
        let sources = self.edit_sources(edits.iter().map(|edit| edit.location.path.as_path()));
        self.stage_edits(move || prepare_language_edits(edits, context, sources));
        Ok(())
    }

    fn edit_sources<'a>(
        &self,
        paths: impl Iterator<Item = &'a Path>,
    ) -> HashMap<PathBuf, OpenSource> {
        let paths: std::collections::HashSet<_> = paths.collect();
        (0..self.tabs.len())
            .filter_map(|index| {
                let doc = self.tabs.get(index);
                let path = doc
                    .path
                    .as_ref()
                    .filter(|path| paths.contains(path.as_path()))?;
                let rope = (!doc.read_only
                    && doc.buffer.len_bytes() <= definition::MAX_SOURCE_BYTES)
                    .then(|| doc.buffer.rope().clone());
                Some((
                    path.clone(),
                    OpenSource {
                        rope,
                        version: doc_version(doc),
                        stamp: doc.file_stamp,
                    },
                ))
            })
            .collect()
    }

    fn stage_edits(&mut self, prepare: impl FnOnce() -> Result<EditPlan, String> + Send + 'static) {
        let (sender, receiver) = mpsc::channel();
        let proxy = self.event_proxy.clone();
        let id = self.window.id();
        self.code_tools.pending_edits = Some(receiver);
        std::thread::spawn(move || {
            let _ = sender.send(prepare());
            let _ = proxy.send_event(Wake::CodeEditsReady(id));
        });
        self.window.request_redraw();
    }

    pub(super) fn poll_code_edits(&mut self) {
        let Some(receiver) = &self.code_tools.pending_edits else {
            return;
        };
        let plan = match receiver.try_recv() {
            Ok(plan) => plan,
            Err(mpsc::TryRecvError::Empty) => return,
            Err(mpsc::TryRecvError::Disconnected) => {
                Err("Preparing edits stopped unexpectedly.".into())
            }
        };
        self.code_tools.pending_edits = None;
        let result = plan.and_then(|plan| {
            if let Some(title) = &plan.confirmation {
                let edits = plan.files.iter().map(|file| file.edits.len()).sum::<usize>();
                let files = plan.files.len();
                if rfd::MessageDialog::new().set_parent(&*self.window).set_title(title)
                    .set_description(format!("Apply {edits} edits across {files} files? The affected files will open as unsaved tabs."))
                    .set_buttons(rfd::MessageButtons::YesNo).show() != rfd::MessageDialogResult::Yes {
                    return Ok(());
                }
            }
            self.apply_file_edits(plan.files)
        });
        if let Err(error) = result {
            self.tabs.active.status_error = Some(error);
        }
        self.window.request_redraw();
    }

    pub(super) fn handle_project_search_key(&mut self, event: &KeyEvent) -> bool {
        let Some(picker) = &mut self.quick_open else {
            return false;
        };
        if picker.mode != SearchMode::Text {
            return false;
        }
        let primary = if cfg!(target_os = "macos") {
            self.modifiers_super
        } else {
            self.modifiers_control
        };
        if primary && self.modifiers_alt {
            match event.physical_key {
                PhysicalKey::Code(KeyCode::KeyR) => picker.regex = !picker.regex,
                PhysicalKey::Code(KeyCode::KeyC) => picker.case_sensitive = !picker.case_sensitive,
                _ => return false,
            }
            picker.filter();
        } else if picker.previewing
            && self.modifiers_shift
            && event.logical_key == Key::Named(NamedKey::Enter)
        {
            self.apply_project_preview();
            return true;
        } else if let Some(input) = &mut picker.replacement_input {
            if picker.previewing {
                if event.logical_key == Key::Named(NamedKey::Escape) {
                    picker.previewing = false;
                    picker.filter();
                } else {
                    return false;
                }
            } else {
                match event.logical_key {
                    Key::Named(NamedKey::Escape) => picker.replacement_input = None,
                    Key::Named(NamedKey::Enter) => {
                        picker.previewing = true;
                        picker.filter();
                    }
                    Key::Named(
                        NamedKey::Backspace
                        | NamedKey::Delete
                        | NamedKey::ArrowLeft
                        | NamedKey::ArrowRight
                        | NamedKey::Home
                        | NamedKey::End,
                    ) => {
                        picker.replace_cursor.key(
                            input,
                            &mut picker.replace_select_all,
                            &event.logical_key,
                            self.modifiers_shift,
                        );
                    }
                    Key::Character(ref key) if primary && key.eq_ignore_ascii_case("a") => {
                        picker.replace_select_all = true
                    }
                    _ if !primary && self.preedit.is_empty() => {
                        if let Some(text) = event
                            .text
                            .as_deref()
                            .filter(|text| !text.chars().any(char::is_control))
                        {
                            picker.insert_text(text);
                        }
                    }
                    _ => {}
                }
            }
        } else if self.modifiers_shift
            && event.logical_key == Key::Named(NamedKey::Enter)
            && !picker.query.is_empty()
        {
            picker.replacement_input = Some(String::new());
            picker.replace_cursor.reset();
            picker.replace_select_all = false;
        } else {
            return false;
        }
        self.menu_cache.clear();
        self.window.request_redraw();
        true
    }

    fn apply_project_preview(&mut self) {
        let Some(picker) = &self.quick_open else {
            return;
        };
        if picker.limited()
            || picker.search_pending()
            || picker.search_error
            || picker.results.is_empty()
            || self.code_tools.pending_edits.is_some()
        {
            return;
        }
        let sources = self.edit_sources(picker.results.iter().map(|hit| hit.path.as_path()));
        let results = self.quick_open.take().unwrap().results;
        self.menu_cache.clear();
        self.stage_edits(move || prepare_project_edits(results, sources));
    }

    fn apply_file_edits(&mut self, files: Vec<PreparedFile>) -> Result<(), String> {
        let mut targets = Vec::new();
        for file in &files {
            let index = self.tab_for_path(&file.path);
            if file.version != index.map(|index| doc_version(self.tabs.get(index)))
                || safety::file_stamp(&file.path).ok() != file.stamp
            {
                return Err(format!(
                    "{} changed. Run the command again.",
                    file.path.display()
                ));
            }
            targets.push(index);
        }
        let original = self.tabs.index;
        let mut first_target = None;
        let mut active_changed = false;
        for (file, index) in files.into_iter().zip(targets) {
            let index = if let Some(index) = index {
                index
            } else {
                self.park_document();
                self.tabs.open(file.unopened.unwrap(), false);
                self.tabs.index
            };
            first_target.get_or_insert(index);
            let doc = self.tabs.get_mut(index);
            doc.buffer.replace_matches_preserving_selections(file.edits);
            doc.last_edit = Instant::now();
            doc.status_error = None;
            active_changed |= index == original;
        }
        let index = if active_changed {
            original
        } else {
            first_target.unwrap_or(original)
        };
        if index != self.tabs.index {
            self.adjust_split_before_tab_change(index);
            self.tabs.select(index);
        }
        self.reset_document_ui();
        self.post_edit();
        self.save_session();
        Ok(())
    }
}

struct OpenSource {
    rope: Option<nib_core::Rope>,
    version: Version,
    stamp: Option<safety::FileStamp>,
}

struct EditPlan {
    confirmation: Option<String>,
    files: Vec<PreparedFile>,
}

struct PreparedFile {
    path: PathBuf,
    version: Option<Version>,
    stamp: Option<safety::FileStamp>,
    unopened: Option<Document>,
    edits: Vec<ByteEdit>,
}

impl PreparedFile {
    fn prepare<T>(
        path: PathBuf,
        sources: &mut HashMap<PathBuf, OpenSource>,
        input: T,
        translate: impl FnOnce(T, &Buffer) -> Result<Vec<ByteEdit>, String>,
    ) -> Result<Self, String> {
        let (version, stamp, buffer) = if let Some(source) = sources.remove(&path) {
            let rope = source
                .rope
                .ok_or_else(|| format!("{} is read-only or too large.", path.display()))?;
            (
                Some(source.version),
                source.stamp,
                Buffer::from_text(&rope.to_string()),
            )
        } else {
            let stamp =
                safety::file_stamp(&path).map_err(|err| format!("{}: {err}", path.display()))?;
            if stamp.0 > definition::MAX_SOURCE_BYTES as u64 {
                return Err(format!("{} exceeds the source size limit.", path.display()));
            }
            if safety::recovery_path(&path).exists() {
                return Err(format!(
                    "Open {} and review its recovery snapshot first.",
                    path.display()
                ));
            }
            let source = definition::read_source(&path).ok_or_else(|| {
                format!("{} is binary, too large, or unreadable.", path.display())
            })?;
            if safety::file_stamp(&path).ok() != Some(stamp) {
                return Err(format!(
                    "{} changed while it was being read.",
                    path.display()
                ));
            }
            (None, Some(stamp), Buffer::from_text(&source))
        };
        let mut edits = translate(input, &buffer)?;
        edits.sort_by_key(|edit| (edit.0, edit.1));
        if edits
            .windows(2)
            .any(|pair| pair[0].1 > pair[1].0 || pair[0].0 == pair[1].0)
        {
            return Err(format!("Overlapping edits in {}.", path.display()));
        }
        let unopened = version.is_none().then(|| {
            let mut doc = Document::new(buffer, Some(path.clone()), false, None);
            doc.file_stamp = stamp;
            doc
        });
        Ok(Self {
            path,
            version,
            stamp,
            unopened,
            edits,
        })
    }
}

fn prepare_language_edits(
    edits: Vec<Edit>,
    context: Context,
    mut sources: HashMap<PathBuf, OpenSource>,
) -> Result<EditPlan, String> {
    let mut by_path = BTreeMap::<_, Vec<_>>::new();
    for edit in edits {
        by_path
            .entry(edit.location.path.clone())
            .or_default()
            .push(edit);
    }
    let mut files = Vec::new();
    for (path, edits) in by_path {
        let expected = context.open.get(&path).copied();
        let file = PreparedFile::prepare(path, &mut sources, edits, |edits, buffer| {
            edits
                .into_iter()
                .map(|edit| {
                    let start = byte_offset(buffer, edit.location.start)?;
                    let end = byte_offset(buffer, edit.location.end)?;
                    (start <= end).then_some((start, end, edit.text))
                })
                .collect::<Option<Vec<_>>>()
                .ok_or_else(|| "The language server returned an invalid edit range.".to_owned())
        })?;
        if expected != file.version
            || (expected.is_none()
                && file
                    .stamp
                    .and_then(|(_, time)| time)
                    .is_none_or(|time| time > context.started))
        {
            return Err(format!(
                "{} changed during the request. Run it again.",
                file.path.display()
            ));
        }
        files.push(file);
    }
    let confirmation = match context.action {
        Action::Rename(name) => Some(format!("Rename symbol to {name:?}")),
        _ => None,
    };
    Ok(EditPlan {
        confirmation,
        files,
    })
}

fn prepare_project_edits(
    results: Vec<crate::quick_open::SearchResult>,
    mut sources: HashMap<PathBuf, OpenSource>,
) -> Result<EditPlan, String> {
    let mut matches = BTreeMap::<_, Vec<_>>::new();
    for result in results {
        matches.entry(result.path.clone()).or_default().push(result);
    }
    let mut files = Vec::new();
    for (path, matches) in matches {
        files.push(PreparedFile::prepare(
            path,
            &mut sources,
            matches,
            |matches, buffer| {
                let stale = || "The file changed. Preview the replacement again.".to_owned();
                let first = matches.first().ok_or_else(stale)?;
                let snapshot = Arc::clone(&first.replacement.as_ref().ok_or_else(stale)?.source);
                if !buffer
                    .rope()
                    .chunks()
                    .flat_map(str::bytes)
                    .eq(snapshot.bytes())
                {
                    return Err(format!(
                        "{} changed. Preview the replacement again.",
                        first.path.display()
                    ));
                }
                matches
                    .into_iter()
                    .map(|result| {
                        let (range, _) = result.text_match.ok_or_else(stale)?;
                        let replacement = result.replacement.ok_or_else(stale)?;
                        if !Arc::ptr_eq(&snapshot, &replacement.source) {
                            return Err(stale());
                        }
                        Ok((range.start, range.end, replacement.text))
                    })
                    .collect()
            },
        )?);
    }
    Ok(EditPlan {
        confirmation: Some("Apply project replacement".into()),
        files,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn project_preview_rejects_changes_even_when_the_match_still_fits() {
        use crate::quick_open::{ReplacementPreview, SearchResult};
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("sample.txt");
        fs::write(&path, "old context\n").unwrap();
        let result = SearchResult {
            path: path.clone(),
            label: String::new(),
            command: None,
            function: None,
            text_match: Some((nib_core::Match { start: 0, end: 3 }, "old".into())),
            replacement: Some(ReplacementPreview {
                text: "new".into(),
                source: Arc::from("old context\n"),
            }),
            item: None,
        };
        let plan = prepare_project_edits(vec![result.clone()], HashMap::new()).unwrap();
        assert_eq!(plan.files[0].edits, vec![(0, 3, "new".into())]);
        assert_eq!(fs::read_to_string(&path).unwrap(), "old context\n");
        fs::write(&path, "old context\nold context\n").unwrap();
        assert!(prepare_project_edits(vec![result], HashMap::new()).is_err());
    }

    #[test]
    fn completion_context_is_stale_after_a_caret_move_without_an_edit() {
        let mut doc = Document::new(Buffer::from_text("first second"), None, false, None);
        let version = doc_version(&doc);
        let context = Context {
            origin: version,
            caret: Some(Selection::caret(0)),
            open: HashMap::new(),
            action: Action::Complete,
            started: std::time::SystemTime::now(),
        };
        assert!(context.applies_to(&doc));
        doc.buffer.set_selection(6, 6);
        assert_eq!(doc_version(&doc), version);
        assert!(!context.applies_to(&doc));
    }

    #[test]
    fn language_edit_ranges_require_utf16_boundaries() {
        let buffer = Buffer::from_text("é🙂a\r\nnext");
        assert_eq!(byte_offset(&buffer, (0, 1)), Some(2));
        assert_eq!(byte_offset(&buffer, (0, 2)), None);
        assert_eq!(byte_offset(&buffer, (0, 4)), Some(7));
        assert_eq!(byte_offset(&buffer, (0, 5)), None);
        assert_eq!(byte_offset(&buffer, (1, 1)), Some(10));
    }
}
