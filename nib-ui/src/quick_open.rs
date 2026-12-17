use crate::definition::{self, Function};
use crate::editor::commands::Command;
use crate::syntax::Language;
use crate::workspace::scan_folders;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver};
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};

const RESULT_LIMIT: usize = 8;
const TEXT_MATCH_LIMIT: usize = 1000;
const TEXT_BYTE_LIMIT: usize = 128 * 1024 * 1024;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Files,
    Functions,
    Commands,
    Text,
}

#[derive(Clone)]
pub struct SearchResult {
    pub path: PathBuf,
    pub label: String,
    pub function: Option<Function>,
    pub command: Option<Command>,
    pub text_match: Option<(nib_core::Match, String)>,
}

struct Entry {
    result: SearchResult,
    name: String,
    searchable: String,
}

pub struct QuickOpen {
    pub mode: Mode,
    pub query: String,
    pub selected: usize,
    pub results: Vec<SearchResult>,
    pending: Option<Receiver<(Vec<Entry>, bool)>>,
    entries: Vec<Entry>,
    commands: Vec<Entry>,
    limited: bool,
    text_search: Option<TextSearch>,
}

struct TextSearch {
    requests: mpsc::Sender<(usize, String)>,
    results: Receiver<(usize, Vec<SearchResult>, bool)>,
    generation: Arc<AtomicUsize>,
    searching: bool,
}

impl Drop for TextSearch {
    fn drop(&mut self) {
        self.generation.fetch_add(1, Ordering::Relaxed);
    }
}

impl QuickOpen {
    pub fn text(
        roots: Vec<PathBuf>,
        open: impl FnOnce() -> HashMap<PathBuf, Option<String>> + Send + 'static,
        ready: impl Fn() + Send + 'static,
    ) -> Self {
        let (requests, queries) = mpsc::channel::<(usize, String)>();
        let (sender, results) = mpsc::channel();
        let generation = Arc::new(AtomicUsize::new(0));
        let current = generation.clone();
        std::thread::spawn(move || {
            let open = open();
            let (mut paths, limited) = scan_folders(&roots);
            paths.extend(
                open.keys()
                    .filter(|path| {
                        roots.is_empty() || roots.iter().any(|root| path.starts_with(root))
                    })
                    .cloned(),
            );
            paths.sort_unstable();
            paths.dedup();
            while let Ok(mut request) = queries.recv() {
                while let Ok(newer) = queries.try_recv() {
                    request = newer;
                }
                let (id, query) = request;
                let cancelled = || current.load(Ordering::Relaxed) != id;
                let (matches, truncated) = scan_text(&roots, &paths, &open, &query, cancelled);
                if !cancelled() {
                    if sender.send((id, matches, limited || truncated)).is_err() {
                        break;
                    }
                    ready();
                }
            }
        });
        let mut picker = Self::with_entries(Mode::Text, Vec::new(), None);
        picker.text_search = Some(TextSearch {
            requests,
            results,
            generation,
            searching: false,
        });
        picker
    }

    pub fn visible_start(&self) -> usize {
        self.selected / RESULT_LIMIT * RESULT_LIMIT
    }

    pub fn visible_results(&self) -> &[SearchResult] {
        let start = self.visible_start().min(self.results.len());
        &self.results[start..(start + RESULT_LIMIT).min(self.results.len())]
    }

    pub fn new(
        roots: Vec<PathBuf>,
        recent: impl IntoIterator<Item = PathBuf>,
        ready: impl FnOnce() + Send + 'static,
    ) -> Self {
        let pending = (!roots.is_empty()).then(|| {
            let (sender, receiver) = mpsc::channel();
            std::thread::spawn(move || {
                let (paths, limited) = scan_folders(&roots);
                let mut entries: Vec<_> = paths
                    .into_iter()
                    .map(|path| Entry::new(&path, &roots, None))
                    .collect();
                entries.sort_unstable_by(|a, b| a.result.label.cmp(&b.result.label));
                if sender.send((entries, limited)).is_ok() {
                    ready();
                }
            });
            receiver
        });
        let entries = if pending.is_none() {
            recent
                .into_iter()
                .map(|path| Entry::new(&path, &[], None))
                .collect()
        } else {
            Vec::new()
        };
        Self::with_entries(Mode::Files, entries, pending)
    }

