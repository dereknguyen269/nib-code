//! Find/replace overlay state.
//!
//! Matching itself lives in `nib-core::search`; this type owns the find bar's
//! inputs, the incremental scan (bounded per frame so typing on a 100 MB file
//! never stalls), navigation between matches, and replace-one/replace-all.

use nib_core::search::preserve_case;
use nib_core::{Buffer, Match, Matcher, SearchOptions};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    mpsc, Arc,
};
use std::time::{Duration, Instant};

const LONG_SCAN_BYTES: usize = 256 * 1024;

struct LongScanResult {
    total: usize,
    before: Vec<Match>,
    matches: Vec<Match>,
    truncated: bool,
}
struct LongScan {
    generation: u64,
    cancelled: Arc<AtomicBool>,
    receiver: mpsc::Receiver<LongScanResult>,
}
impl Drop for LongScan {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }
}

/// Matches kept for navigation/highlighting. Counting continues past this;
/// replace-all is disabled when the cap is hit (see `truncated`).
pub const MATCH_CAP: usize = 100_000;

/// Replace-all asks for a second keypress above this many matches.
pub const REPLACE_ALL_CONFIRM: usize = 10_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Field {
    Query,
    Replace,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FindAction {
    Next,
    Previous,
    ReplaceAll,
}

pub struct FindState {
    pub query: String,
    pub replacement: String,
    pub opts: SearchOptions,
    pub preserve_case: bool,
    pub replace_mode: bool,
    pub focus: Field,
    pub(crate) select_all: bool,
    pub(crate) cursor: crate::inline_input::InlineCursor,
    /// Matches in scan order: from the caret to the end, then wrapped
    /// back to the start. Index 0 is therefore the first match at/after the
    /// caret, which is what Enter/⌘G navigates to first.
    pub matches: Vec<Match>,
    pub total: usize,
    pub truncated: bool,
    /// Storage cap for `matches` (defaults to `MATCH_CAP`; lowered by tests).
    pub cap: usize,
    pub error: Option<String>,
    /// True when the pending replace-all needs one more confirmation.
    pub confirm_pending: bool,
    pub current: usize,
    /// True once Enter/⌘G moved from the initial highlight; the first
    /// advance should land on the highlighted match itself.
    pub has_navigated: bool,
    matcher: Option<Matcher>,
    start_line: usize,
    start_offset: usize,
    before_caret: Vec<Match>,
    /// Index separating the two ascending runs in caret-relative scan order.
    wrap_at: Option<usize>,
    generation: u64,
    long_scan: Option<LongScan>,
    line: usize,
    pass: u8,
    pub done: bool,
    pending: Option<FindAction>,
}

impl FindState {
    pub fn new() -> Self {
        Self {
            query: String::new(),
            replacement: String::new(),
            opts: SearchOptions::default(),
            preserve_case: false,
            replace_mode: false,
            focus: Field::Query,
            select_all: false,
            cursor: Default::default(),
            matches: Vec::new(),
            total: 0,
            truncated: false,
            cap: MATCH_CAP,
            error: None,
            confirm_pending: false,
            current: 0,
            has_navigated: false,
            matcher: None,
            start_line: 0,
            start_offset: 0,
            before_caret: Vec::new(),
            wrap_at: None,
            generation: 0,
            long_scan: None,
            line: 0,
            pass: 0,
            done: true,
            pending: None,
        }
    }

    /// (Re)compile and rescan from `caret`, wrapping around the document.
    pub fn restart(&mut self, buffer: &Buffer, caret: usize) {
        self.matches.clear();
        self.total = 0;
        self.truncated = false;
        self.current = 0;
        self.has_navigated = false;
        self.confirm_pending = false;
        self.pending = None;
        self.error = None;
        self.done = false;
        self.pass = 0;
        self.start_line = buffer.line_of_offset(caret);
        self.start_offset = caret.min(buffer.len_bytes());
        self.before_caret.clear();
        self.wrap_at = None;
        self.generation = self.generation.wrapping_add(1);
        if let Some(scan) = &self.long_scan {
            scan.cancelled.store(true, Ordering::Relaxed);
        }
        self.line = self.start_line;
        self.matcher = None;
        if self.query.is_empty() {
            self.done = true;
            return;
        }
        match Matcher::new(&self.query, self.opts) {
            Ok(m) => self.matcher = Some(m),
            Err(e) => {
                self.error = Some(e);
                self.done = true;
            }
        }
    }

    /// Scan for at most `budget`, returning whether anything was found.
    pub fn step(&mut self, buffer: &Buffer, budget: Duration) -> bool {
        let Some(matcher) = self.matcher.as_ref() else {
            return false;
        };
        if self.done {
            return false;
        }
        let started = Instant::now();
        let lines = buffer.len_lines();
        let mut found = 0usize;
        if let Some(scan) = self.long_scan.as_ref() {
            let same_generation = scan.generation == self.generation;
            match scan.receiver.try_recv() {
                Ok(result) => {
                    self.long_scan = None;
                    if same_generation {
                        found += result.total;
                        self.total += result.total;
                        self.truncated |= result.truncated;
                        self.before_caret.extend(result.before);
                        self.matches.extend(result.matches);
                        self.line += 1;
                    }
                }
                Err(mpsc::TryRecvError::Empty) => return false,
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.long_scan = None;
                    if same_generation {
                        self.error = Some("Background line search stopped".into());
                        self.truncated = true;
                        self.done = true;
                        return false;
                    }
                }
            }
        }
        while !self.done && started.elapsed() < budget {
            let pass_end = if self.pass == 0 {
                lines
            } else {
                self.start_line
            };
            if self.line >= pass_end {
                if self.pass == 0 && self.start_line > 0 {
                    self.wrap_at = Some(self.matches.len());
                    self.pass = 1;
                    self.line = 0;
                    continue;
                }
                let remaining = self.cap.saturating_sub(self.matches.len());
                self.truncated |= self.before_caret.len() > remaining;
                self.wrap_at.get_or_insert(self.matches.len());
                self.matches
                    .extend(self.before_caret.drain(..).take(remaining));
                self.done = true;
                break;
            }
            let is_initial_line = self.pass == 0 && self.line == self.start_line;
            if let Some((start, end)) = buffer.line_content_range(self.line) {
                if end - start > LONG_SCAN_BYTES {
                    let rope = buffer.rope().clone();
                    let matcher = matcher.clone();
                    let before_cap = self.cap.saturating_sub(self.before_caret.len());
                    let cap = self.cap.saturating_sub(self.matches.len());
                    let caret = is_initial_line.then_some(self.start_offset);
                    let cancelled = Arc::new(AtomicBool::new(false));
                    let cancel = cancelled.clone();
                    let (send, receiver) = mpsc::channel();
                    std::thread::spawn(move || {
                        let text = rope.byte_slice(start..end).to_string();
                        let mut result = LongScanResult {
                            total: 0,
                            before: Vec::new(),
                            matches: Vec::new(),
                            truncated: false,
                        };
                        matcher.for_each_in_while(&text, start, |m| {
                            if cancel.load(Ordering::Relaxed) {
                                return false;
                            }
                            result.total += 1;
                            let (target, cap) = if caret.is_some_and(|caret| m.start < caret) {
                                (&mut result.before, before_cap)
                            } else {
                                (&mut result.matches, cap)
                            };
                            if target.len() < cap {
                                target.push(m);
                            } else {
                                result.truncated = true;
                            }
                            true
                        });
                        let _ = send.send(result);
                    });
                    self.long_scan = Some(LongScan {
                        generation: self.generation,
                        cancelled,
                        receiver,
                    });
                    break;
                }
            }
            let mut n = 0;
            buffer.for_each_match_in_line(matcher, self.line, |m| {
                n += 1;
                let target = if is_initial_line && m.start < self.start_offset {
                    &mut self.before_caret
                } else {
                    &mut self.matches
                };
                if target.len() < self.cap {
                    target.push(m);
                } else {
                    self.truncated = true;
                }
            });
            self.total += n;
            found += n;
            self.line += 1;
        }
        found > 0
    }

    /// Binary-search both sorted runs without changing navigation order.
    pub(crate) fn visible_matches(&self, start: usize, end: usize) -> impl Iterator<Item = &Match> {
        let split = self.wrap_at.unwrap_or(self.matches.len());
        let (first, second) = self.matches.split_at(split);
        [first, second].into_iter().flat_map(move |run| {
            let lo = run.partition_point(|m| m.end <= start);
            let hi = run.partition_point(|m| m.start < end).max(lo);
            run[lo..hi].iter()
        })
    }

    /// Drive the scanner until completion or until the caller's budget expires.
    /// Interactive callers use `step` across frames.
    pub fn finish(&mut self, buffer: &Buffer, budget: Duration) -> bool {
        let started = Instant::now();
        while !self.done && started.elapsed() < budget {
            let _ = self.step(buffer, Duration::from_millis(4));
            if self.long_scan.is_some() {
                std::thread::sleep(Duration::from_millis(1));
            }
        }
        self.done
    }

    pub(crate) fn request(&mut self, action: FindAction) {
        self.pending = Some(action);
    }

    pub(crate) fn cancel_request(&mut self) {
        self.pending = None;
        self.confirm_pending = false;
    }

    pub(crate) fn take_ready_action(&mut self) -> Option<FindAction> {
        let ready = self.done
            || match self.pending? {
                FindAction::Next => {
                    let next = self.current + usize::from(self.has_navigated);
                    next < self.matches.len() || self.truncated
                }
                FindAction::Previous => self.current > 0 || self.truncated,
                FindAction::ReplaceAll => self.truncated,
            };
        if ready {
            self.pending.take()
        } else {
            None
        }
    }

    pub(crate) fn pending_hint(&self) -> Option<&'static str> {
        self.pending.map(|action| match action {
            FindAction::Next | FindAction::Previous => "Looking for a match…  Esc Cancel",
            FindAction::ReplaceAll => "Scanning before replacement…  Esc Cancel",
        })
    }

    /// Line the scanner last visited (for the perf log).
    pub fn scanned_line(&self) -> usize {
        self.line
    }

    pub fn current(&self) -> Option<Match> {
        if self.matches.is_empty() {
            return None;
        }
        let i = self.current.min(self.matches.len() - 1);
        self.matches.get(i).copied()
    }

    pub fn next(&mut self) {
        if !self.matches.is_empty() {
            if self.has_navigated {
                self.current = (self.current + 1) % self.matches.len();
            }
            self.has_navigated = true;
        }
    }

    pub fn prev(&mut self) {
        if !self.matches.is_empty() {
            let n = self.matches.len();
            self.current = (self.current + n - 1) % n;
            self.has_navigated = true;
        }
    }

    /// Counter shown in the bar: current/total, plus `…` while scanning or
    /// `+` when the storage cap hides further matches.
    pub fn label(&self) -> String {
        if self.matches.is_empty() {
            return if self.done {
                "0/0".to_string()
            } else {
                "0/…".to_string()
            };
        }
        let idx = (self.current.min(self.matches.len() - 1) + 1).min(self.total);
        let suffix = if !self.done {
            "…"
        } else if self.truncated {
            "+"
        } else {
            ""
        };
        format!("{idx}/{}{suffix}", self.total)
    }

    /// Replace the current match; returns the number replaced.
    pub fn replace_one(&mut self, buffer: &mut Buffer) -> Result<usize, String> {
        let m = self.current().ok_or("no match")?;
        let matched = buffer.slice(m.start, m.end);
        let new = self.expand(&matched);
        let n = buffer.replace_matches(vec![(m.start, m.end, new)]);
        let caret = buffer
            .selections()
            .first()
            .map(|s| s.head)
            .unwrap_or(m.start);
        self.restart(buffer, caret);
        Ok(n)
    }

    /// Replace every stored match as one undo group.
    pub fn replace_all(&mut self, buffer: &mut Buffer) -> Result<usize, String> {
        if !self.done {
            return Err("search still running".to_string());
        }
        if self.truncated {
            return Err(format!(
                "too many matches (>{}); refine the query",
                self.cap
            ));
        }
        if self.matches.is_empty() {
            return Err("no matches".to_string());
        }
        let mut edits = Vec::with_capacity(self.matches.len());
        for m in &self.matches {
            let matched = buffer.slice(m.start, m.end);
            edits.push((m.start, m.end, self.expand(&matched)));
        }
        let n = buffer.replace_matches(edits);
        let caret = buffer.selections().first().map(|s| s.head).unwrap_or(0);
        self.restart(buffer, caret);
        Ok(n)
    }

    fn expand(&self, matched: &str) -> String {
        match (&self.matcher, self.opts.regex) {
            (Some(m), true) => m.expand_replacement(matched, &self.replacement),
            (_, false) if self.preserve_case => preserve_case(&self.replacement, matched),
            _ => self.replacement.clone(),
        }
    }

    /// Change one option and rescan around `caret`.
    pub fn rescan_with(&mut self, buffer: &Buffer, caret: usize, f: impl FnOnce(&mut Self)) {
        f(self);
        self.restart(buffer, caret);
    }

    pub(crate) fn field_mut(&mut self) -> &mut String {
        match self.focus {
            Field::Query => &mut self.query,
            Field::Replace => &mut self.replacement,
        }
    }

    pub(crate) fn edit_key(&mut self, key: &winit::keyboard::Key, extend: bool) -> Option<bool> {
        let text = match self.focus {
            Field::Query => &mut self.query,
            Field::Replace => &mut self.replacement,
        };
        self.cursor.key(text, &mut self.select_all, key, extend)
    }

    pub(crate) fn insert(&mut self, value: &str) {
        let text = match self.focus {
            Field::Query => &mut self.query,
            Field::Replace => &mut self.replacement,
        };
        self.cursor.insert(text, &mut self.select_all, value);
    }

    pub fn toggle_focus(&mut self) {
        self.cursor.reset();
        if self.replace_mode {
            self.select_all = true;
            self.focus = match self.focus {
                Field::Query => Field::Replace,
                Field::Replace => Field::Query,
            };
        }
    }

    /// Keyboard hints shown in the status bar.
    pub fn hint(&self) -> &'static str {
        if self.replace_mode {
            "Enter Next  ·  Tab Switch field  ·  Esc Close"
        } else {
            "Enter Next  ·  Shift+Enter Previous  ·  Esc Close"
        }
    }
}

