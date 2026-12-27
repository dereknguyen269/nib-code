use crate::definition::{self, Function};
use crate::editor::commands::Command;
use crate::syntax::Language;
use crate::workspace::scan_folders;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver};
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc, Mutex,
};

const RESULT_LIMIT: usize = 8;
const RANKED_LIMIT: usize = 256;
const TEXT_MATCH_LIMIT: usize = 1000;
const TEXT_BYTE_LIMIT: usize = 128 * 1024 * 1024;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Files,
    Functions,
    Commands,
    Text,
    Items,
}

#[derive(Clone)]
pub struct SearchResult {
    pub path: PathBuf,
    pub label: String,
    pub function: Option<Function>,
    pub command: Option<Command>,
    pub text_match: Option<(nib_core::Match, String)>,
    pub replacement: Option<ReplacementPreview>,
    pub item: Option<usize>,
}

#[derive(Clone)]
pub struct ReplacementPreview {
    pub text: String,
    pub source: Arc<str>,
}

struct Entry {
    result: SearchResult,
    name: String,
    searchable: String,
}

/// Cache ranking strings, not ignore decisions. Each reopen walks the
/// current ignore-aware path set on a worker before reusing an index.
#[derive(Clone, Default)]
pub struct FileIndex(Arc<Mutex<Option<CachedIndex>>>);

struct CachedIndex {
    roots: Vec<PathBuf>,
    paths: Vec<PathBuf>,
    entries: Arc<Vec<Entry>>,
}

impl FileIndex {
    fn entries(&self, roots: &[PathBuf], mut paths: Vec<PathBuf>) -> Arc<Vec<Entry>> {
        paths.sort_unstable();
        let mut cache = self.0.lock().unwrap();
        if let Some(previous) = cache.as_ref() {
            if previous.roots == roots && previous.paths == paths {
                return previous.entries.clone();
            }
        }
        let mut entries: Vec<_> = paths
            .iter()
            .map(|path| Entry::new(path, roots, None))
            .collect();
        entries.sort_unstable_by(|a, b| a.result.label.cmp(&b.result.label));
        let entries = Arc::new(entries);
        *cache = Some(CachedIndex {
            roots: roots.to_vec(),
            paths,
            entries: entries.clone(),
        });
        entries
    }
}

pub struct QuickOpen {
    pub mode: Mode,
    pub query: String,
    pub(crate) cursor: crate::inline_input::InlineCursor,
    pub(crate) select_all: bool,
    pub selected: usize,
    pub results: Vec<SearchResult>,
    pending: Option<Receiver<(Arc<Vec<Entry>>, bool)>>,
    entries: Arc<Vec<Entry>>,
    commands: Vec<Entry>,
    limited: bool,
    rank_limited: bool,
    tabs: bool,
    text_search: Option<TextSearch>,
    pub regex: bool,
    pub case_sensitive: bool,
    pub replacement_input: Option<String>,
    pub(crate) replace_cursor: crate::inline_input::InlineCursor,
    pub(crate) replace_select_all: bool,
    pub previewing: bool,
    pub search_error: bool,
}

#[derive(Default)]
struct TextOptions {
    regex: bool,
    case_sensitive: bool,
    replacement: Option<String>,
}