    pub fn functions(
        roots: Vec<PathBuf>,
        open: impl FnOnce() -> HashMap<PathBuf, Option<String>> + Send + 'static,
        ready: impl FnOnce() + Send + 'static,
    ) -> Self {
        let (sender, receiver) = mpsc::channel();
        std::thread::spawn(move || {
            if sender.send(scan_functions(&roots, open())).is_ok() {
                ready();
            }
        });
        Self::with_entries(Mode::Functions, Vec::new(), Some(receiver))
    }

    fn with_entries(
        mode: Mode,
        entries: Vec<Entry>,
        pending: Option<Receiver<(Vec<Entry>, bool)>>,
    ) -> Self {
        let mut picker = Self {
            mode,
            query: String::new(),
            selected: 0,
            results: Vec::new(),
            pending,
            entries,
            commands: Vec::new(),
            limited: false,
            text_search: None,
        };
        picker.filter();
        picker
    }

    pub fn commands(commands: impl Iterator<Item = Command>) -> Self {
        let mut picker = Self::with_entries(Mode::Commands, Vec::new(), None);
        picker.set_commands(commands);
        picker.filter();
        picker
    }

    pub fn set_commands(&mut self, commands: impl Iterator<Item = Command>) {
        self.commands = commands
            .map(|command| {
                let label = command.label().to_owned();
                Entry {
                    name: label.to_lowercase(),
                    searchable: String::new(),
                    result: SearchResult {
                        label,
                        path: PathBuf::new(),
                        function: None,
                        command: Some(command),
                        text_match: None,
                    },
                }
            })
            .collect();
    }

    pub fn searching_commands(&self) -> bool {
        self.mode == Mode::Commands || (self.mode == Mode::Files && self.query.starts_with('>'))
    }

    pub fn poll(&mut self) -> bool {
        if let Some(search) = &mut self.text_search {
            let mut changed = false;
            while let Ok((id, results, limited)) = search.results.try_recv() {
                if id == search.generation.load(Ordering::Relaxed) {
                    self.results = results;
                    self.limited = limited;
                    self.selected = 0;
                    search.searching = false;
                    changed = true;
                }
            }
            return changed;
        }
        let Some(pending) = &self.pending else {
            return false;
        };
        match pending.try_recv() {
            Ok((entries, limited)) => {
                self.limited = limited;
                self.entries = entries;
            }
            Err(mpsc::TryRecvError::Empty) => return false,
            Err(mpsc::TryRecvError::Disconnected) => {}
        }
        self.pending = None;
        if !self.searching_commands() {
            self.filter();
        }
        true
    }

    pub fn empty_label(&self) -> &str {
        if let Some(search) = &self.text_search {
            return if self.query.is_empty() {
                "Type a keyword to search project contents"
            } else if search.searching {
                "Searching project contents…"
            } else {
                "No matching text in project files or open tabs"
            };
        }
        if self.searching_commands() {
            return "No matching commands";
        }
        if self.pending.is_some() {
            match self.mode {
                Mode::Files => "Scanning workspace…",
                Mode::Functions => "Scanning for functions…",
                Mode::Commands => "No matching commands",
                Mode::Text => unreachable!(),
            }
        } else {
            match (self.mode, self.query.trim().is_empty()) {
                (Mode::Files, true) => "No files. Open a folder to search its files.",
                (Mode::Files, false) => "No matching files",
                (Mode::Functions, true) => "No functions found. Open a source file or folder.",
                (Mode::Functions, false) => "No matching functions",
                (Mode::Commands, _) => "No matching commands",
                (Mode::Text, _) => unreachable!(),
            }
        }
    }

    pub fn limited(&self) -> bool {
        self.limited
    }