impl Default for FindState {
    fn default() -> Self {
        Self::new()
    }
}

/// Parse a `line` or `line:col` prompt (1-based) into a byte offset.
pub fn parse_goto(input: &str, buffer: &Buffer) -> Result<usize, String> {
    let (line_part, col_part) = match input.split_once(':') {
        Some((a, b)) => (a, Some(b)),
        None => (input, None),
    };
    let line: usize = line_part
        .trim()
        .parse()
        .map_err(|_| format!("bad line: {}", line_part.trim()))?;
    if line == 0 {
        return Err("lines are 1-based".to_string());
    }
    let line = line - 1;
    let col = match col_part {
        Some(c) if !c.trim().is_empty() => c
            .trim()
            .parse::<usize>()
            .map_err(|_| format!("bad column: {}", c.trim()))?,
        _ => 1,
    };
    if col == 0 {
        return Err("columns are 1-based".to_string());
    }
    if line >= buffer.len_lines() {
        return Ok(buffer.line_content_range(buffer.len_lines() - 1).unwrap().1);
    }
    Ok(buffer.text_column_to_offset(line, col - 1))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn goto_uses_unicode_columns_without_splitting_graphemes() {
        let buffer = Buffer::from_text("éViệt👩‍💻\r\nngày");
        let (line, col) = buffer.offset_to_text_column("éViệt".len());
        assert_eq!((line, col), (0, 5));
        assert_eq!(parse_goto("1:6", &buffer).unwrap(), "éViệt".len());
        assert_eq!(parse_goto("1:7", &buffer).unwrap(), "éViệt".len());
        assert_eq!(parse_goto("2:3", &buffer).unwrap(), "éViệt👩‍💻\r\nng".len());
        assert_eq!(
            parse_goto("2:18446744073709551615", &buffer).unwrap(),
            buffer.len_bytes()
        );
    }

    #[test]
    fn long_line_search_runs_off_thread_and_caps_retained_matches() {
        let b = Buffer::from_text(&"x".repeat(1_000_000));
        let mut f = FindState::new();
        f.cap = 10;
        f.query = "x".into();
        f.restart(&b, 0);
        f.step(&b, Duration::from_millis(3));
        assert!(f.long_scan.is_some());
        assert!(!f.done);
        assert!(f.finish(&b, Duration::from_secs(5)));
        assert_eq!(f.total, 1_000_000);
        assert_eq!(f.matches.len(), 10);
        assert!(f.truncated);
    }

    #[test]
    fn visible_matches_searches_both_runs_in_caret_order() {
        let b = Buffer::from_text("a a\na a\na a");
        let mut f = FindState::new();
        f.query = "a".into();
        f.restart(&b, 6);
        assert!(f.finish(&b, Duration::from_secs(1)));
        let expected: Vec<_> = f
            .matches
            .iter()
            .filter(|m| (2..8).contains(&m.start))
            .collect();
        assert_eq!(f.visible_matches(2, 8).collect::<Vec<_>>(), expected);
        assert_eq!(f.visible_matches(0, b.len_bytes()).count(), 6);
    }

    #[test]
    fn navigation_waits_for_a_match_without_wrapping_while_scanning() {
        let mut find = FindState::new();
        find.done = false;
        find.request(FindAction::Next);
        assert_eq!(find.take_ready_action(), None);

        find.matches.push(Match { start: 5, end: 6 });
        assert_eq!(find.take_ready_action(), Some(FindAction::Next));
        find.next();
        find.request(FindAction::Next);
        assert_eq!(find.take_ready_action(), None);

        find.matches.push(Match { start: 20, end: 21 });
        assert_eq!(find.take_ready_action(), Some(FindAction::Next));
        find.next();
        assert_eq!(find.current().unwrap().start, 20);
    }

    #[test]
    fn reverse_wrap_and_bulk_replace_wait_for_completion_or_cancel() {
        let mut find = FindState::new();
        find.done = false;
        find.request(FindAction::Previous);
        assert_eq!(find.take_ready_action(), None);
        find.done = true;
        assert_eq!(find.take_ready_action(), Some(FindAction::Previous));

        find.done = false;
        find.request(FindAction::ReplaceAll);
        assert_eq!(find.take_ready_action(), None);
        find.cancel_request();
        find.done = true;
        assert_eq!(find.take_ready_action(), None);

        find.done = false;
        find.request(FindAction::ReplaceAll);
        find.query = "changed".into();
        find.restart(&Buffer::new(), 0);
        assert!(find.pending_hint().is_none());
    }

    #[test]
    fn scan_wraps_from_caret_and_navigates() {
        let b = Buffer::from_text("foo a\nfoo b\nfoo c\n");
        let mut f = FindState::new();
        f.query = "foo".to_string();
        // Caret on line 1: scan order is line 1, 2, then wrap to 0.
        f.restart(&b, 6);
        assert!(!f.done);
        f.finish(&b, Duration::from_secs(2));
        assert!(f.done);
        assert_eq!(f.total, 3);
        assert_eq!(f.current().unwrap().start, 6); // line 1
        f.next(); // first advance lands on the highlighted match
        assert_eq!(f.current().unwrap().start, 6);
        f.next();
        assert_eq!(f.current().unwrap().start, 12); // line 2
        f.next();
        assert_eq!(f.current().unwrap().start, 0); // wrapped
        f.prev();
        assert_eq!(f.current().unwrap().start, 12);
        assert_eq!(f.label(), "2/3");
    }

    #[test]
    fn navigation_wraps_at_the_caret_column() {
        let buffer = Buffer::from_text("hit hit hit\nhit");
        let mut find = FindState::new();
        find.query = "hit".into();
        find.restart(&buffer, 5);
        assert!(find.finish(&buffer, Duration::from_secs(2)));
        let offsets: Vec<_> = find.matches.iter().map(|m| m.start).collect();
        assert_eq!(offsets, [8, 12, 0, 4]);
        find.prev();
        assert_eq!(find.current().unwrap().start, 4);
    }

    #[test]
    fn replace_one_and_all_are_undoable() {
        let mut b = Buffer::from_text("FOO foo\nfoo\n");
        let mut f = FindState::new();
        f.query = "foo".to_string();
        f.replacement = "bar".to_string();
        f.opts.case_sensitive = false;
        f.preserve_case = true;
        f.restart(&b, 0);
        f.finish(&b, Duration::from_secs(2));
        assert_eq!(f.total, 3);

        assert_eq!(f.replace_one(&mut b).unwrap(), 1);
        assert_eq!(b.text(), "BAR foo\nfoo\n");

        f.finish(&b, Duration::from_secs(2));
        assert_eq!(f.replace_all(&mut b).unwrap(), 2);
        assert_eq!(b.text(), "BAR bar\nbar\n");
        assert!(b.undo());
        assert_eq!(b.text(), "BAR foo\nfoo\n");
    }

    #[test]
    fn regex_replacement_expands_captures() {
        let mut b = Buffer::from_text("user@host\nother@place\n");
        let mut f = FindState::new();
        f.query = r"(\w+)@(\w+)".to_string();
        f.replacement = "$2/$1".to_string();
        f.opts.regex = true;
        f.restart(&b, 0);
        f.finish(&b, Duration::from_secs(2));
        assert_eq!(f.replace_all(&mut b).unwrap(), 2);
        assert_eq!(b.text(), "host/user\nplace/other\n");
    }

    #[test]
    fn goto_parsing_and_clamping() {
        let b = Buffer::from_text("one\nbb\nccc");
        assert_eq!(parse_goto("2", &b).unwrap(), 4); // line 2, col 1
        assert_eq!(parse_goto("2:2", &b).unwrap(), 5);
        assert_eq!(parse_goto("99", &b).unwrap(), 10); // clamped to last line's end
        assert_eq!(parse_goto("1:99", &b).unwrap(), 3); // clamped to line end
        assert!(parse_goto("", &b).is_err());
        assert!(parse_goto("0", &b).is_err());
        assert!(parse_goto("x", &b).is_err());
        assert!(parse_goto("2:0", &b).is_err());
    }

    #[test]
    fn truncated_counting_keeps_total_but_limits_storage() {
        let mut src = String::new();
        for _ in 0..50 {
            src.push_str("xx\n");
        }
        let mut b = Buffer::from_text(&src);
        let mut f = FindState::new();
        f.cap = 10; // test-sized storage cap
        f.query = "xx".to_string();
        f.replacement = "y".to_string();
        f.restart(&b, 0);
        f.finish(&b, Duration::from_secs(2));
        assert_eq!(f.total, 50); // counting is not capped
        assert!(f.truncated);
        assert_eq!(f.matches.len(), 10);
        assert_eq!(f.label(), "1/50+");
        assert!(f.replace_all(&mut b).is_err());
        // Synchronous count still matches the streaming total.
        let m = Matcher::new("xx", SearchOptions::default()).unwrap();
        assert_eq!(b.count_matches(&m), 50);
    }
}