struct TextSearch {
    requests: mpsc::Sender<(usize, String, TextOptions)>,
    results: Receiver<(usize, Vec<SearchResult>, bool, bool)>,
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
        let (requests, queries) = mpsc::channel::<(usize, String, TextOptions)>();
        let (sender, results) = mpsc::channel();
        let generation = Arc::new(AtomicUsize::new(0));
        let current = generation.clone();
        std::thread::spawn(move || {
            let open = open();
            let (mut paths, limited) = scan_folders(&roots);
            // Open buffers override disk content for included paths, but
            // must not bypass ignore rules or the scan limit.
            if roots.is_empty() {
                paths.extend(open.keys().cloned());
            }
            paths.sort_unstable();
            paths.dedup();
            while let Ok(mut request) = queries.recv() {
                while let Ok(newer) = queries.try_recv() {
                    request = newer;
                }
                let (id, query, options) = request;
                let cancelled = || current.load(Ordering::Relaxed) != id;
                let pattern = text_pattern(&query, &options);
                let invalid = pattern.is_err();
                let (matches, truncated) = match pattern {
                    Ok(pattern) if !query.is_empty() => scan_text_matches(
                        &roots,
                        &paths,
                        &open,
                        &pattern,
                        options
                            .replacement
                            .as_deref()
                            .map(|r| {
                                if options.regex {
                                    r.to_owned()
                                } else {
                                    r.replace('$', "$$")
                                }
                            })
                            .as_deref(),
                        TEXT_BYTE_LIMIT,
                        cancelled,
                    ),
                    _ => (Vec::new(), false),
                };
                if !cancelled() {
                    if sender
                        .send((id, matches, limited || truncated, invalid))
                        .is_err()
                    {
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

    #[cfg(test)]
    pub fn new(
        roots: Vec<PathBuf>,
        recent: impl IntoIterator<Item = PathBuf>,
        ready: impl FnOnce() + Send + 'static,
    ) -> Self {
        Self::new_with_index(roots, recent, ready, FileIndex::default())
    }

    pub fn new_with_index(
        roots: Vec<PathBuf>,
        recent: impl IntoIterator<Item = PathBuf>,
        ready: impl FnOnce() + Send + 'static,
        index: FileIndex,
    ) -> Self {
        let pending = (!roots.is_empty()).then(|| {
            let (sender, receiver) = mpsc::channel();
            std::thread::spawn(move || {
                let (paths, limited) = scan_folders(&roots);
                let entries = index.entries(&roots, paths);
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
            let (entries, limited) = scan_functions(&roots, open());
            if sender.send((Arc::new(entries), limited)).is_ok() {
                ready();
            }
        });
        Self::with_entries(Mode::Functions, Vec::new(), Some(receiver))
    }

    fn with_entries(
        mode: Mode,
        entries: Vec<Entry>,
        pending: Option<Receiver<(Arc<Vec<Entry>>, bool)>>,
    ) -> Self {
        let mut picker = Self {
            mode,
            query: String::new(),
            cursor: Default::default(),
            select_all: false,
            selected: 0,
            results: Vec::new(),
            pending,
            entries: Arc::new(entries),
            commands: Vec::new(),
            limited: false,
            rank_limited: false,
            tabs: false,
            text_search: None,
            regex: false,
            case_sensitive: false,
            replacement_input: None,
            replace_cursor: Default::default(),
            replace_select_all: false,
            previewing: false,
            search_error: false,
        };
        picker.filter();
        picker
    }

    pub fn items(labels: impl IntoIterator<Item = String>) -> Self {
        Self::with_entries(
            Mode::Items,
            labels
                .into_iter()
                .enumerate()
                .map(|(index, label)| Entry {
                    name: label.to_lowercase(),
                    searchable: String::new(),
                    result: SearchResult {
                        path: PathBuf::new(),
                        label,
                        function: None,
                        command: None,
                        text_match: None,
                        replacement: None,
                        item: Some(index),
                    },
                })
                .collect(),
            None,
        )
    }

    pub fn tabs(labels: impl IntoIterator<Item = String>) -> Self {
        let mut picker = Self::items(labels);
        picker.tabs = true;
        picker
    }

    pub fn is_tabs(&self) -> bool {
        self.tabs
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
                        replacement: None,
                        item: None,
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
            while let Ok((id, results, limited, invalid)) = search.results.try_recv() {
                if id == search.generation.load(Ordering::Relaxed) {
                    self.results = results;
                    self.limited = limited;
                    self.search_error = invalid;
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
            return if self.search_error {
                "Invalid project search expression"
            } else if self.query.is_empty() {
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
                Mode::Text | Mode::Items => unreachable!(),
            }
        } else {
            match (self.mode, self.query.trim().is_empty()) {
                (Mode::Files, true) => "No files. Open a folder to search its files.",
                (Mode::Files, false) => "No matching files",
                (Mode::Functions, true) => "No functions found. Open a source file or folder.",
                (Mode::Functions, false) => "No matching functions",
                (Mode::Commands, _) => "No matching commands",
                (Mode::Text, _) => unreachable!(),
                (Mode::Items, _) => "No matching results",
            }
        }
    }

    pub fn insert_text(&mut self, text: &str) {
        if self.mode == Mode::Text && self.previewing {
            return;
        }
        if let Some(input) = &mut self.replacement_input {
            let value: String = text
                .chars()
                .take_while(|ch| !ch.is_control())
                .take(256)
                .collect();
            let selected = self
                .replace_cursor
                .selection(input, self.replace_select_all)
                .len();
            if input.len().saturating_sub(selected) + value.len() <= 1024 {
                self.replace_cursor
                    .insert(input, &mut self.replace_select_all, &value);
            }
        } else {
            let value: String = text.chars().take_while(|ch| !ch.is_control()).collect();
            if !value.is_empty() {
                self.cursor
                    .insert(&mut self.query, &mut self.select_all, &value);
                self.filter();
            }
        }
    }

    pub fn search_pending(&self) -> bool {
        self.text_search
            .as_ref()
            .is_some_and(|search| search.searching)
    }

    pub fn limited(&self) -> bool {
        self.limited || self.rank_limited
    }

    pub fn page(&mut self, forward: bool) {
        self.selected = if forward {
            (self.selected + RESULT_LIMIT).min(self.results.len().saturating_sub(1))
        } else {
            self.selected.saturating_sub(RESULT_LIMIT)
        };
    }

    pub fn filter(&mut self) {
        if let Some(search) = &mut self.text_search {
            let id = search.generation.fetch_add(1, Ordering::Relaxed) + 1;
            self.results.clear();
            self.selected = 0;
            self.limited = false;
            search.searching = !self.query.is_empty();
            self.search_error = false;
            let options = TextOptions {
                regex: self.regex,
                case_sensitive: self.case_sensitive,
                replacement: self.replacement_input.clone().filter(|_| self.previewing),
            };
            let _ = search.requests.send((id, self.query.clone(), options));
            return;
        }
        let (entries, query) = if self.searching_commands() {
            (
                self.commands.as_slice(),
                self.query.strip_prefix('>').unwrap_or(&self.query),
            )
        } else {
            (self.entries.as_slice(), self.query.as_str())
        };
        let query = query.trim().to_lowercase();
        let mut best = Vec::new();
        self.rank_limited = false;
        let mut matches = 0;
        for (index, entry) in entries.iter().enumerate() {
            let Some(rank) = rank(&query, entry) else {
                continue;
            };
            matches += 1;
            let key = (rank, index);
            let position = best.partition_point(|&current| current <= key);
            let limit = if self.mode == Mode::Items {
                1000
            } else {
                RANKED_LIMIT
            };
            if position < limit {
                best.insert(position, key);
                best.truncate(limit);
            }
        }
        self.rank_limited = matches > best.len();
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
                replacement: None,
                item: None,
            },
            name,
        }
    }
}

// All disk reads and whole-document scans run on the search worker. Budgets
// bound work even for generated trees, long lines, and very frequent matches.
#[cfg(test)]
fn scan_text(
    roots: &[PathBuf],
    paths: &[PathBuf],
    open: &HashMap<PathBuf, Option<String>>,
    query: &str,
    cancelled: impl Fn() -> bool,
) -> (Vec<SearchResult>, bool) {
    scan_text_within(roots, paths, open, query, TEXT_BYTE_LIMIT, cancelled)
}

#[cfg(test)]
fn scan_text_within(
    roots: &[PathBuf],
    paths: &[PathBuf],
    open: &HashMap<PathBuf, Option<String>>,
    query: &str,
    byte_limit: usize,
    cancelled: impl Fn() -> bool,
) -> (Vec<SearchResult>, bool) {
    if query.is_empty() {
        return (Vec::new(), false);
    }
    let pattern = text_pattern(query, &TextOptions::default()).unwrap();
    scan_text_matches(roots, paths, open, &pattern, None, byte_limit, cancelled)
}

fn preview_text(text: &str) -> String {
    const MAX_CHARS: usize = 28;
    if let Some((end, _)) = text.char_indices().nth(MAX_CHARS) {
        format!("{:?}…", &text[..end])
    } else {
        format!("{text:?}")
    }
}

fn text_pattern(query: &str, options: &TextOptions) -> Result<regex::Regex, regex::Error> {
    let expression = if options.regex {
        query.to_owned()
    } else {
        regex::escape(query)
    };
    regex::RegexBuilder::new(&expression)
        .case_insensitive(!options.case_sensitive)
        .build()
}

fn scan_text_matches(
    roots: &[PathBuf],
    paths: &[PathBuf],
    open: &HashMap<PathBuf, Option<String>>,
    pattern: &regex::Regex,
    replacement: Option<&str>,
    byte_limit: usize,
    cancelled: impl Fn() -> bool,
) -> (Vec<SearchResult>, bool) {
    let mut results = Vec::new();
    let mut replacement_bytes = 0;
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
        let mut preview_source = None;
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
            let line_content = line.trim_end_matches(['\r', '\n']);
            for captures in pattern.captures_iter(line_content) {
                let found = captures.get(0).unwrap();
                if cancelled() {
                    return (results, limited);
                }
                if results.len() == TEXT_MATCH_LIMIT {
                    return (results, true);
                }
                if replacement.is_some_and(|replacement| {
                    line_content.len().max(1).saturating_mul(replacement.len())
                        > TEXT_BYTE_LIMIT / 4
                }) {
                    return (results, true);
                }
                let expanded = replacement.map(|replacement| {
                    let mut expanded = String::new();
                    captures.expand(replacement, &mut expanded);
                    expanded
                });
                replacement_bytes += expanded.as_ref().map_or(0, String::len);
                if replacement_bytes > 16 * 1024 * 1024 {
                    return (results, true);
                }
                let column = line[..found.start()].chars().count() + 1;
                let (result_label, replacement) = if let Some(text) = expanded {
                    let before = preview_text(found.as_str());
                    let after = preview_text(&text);
                    let label = format!("{before} → {after}   ·   {label}:{number}:{column}");
                    let source =
                        Arc::clone(preview_source.get_or_insert_with(|| Arc::from(source)));
                    (label, Some(ReplacementPreview { text, source }))
                } else {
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
                    (format!("{label}:{number}:{column}   ·   {snippet}"), None)
                };
                results.push(SearchResult {
                    path: path.clone(),
                    label: result_label,
                    function: None,
                    command: None,
                    text_match: Some((
                        nib_core::Match {
                            start: offset + found.start(),
                            end: offset + found.end(),
                        },
                        found.as_str().to_owned(),
                    )),
                    replacement,
                    item: None,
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
    if roots.is_empty() {
        paths.extend(open.keys().cloned());
    }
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
    fn ranked_results_page_beyond_the_first_eight_and_report_cap() {
        let items = (0..300)
            .map(|i| Entry::new(Path::new(&format!("file-{i:03}.rs")), &[], None))
            .collect();
        let mut picker = QuickOpen::with_entries(Mode::Files, items, None);
        assert_eq!(picker.results.len(), RANKED_LIMIT);
        assert!(picker.limited());
        assert_eq!(picker.visible_results().len(), RESULT_LIMIT);
        picker.page(true);
        assert_eq!(picker.selected, 8);
        assert_eq!(picker.visible_start(), 8);
        picker.query = "file-299".into();
        picker.filter();
        assert_eq!(picker.results.len(), 1);
        assert!(!picker.limited());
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
    fn ignored_open_buffers_do_not_bypass_workspace_search_rules() -> std::io::Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path().to_path_buf();
        let ignored = root.join("private.txt");
        let included = root.join("source.txt");
        std::fs::write(root.join(".nibignore"), "private.txt\n")?;
        std::fs::write(&ignored, "needle")?;
        std::fs::write(&included, "on disk")?;
        let open = HashMap::from([
            (ignored, Some("needle unsaved".into())),
            (included.clone(), Some("needle unsaved".into())),
        ]);
        let mut picker = QuickOpen::text(vec![root], move || open, || {});
        picker.query = "needle".into();
        picker.filter();
        wait_for_text(&mut picker);
        assert_eq!(picker.results.len(), 1);
        assert_eq!(picker.results[0].path, included);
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
    fn project_regex_preview_expands_groups_and_respects_case() {
        let path = PathBuf::from("/project/one.txt");
        let open = HashMap::from([(path.clone(), Some("Key=one\r\nkey=two".into()))]);
        let options = TextOptions {
            regex: true,
            case_sensitive: true,
            replacement: None,
        };
        let pattern = text_pattern(r"key=(\w+)", &options).unwrap();
        let (results, limited) =
            scan_text_matches(&[], &[path], &open, &pattern, Some("value=$1"), 100, || {
                false
            });
        assert!(!limited);
        assert_eq!(results.len(), 1);
        assert_eq!(
            results[0].text_match.as_ref().unwrap().0,
            nib_core::Match { start: 9, end: 16 }
        );
        let preview = results[0].replacement.as_ref().unwrap();
        assert_eq!(preview.text, "value=two");
        assert_eq!(&*preview.source, "Key=one\r\nkey=two");
        assert!(results[0].label.starts_with("\"key=two\" → \"value=two\""));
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
    fn file_index_reuses_only_exact_fresh_path_set() {
        let root = PathBuf::from("/project");
        let index = FileIndex::default();
        let first = index.entries(
            std::slice::from_ref(&root),
            vec![root.join("a.rs"), root.join("b.rs")],
        );
        let second = index.entries(
            std::slice::from_ref(&root),
            vec![root.join("b.rs"), root.join("a.rs")],
        );
        assert!(Arc::ptr_eq(&first, &second));
        let third = index.entries(std::slice::from_ref(&root), vec![root.join("b.rs")]);
        assert!(!Arc::ptr_eq(&second, &third));
        assert_eq!(third.len(), 1);
        assert_eq!(third[0].result.path, root.join("b.rs"));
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