    pub fn filter(&mut self) {
        if let Some(search) = &mut self.text_search {
            let id = search.generation.fetch_add(1, Ordering::Relaxed) + 1;
            self.results.clear();
            self.selected = 0;
            self.limited = false;
            search.searching = !self.query.is_empty();
            let _ = search.requests.send((id, self.query.clone()));
            return;
        }
        let (entries, query) = if self.searching_commands() {
            (
                &self.commands,
                self.query.strip_prefix('>').unwrap_or(&self.query),
            )
        } else {
            (&self.entries, self.query.as_str())
        };
        let query = query.trim().to_lowercase();
        let mut best = Vec::new();
        for (index, entry) in entries.iter().enumerate() {
            let Some(rank) = rank(&query, entry) else {
                continue;
            };
            let key = (rank, index);
            let position = best.partition_point(|&current| current <= key);
            if position < RESULT_LIMIT {
                best.insert(position, key);
                best.truncate(RESULT_LIMIT);
            }
        }
        self.results = best
            .into_iter()
            .map(|(_, index)| entries[index].result.clone())
            .collect();
        self.selected = 0;
    }
}

impl Entry {
    fn new(path: &Path, roots: &[PathBuf], function: Option<Function>) -> Self {
        let relative_path = roots
            .iter()
            .filter(|root| path.starts_with(root))
            .max_by_key(|root| root.as_os_str().len())
            .and_then(|root| {
                let base = if roots.len() == 1 {
                    root
                } else {
                    root.parent()?
                };
                path.strip_prefix(base).ok()
            })
            .unwrap_or(path)
            .to_string_lossy();
        let (name, label) = if let Some(function) = &function {
            (
                function.name.to_lowercase(),
                format!("{}   ·   {relative_path}:{}", function.name, function.line),
            )
        } else {
            (
                path.file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .to_lowercase(),
                relative_path.into_owned(),
            )
        };
        Self {
            searchable: label.to_lowercase(),
            result: SearchResult {
                path: path.to_owned(),
                label,
                function,
                command: None,
                text_match: None,
            },
            name,
        }
    }
}

// All disk reads and whole-document scans run on the search worker. Budgets
// bound work even for generated trees, long lines, and very frequent matches.
fn scan_text(
    roots: &[PathBuf],
    paths: &[PathBuf],
    open: &HashMap<PathBuf, Option<String>>,
    query: &str,
    cancelled: impl Fn() -> bool,
) -> (Vec<SearchResult>, bool) {
    scan_text_within(roots, paths, open, query, TEXT_BYTE_LIMIT, cancelled)
}

fn scan_text_within(
    roots: &[PathBuf],
    paths: &[PathBuf],
    open: &HashMap<PathBuf, Option<String>>,
    query: &str,
    byte_limit: usize,
    cancelled: impl Fn() -> bool,
) -> (Vec<SearchResult>, bool) {
    let mut results = Vec::new();
    if query.is_empty() {
        return (results, false);
    }
    let Ok(pattern) = regex::RegexBuilder::new(&regex::escape(query))
        .case_insensitive(true)
        .build()
    else {
        return (results, true);
    };
    let mut bytes = 0;
    let mut limited = false;
    for path in paths {
        if cancelled() {
            break;
        }
        let loaded;
        let source = if let Some(source) = open.get(path) {
            source.as_deref()
        } else {
            loaded = definition::read_source(path);
            loaded.as_deref()
        };
        let Some(source) = source else { continue };
        if source.len() > definition::MAX_SOURCE_BYTES {
            limited = true;
            continue;
        }
        if source.contains('\0') {
            continue;
        }
        // Binary, oversized, and unreadable files do not consume the text budget.
        bytes += source.len();
        if bytes > byte_limit {
            return (results, true);
        }
        let label = Entry::new(path, roots, None).result.label;
        let mut offset = 0;
        let mut number = 0;
        let mut previous_cr = false;
        for line in source.split_inclusive(['\r', '\n']) {
            if previous_cr && line == "\n" {
                offset += 1;
                previous_cr = false;
                continue;
            }
            previous_cr = line.ends_with('\r');
            number += 1;
            if cancelled() {
                return (results, limited);
            }
            for found in pattern.find_iter(line) {
                if cancelled() {
                    return (results, limited);
                }
                if results.len() == TEXT_MATCH_LIMIT {
                    return (results, true);
                }
                let column = line[..found.start()].chars().count() + 1;
                // Center snippets near the match without copying a huge line.
                let start = line[..found.start()]
                    .char_indices()
                    .rev()
                    .nth(35)
                    .map_or(0, |(i, _)| i);
                let snippet: String = line[start..]
                    .trim_end_matches(['\r', '\n'])
                    .chars()
                    .take(100)
                    .map(|ch| if ch.is_control() { ' ' } else { ch })
                    .collect();
                results.push(SearchResult {
                    path: path.clone(),
                    label: format!("{label}:{number}:{column}   ·   {snippet}"),
                    function: None,
                    command: None,
                    text_match: Some((
                        nib_core::Match {
                            start: offset + found.start(),
                            end: offset + found.end(),
                        },
                        found.as_str().to_owned(),
                    )),
                });
            }
            offset += line.len();
        }
    }
    (results, limited)
}

fn scan_functions(
    roots: &[PathBuf],
    mut open: HashMap<PathBuf, Option<String>>,
) -> (Vec<Entry>, bool) {
    let (mut paths, limited) = scan_folders(roots);
    paths.extend(
        open.keys()
            .filter(|path| roots.is_empty() || roots.iter().any(|root| path.starts_with(root)))
            .cloned(),
    );
    paths.sort_unstable();
    paths.dedup();
    let mut entries = Vec::new();
    for path in paths {
        let Some(language) = Language::for_path(&path).filter(|lang| definition::supports(*lang))
        else {
            continue;
        };
        let Some(source) = open
            .remove(&path)
            .unwrap_or_else(|| definition::read_source(&path))
        else {
            continue;
        };
        entries.extend(
            definition::functions(&source, language)
                .into_iter()
                .map(|function| Entry::new(&path, roots, Some(function))),
        );
    }
    entries.sort_by(|a, b| a.name.cmp(&b.name));
    (entries, limited)
}

fn rank(query: &str, entry: &Entry) -> Option<(u8, usize)> {
    if query.is_empty() || entry.name == query {
        return Some((0, 0));
    }
    if entry.name.starts_with(query) {
        return Some((1, entry.name.len()));
    }
    if let Some(index) = entry.name.find(query) {
        return Some((2, index));
    }
    if let Some(index) = entry.searchable.find(query) {
        return Some((3, index));
    }
    if let Some(gaps) = subsequence(query, &entry.name) {
        return Some((4, gaps));
    }
    subsequence(query, &entry.searchable).map(|gaps| (5, gaps))
}

fn subsequence(query: &str, mut rest: &str) -> Option<usize> {
    let mut gaps = 0;
    for ch in query.chars().filter(|ch| !ch.is_whitespace()) {
        let index = rest.find(ch)?;
        gaps += index;
        rest = &rest[index + ch.len_utf8()..];
    }
    Some(gaps)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wait_for_text(picker: &mut QuickOpen) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !picker.poll() {
            assert!(
                std::time::Instant::now() < deadline,
                "search worker timed out"
            );
            std::thread::yield_now();
        }
    }

    #[test]
    fn project_text_search_uses_unsaved_edits_and_skips_generated_and_binary_files(
    ) -> std::io::Result<()> {
        let temp = tempfile::tempdir()?;
        let first = temp.path().join("first");
        let second = first.join("second");
        std::fs::create_dir_all(second.join("target"))?;
        let edited = first.join("edited.txt");
        std::fs::write(&edited, "old text")?;
        std::fs::write(second.join("other.txt"), "a+b\n")?;
        for dir in ["target", "tmp/cache", "log", "vendor/bundle"] {
            std::fs::create_dir_all(second.join(dir))?;
            std::fs::write(second.join(dir).join("generated.txt"), "a+b")?;
        }
        std::fs::write(first.join("binary"), "a+b\0")?;
        std::fs::write(first.join("invalid"), b"a+b\xff")?;
        let source = "đầu\r\né A+B\rlast a+b";
        let open = HashMap::from([(edited.clone(), Some(source.to_owned()))]);
        let mut picker = QuickOpen::text(vec![first, second], move || open, || {});
        picker.query = "a+b".into();
        picker.filter();
        wait_for_text(&mut picker);
        assert!(!picker.limited());
        assert_eq!(picker.results.len(), 3);
        assert!(picker.results[0].label.starts_with("first/edited.txt:2:3"));
        assert!(picker.results[1].label.starts_with("first/edited.txt:3:6"));
        for result in &picker.results[..2] {
            let (found, text) = result.text_match.as_ref().unwrap();
            assert_eq!(&source[found.start..found.end], text);
        }
        assert!(picker.results[2].label.starts_with("second/other.txt:1:1"));
        Ok(())
    }

    #[test]
    fn text_search_cancels_old_queries_preserves_spaces_and_pages_results() {
        let path = PathBuf::from("/open.txt");
        let source = format!("{}\n  café  ", "needle\n".repeat(18));
        let open = HashMap::from([(path, Some(source))]);
        let mut picker = QuickOpen::text(vec![], move || open, || {});
        picker.query = "absent".into();
        picker.filter();
        picker.query = "NEEDLE".into();
        picker.filter();
        wait_for_text(&mut picker);
        assert_eq!(picker.results.len(), 18);
        assert_eq!(picker.visible_results().len(), 8);
        picker.selected = 8;
        assert_eq!(picker.visible_start(), 8);
        assert!(picker.visible_results()[0].label.contains(":9:1"));
        picker.selected = 17;
        assert_eq!(picker.visible_results().len(), 2);
        picker.query = "  CAFÉ  ".into();
        picker.filter();
        wait_for_text(&mut picker);
        assert_eq!(picker.results.len(), 1);
        assert_eq!(picker.selected, 0);
        picker.query.clear();
        picker.filter();
        assert!(picker.results.is_empty());
        assert!(picker.empty_label().starts_with("Type a keyword"));
    }

    #[test]
    fn binary_files_do_not_consume_the_text_scan_budget() {
        let binary = PathBuf::from("/binary.bin");
        let source = PathBuf::from("/source.txt");
        let paths = vec![binary.clone(), source.clone()];
        let open = HashMap::from([
            (binary, Some("\0\0\0\0\0\0".to_owned())),
            (source.clone(), Some("needle".to_owned())),
        ]);
        let (results, limited) = scan_text_within(&[], &paths, &open, "needle", 6, || false);
        assert!(!limited);
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].path, source);
    }

    #[test]
    fn text_scan_bounds_matches_and_honors_cancellation_and_open_exclusions() {
        let path = PathBuf::from("/open.txt");
        let paths = vec![path.clone()];
        let open = HashMap::from([(path.clone(), Some("é\n".repeat(1100)))]);
        let (results, limited) = scan_text(&[], &paths, &open, "É", || false);
        assert!(limited);
        assert_eq!(results.len(), 1000);
        assert!(scan_text(&[], &paths, &open, "é", || true).0.is_empty());
        let open = HashMap::from([(path, None)]);
        assert!(scan_text(&[], &paths, &open, "é", || false).0.is_empty());
    }

    #[test]
    fn command_picker_is_ready_without_a_workspace_worker() {
        let mut picker = QuickOpen::commands([Command::Save, Command::SwitchTheme].into_iter());
        assert!(picker.pending.is_none());
        assert_eq!(picker.results.len(), 2);
        picker.query = "theme".into();
        picker.filter();
        assert_eq!(picker.results.len(), 1);
        assert_eq!(picker.results[0].command, Some(Command::SwitchTheme));
    }

    #[test]
    fn command_results_keep_action_ids_and_switch_back_to_files() {
        let mut picker = QuickOpen::new(vec![], [PathBuf::from("theme.rs")], || {});
        picker.set_commands([Command::Save, Command::SwitchTheme].into_iter());
        picker.query = "> theme".into();
        picker.filter();
        assert_eq!(picker.results.len(), 1);
        assert_eq!(picker.results[0].command, Some(Command::SwitchTheme));
        picker.query = "theme".into();
        picker.filter();
        assert_eq!(picker.results[0].command, None);
        assert_eq!(picker.results[0].path, Path::new("theme.rs"));
    }

    #[test]
    fn quick_open_prioritizes_names_and_matches_subsequences() {
        let mut picker = QuickOpen::new(
            Vec::new(),
            ["/editor/main.rs", "/editor/mod.rs", "/other/render.rs"].map(PathBuf::from),
            || {},
        );
        picker.query = "MOD".into();
        picker.filter();
        assert_eq!(picker.results[0].path, Path::new("/editor/mod.rs"));
        picker.query = "rdrs".into();
        picker.filter();
        assert_eq!(picker.results[0].path, Path::new("/other/render.rs"));
        picker.query = "💡".into();
        picker.filter();
        assert!(picker.results.is_empty());
    }

    #[test]
    fn file_search_includes_all_project_roots_and_deduplicates_nested_roots() -> std::io::Result<()>
    {
        let temp = tempfile::tempdir()?;
        let first = temp.path().join("first");
        let second = first.join("second");
        std::fs::create_dir_all(&second)?;
        std::fs::write(first.join("main.rs"), "")?;
        std::fs::write(second.join("main.rs"), "")?;
        let (ready, wait) = mpsc::channel();
        let mut picker = QuickOpen::new(vec![first, second], [], move || ready.send(()).unwrap());
        wait.recv_timeout(std::time::Duration::from_secs(5))
            .unwrap();
        assert!(picker.poll());
        let labels: Vec<_> = picker
            .results
            .iter()
            .map(|result| result.label.as_str())
            .collect();
        assert_eq!(labels, ["first/main.rs", "second/main.rs"]);
        Ok(())
    }

    #[test]
    fn function_search_uses_open_edits_and_distinguishes_duplicate_names() -> std::io::Result<()> {
        let workspace = tempfile::tempdir()?;
        let root = workspace.path();
        let rust = root.join("editor.rs");
        let python = root.join("renderer.py");
        std::fs::write(&rust, "fn old_name() {}")?;
        std::fs::write(
            &python,
            "class Window:\r\n    def render_frame(self):\r\n        pass",
        )?;
        std::fs::create_dir(root.join("target"))?;
        std::fs::write(root.join("target/generated.rs"), "fn render_frame() {}")?;
        let source = "struct Window;\n// fn render_frame() {}\nfn render_frame() {}";
        let open = HashMap::from([(rust.clone(), Some(source.to_owned()))]);

        let (ready, wait) = mpsc::channel();
        let workspace_tabs = open.clone();
        let mut picker = QuickOpen::functions(
            vec![root.to_path_buf()],
            move || workspace_tabs,
            move || ready.send(()).unwrap(),
        );
        picker.query = "RNDR".into();
        wait.recv_timeout(std::time::Duration::from_secs(5))
            .unwrap();
        assert!(picker.poll());
        assert!(!picker.limited());
        assert_eq!(picker.results.len(), 2);
        assert_eq!(picker.results[0].path, rust);
        let function = picker.results[0].function.as_ref().unwrap();
        assert_eq!(function.offset, source.rfind("render_frame").unwrap());
        assert_eq!(picker.results[0].label, "render_frame   ·   editor.rs:3");
        assert_eq!(picker.results[1].label, "render_frame   ·   renderer.py:2");

        picker.query = "old_name".into();
        picker.filter();
        assert!(picker.results.is_empty());
        let (entries, _) = scan_functions(&[], open);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].result.path, rust);
        Ok(())
    }
}
