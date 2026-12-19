//! The text buffer: a `ropey` rope plus an incrementally maintained line
//! index, grapheme-aware selections, and a branching undo tree.
//!
//! All public offsets are **byte offsets**, always on UTF-8 char boundaries
//! (cursor movement additionally snaps to grapheme boundaries). Line
//! terminators may be LF, CRLF, or CR; the buffer preserves the bytes it was
//! loaded with, so an unedited CRLF file round-trips byte-identically.
//! Inserted text is taken as-is — callers that insert newlines into a CRLF
//! file should use `new_line_terminator()` (the UI layer does).

use crate::search::{is_word_char, Match, Matcher};
use crate::selection::{normalize, Selection};
use crate::undo::{EditGroup, Replacement, UndoTree};
use memchr::memchr2_iter;
use ropey::Rope;
use std::collections::HashSet;
use std::io::{self, Read, Write};
use std::path::Path;
use unicode_segmentation::UnicodeSegmentation;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LineEnding {
    Lf,
    Crlf,
}

impl LineEnding {
    pub fn as_str(&self) -> &'static str {
        match self {
            LineEnding::Lf => "\n",
            LineEnding::Crlf => "\r\n",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CaseTransform {
    Upper,
    Lower,
    Title,
}

fn transform_case_text(text: &str, mode: CaseTransform) -> String {
    match mode {
        CaseTransform::Upper => text.to_uppercase(),
        CaseTransform::Lower => text.to_lowercase(),
        CaseTransform::Title => {
            let mut out = String::with_capacity(text.len());
            let mut prev_word = false;
            for c in text.chars() {
                if c.is_alphabetic() {
                    if prev_word {
                        out.extend(c.to_lowercase());
                    } else {
                        out.extend(c.to_uppercase());
                    }
                } else {
                    out.push(c);
                }
                prev_word = c.is_alphanumeric() || c == '_';
            }
            out
        }
    }
}

/// `normalize` for (selection, goal-column) pairs: same merge rules, goals
/// of merged-away selections are dropped (the survivor keeps its own).
fn normalize_with_goals(
    mut pairs: Vec<(Selection, Option<usize>)>,
) -> Vec<(Selection, Option<usize>)> {
    if pairs.is_empty() {
        return vec![(Selection::caret(0), None)];
    }
    pairs.sort_by_key(|p| (p.0.start(), p.0.end()));
    let mut out: Vec<(Selection, Option<usize>)> = Vec::with_capacity(pairs.len());
    for (s, g) in pairs {
        if let Some(last) = out.last_mut() {
            let (ls, le) = (last.0.start(), last.0.end());
            let (s2, e2) = (s.start(), s.end());
            if s2 < le || (s2 == e2 && s2 == ls && ls == le) {
                let merged = (ls.min(s2), le.max(e2));
                *last = (Selection::range(merged.0, merged.1), g);
                continue;
            }
            if s2 == e2 && ls < s2 && s2 < le {
                continue;
            }
        }
        out.push((s, g));
    }
    out
}

/// Byte offsets just past each line terminator (`\n`, `\r\n`, or `\r`) in `text`.
fn terminator_ends(text: &str) -> Vec<usize> {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut it = memchr2_iter(b'\n', b'\r', bytes).peekable();
    while let Some(p) = it.next() {
        if bytes[p] == b'\r' {
            if it.peek() == Some(&(p + 1)) {
                it.next();
                out.push(p + 2);
            } else {
                out.push(p + 1);
            }
        } else {
            out.push(p + 1);
        }
    }
    out
}

/// Full line index scan over the rope's chunks (used on load only; edits
/// splice the index incrementally). Handles a CRLF split across chunks.
fn build_line_index(rope: &Rope) -> (Vec<usize>, LineEnding) {
    let mut starts = vec![0usize];
    let mut ending: Option<LineEnding> = None;
    let mut base = 0usize; // byte offset of current chunk start
    let mut pending_cr = false; // previous chunk ended with '\r'
    for chunk in rope.chunks() {
        let bytes: &[u8] = chunk.as_bytes();
        let mut i = 0usize;
        if pending_cr {
            pending_cr = false;
            if bytes.first() == Some(&b'\n') {
                i = 1; // '\n' half of a split CRLF: line start already recorded
            }
        }
        let mut it = memchr2_iter(b'\n', b'\r', &bytes[i..]).peekable();
        while let Some(rel) = it.next() {
            let p = i + rel;
            if bytes[p] == b'\n' {
                if ending.is_none() {
                    ending = Some(LineEnding::Lf);
                }
                starts.push(base + p + 1);
            } else {
                // '\r'
                if ending.is_none() {
                    ending = Some(LineEnding::Crlf);
                }
                if p + 1 == bytes.len() {
                    starts.push(base + p + 1);
                    pending_cr = true;
                } else if it.peek() == Some(&(p + 1 - i)) {
                    it.next(); // consume the '\n' of CRLF
                    starts.push(base + p + 2);
                } else {
                    starts.push(base + p + 1);
                }
            }
        }
        base += bytes.len();
    }
    (starts, ending.unwrap_or(LineEnding::Lf))
}

pub struct Buffer {
    rope: Rope,
    /// Byte offset of each line's start. `line_starts[0] == 0` always; a
    /// trailing terminator produces a final empty line starting at `len`.
    line_starts: Vec<usize>,
    line_ending: LineEnding,
    selections: Vec<Selection>,
    /// Per-selection desired column (byte offset from line start) remembered
    /// across vertical moves; `None` = use the caret's current column.
    /// Kept parallel to `selections` (same length after every command).
    goal_cols: Vec<Option<usize>>,
    /// Previous selection sets for `shrink_selection`; cleared on edits and
    /// on manual cursor movement.
    expand_stack: Vec<Vec<Selection>>,
    undo_tree: UndoTree<Vec<Selection>>,
    /// Bumped on every text mutation (edit/undo/redo). UIs use this plus
    /// `dirty_from_line` to invalidate shaped-line caches below the edit.
    version: u64,
    dirty_from_line: Option<usize>,
}

impl Buffer {
    pub fn new() -> Self {
        Self::from_text("")
    }

    pub fn from_text(text: &str) -> Self {
        let rope = Rope::from_str(text);
        let (line_starts, line_ending) = build_line_index(&rope);
        Self {
            rope,
            line_starts,
            line_ending,
            selections: vec![Selection::caret(0)],
            goal_cols: vec![None],
            expand_stack: Vec::new(),
            undo_tree: UndoTree::new(),
            version: 0,
            dirty_from_line: None,
        }
    }

    pub fn from_reader<R: Read>(mut reader: R) -> io::Result<Self> {
        let rope = Rope::from_reader(&mut reader)?;
        let (line_starts, line_ending) = build_line_index(&rope);
        Ok(Self {
            rope,
            line_starts,
            line_ending,
            selections: vec![Selection::caret(0)],
            goal_cols: vec![None],
            expand_stack: Vec::new(),
            undo_tree: UndoTree::new(),
            version: 0,
            dirty_from_line: None,
        })
    }

    fn reset_goals(&mut self) {
        self.goal_cols = vec![None; self.selections.len()];
    }

    fn clear_expand_stack(&mut self) {
        self.expand_stack.clear();
    }

    /// Assign selections together with their goal columns (paired vectors,
    /// normalized with goals carried through merges).
    fn assign_paired(&mut self, pairs: Vec<(Selection, Option<usize>)>) {
        let pairs = normalize_with_goals(pairs);
        self.selections = pairs.iter().map(|p| p.0).collect();
        self.goal_cols = pairs.into_iter().map(|p| p.1).collect();
    }

    pub fn open_path<P: AsRef<Path>>(path: P) -> io::Result<Self> {
        Self::from_reader(std::fs::File::open(path)?)
    }

    pub fn write_to<W: Write>(&self, writer: W) -> io::Result<()> {
        self.rope.write_to(writer)
    }

    pub fn save_path<P: AsRef<Path>>(&self, path: P) -> io::Result<()> {
        self.write_to(std::fs::File::create(path)?)
    }

    pub fn rope(&self) -> &Rope {
        &self.rope
    }

    pub fn text(&self) -> String {
        self.rope.to_string()
    }

    /// Slice of text between byte offsets (clamped to char boundaries).
    pub fn slice(&self, start: usize, end: usize) -> String {
        let s = self.snap_down_char(start.min(self.len_bytes()));
        let e = self.snap_down_char(end.min(self.len_bytes()));
        if e <= s {
            return String::new();
        }
        self.rope.byte_slice(s..e).to_string()
    }

    pub fn len_bytes(&self) -> usize {
        self.rope.len_bytes()
    }
    pub fn len_chars(&self) -> usize {
        self.rope.len_chars()
    }
    pub fn len_lines(&self) -> usize {
        self.line_starts.len()
    }
    pub fn is_empty(&self) -> bool {
        self.rope.len_bytes() == 0
    }
    pub fn line_ending(&self) -> LineEnding {
        self.line_ending
    }
    pub fn new_line_terminator(&self) -> &'static str {
        self.line_ending.as_str()
    }
    pub fn selections(&self) -> &[Selection] {
        &self.selections
    }

    // -- boundaries -------------------------------------------------------

    pub fn is_char_boundary(&self, offset: usize) -> bool {
        offset == 0
            || offset >= self.len_bytes()
            || (self.rope.byte(offset) & 0b1100_0000) != 0b1000_0000
    }

    pub fn snap_down_char(&self, offset: usize) -> usize {
        let mut o = offset.min(self.len_bytes());
        while o > 0 && !self.is_char_boundary(o) {
            o -= 1;
        }
        o
    }

    fn snap_up_char(&self, offset: usize) -> usize {
        let mut o = offset.min(self.len_bytes());
        while o < self.len_bytes() && !self.is_char_boundary(o) {
            o += 1;
        }
        o
    }

    /// Absolute grapheme boundaries (incl. both ends) within one line.
    fn grapheme_boundaries_of_line(&self, line: usize) -> Vec<usize> {
        let (s, e) = self.line_range(line).unwrap_or((0, 0));
        let text = self.slice(s, e);
        let mut v: Vec<usize> = text.grapheme_indices(true).map(|(i, _)| s + i).collect();
        v.push(e);
        v
    }

    pub fn next_grapheme_boundary(&self, offset: usize) -> usize {
        let offset = self.snap_down_char(offset);
        if offset >= self.len_bytes() {
            return self.len_bytes();
        }
        let line = self.line_of_offset(offset);
        let bounds = self.grapheme_boundaries_of_line(line);
        match bounds.partition_point(|&b| b <= offset) {
            i if i < bounds.len() => bounds[i],
            _ => self.len_bytes(),
        }
    }

    pub fn prev_grapheme_boundary(&self, offset: usize) -> usize {
        let offset = self.snap_down_char(offset).min(self.len_bytes());
        if offset == 0 {
            return 0;
        }
        // Line containing the char just before offset (offset at a line
        // start therefore looks at the previous line's terminator cluster).
        let line = self.line_of_offset(offset - 1);
        let bounds = self.grapheme_boundaries_of_line(line);
        let n = bounds.partition_point(|&b| b < offset);
        if n == 0 {
            bounds[0]
        } else {
            bounds[n - 1]
        }
    }

    pub fn snap_down_grapheme(&self, offset: usize) -> usize {
        let offset = self.snap_down_char(offset).min(self.len_bytes());
        if offset == 0 || offset == self.len_bytes() {
            return offset;
        }
        let line = self.line_of_offset(offset);
        let bounds = self.grapheme_boundaries_of_line(line);
        let n = bounds.partition_point(|&b| b <= offset);
        if n == 0 {
            bounds[0]
        } else {
            bounds[n - 1]
        }
    }

    // -- line index --------------------------------------------------------

    pub fn line_of_offset(&self, offset: usize) -> usize {
        let offset = offset.min(self.len_bytes());
        // line_starts[0] == 0 <= offset, so partition_point >= 1.
        self.line_starts.partition_point(|&s| s <= offset) - 1
    }

    pub fn line_start(&self, line: usize) -> Option<usize> {
        self.line_starts.get(line).copied()
    }

    /// `(start, end)` byte range including the line terminator.
    pub fn line_range(&self, line: usize) -> Option<(usize, usize)> {
        let start = *self.line_starts.get(line)?;
        let end = self
            .line_starts
            .get(line + 1)
            .copied()
            .unwrap_or_else(|| self.len_bytes());
        Some((start, end))
    }

    /// `(start, end)` byte range excluding the line terminator.
    pub fn line_content_range(&self, line: usize) -> Option<(usize, usize)> {
        let (s, mut e) = self.line_range(line)?;
        if e > s && self.char_at_byte(e - 1) == Some('\n') {
            e -= 1;
        }
        if e > s && self.char_at_byte(e - 1) == Some('\r') {
            e -= 1;
        }
        Some((s, e))
    }

    fn char_at_byte(&self, byte_idx: usize) -> Option<char> {
        if byte_idx >= self.len_bytes() {
            return None;
        }
        let c = self.snap_down_char(byte_idx);
        Some(self.rope.char(self.rope.byte_to_char(c)))
    }

    pub fn offset_to_line_col(&self, offset: usize) -> (usize, usize) {
        let offset = self.snap_down_char(offset);
        let line = self.line_of_offset(offset);
        (line, offset - self.line_starts[line])
    }

    /// Column is a byte offset from the line start, clamped to the line's
    /// content (terminator excluded) and snapped down to a grapheme boundary.
    pub fn line_col_to_offset(&self, line: usize, col_bytes: usize) -> usize {
        let line = line.min(self.len_lines() - 1);
        let (s, e) = self.line_content_range(line).unwrap();
        let target = (s + col_bytes).min(e);
        self.snap_down_grapheme(target)
    }

    /// Splice the line index for a replacement of `[start, end)` by `repl`.
    /// Only line starts inside the replaced region are rebuilt; the suffix
    /// shifts by the length delta (one `memmove` of the `Vec` tail).
    fn splice_line_index(&mut self, start: usize, end: usize, repl: &str) {
        let first_removed = self.line_starts.partition_point(|&s| s <= start);
        let removed_end = self.line_starts.partition_point(|&s| s <= end);
        let repl_start = start + repl.len();
        // Shift suffix line starts in place by the length delta.
        for s in &mut self.line_starts[removed_end..] {
            *s = *s - end + repl_start;
        }
        // New line starts created by terminators in the replacement.
        // (All < first shifted suffix start, which is > repl_start.)
        let candidates: Vec<usize> = terminator_ends(repl)
            .iter()
            .map(|after| start + after)
            .collect();
        self.line_starts
            .splice(first_removed..removed_end, candidates);
    }

    // -- raw replacement (no undo recording) -------------------------------

    pub fn version(&self) -> u64 {
        self.version
    }

    /// Identity of the current undo state, which can be revisited by undo and redo.
    pub fn revision(&self) -> usize {
        self.undo_tree.revision()
    }

    /// First line whose content/number may have changed since the last call.
    /// `None` if the text hasn't changed. Consumes the flag.
    pub fn take_dirty_from_line(&mut self) -> Option<usize> {
        self.dirty_from_line.take()
    }

    /// Bulk edits skip the incremental line-index splice (which is O(lines
    /// after the edit) and rebuild the index once instead. Replace-all over
    /// thousands of matches would otherwise be quadratic.
    const BULK_EDIT_THRESHOLD: usize = 64;

    /// Same as `apply_replace_raw`, but the line index is left stale.
    /// Callers must `rebuild_line_index()` once after a run of bulk edits.
    fn apply_replace_raw_bulk(&mut self, start: usize, end: usize, repl: &str) {
        debug_assert!(start <= end && end <= self.len_bytes());
        debug_assert!(self.is_char_boundary(start) && self.is_char_boundary(end));
        let cs = self.rope.byte_to_char(start);
        let ce = self.rope.byte_to_char(end);
        if cs < ce {
            self.rope.remove(cs..ce);
        }
        if !repl.is_empty() {
            self.rope.insert(cs, repl);
        }
        self.version = self.version.wrapping_add(1);
    }

    fn rebuild_line_index(&mut self) {
        let (starts, ending) = build_line_index(&self.rope);
        self.line_starts = starts;
        self.line_ending = ending;
    }

    fn apply_replace_raw(&mut self, start: usize, end: usize, repl: &str) {
        debug_assert!(start <= end && end <= self.len_bytes());
        debug_assert!(self.is_char_boundary(start) && self.is_char_boundary(end));
        let start_line = self.line_of_offset(start);
        self.splice_line_index(start, end, repl);
        let cs = self.rope.byte_to_char(start);
        let ce = self.rope.byte_to_char(end);
        if cs < ce {
            self.rope.remove(cs..ce);
        }
        if !repl.is_empty() {
            self.rope.insert(cs, repl);
        }
        self.version = self.version.wrapping_add(1);
        self.dirty_from_line = Some(match self.dirty_from_line {
            Some(prev) if prev < start_line => prev,
            _ => start_line,
        });
    }

    fn apply_group(&mut self, edit: &EditGroup, forward: bool) {
        let bulk = edit.replacements.len() > Self::BULK_EDIT_THRESHOLD;
        let apply = |this: &mut Self, start: usize, end: usize, text: &str| {
            if bulk {
                this.apply_replace_raw_bulk(start, end, text);
            } else {
                this.apply_replace_raw(start, end, text);
            }
        };
        if forward {
            for r in &edit.replacements {
                apply(self, r.start, r.start + r.old.len(), &r.new);
            }
        } else {
            for r in edit.replacements.iter().rev() {
                debug_assert_eq!(self.slice(r.start, r.start + r.new.len()), r.new);
                apply(self, r.start, r.start + r.new.len(), &r.old);
            }
        }
        if bulk {
            // A document-wide edit invalidates the whole shaped-line cache.
            self.rebuild_line_index();
            self.dirty_from_line = Some(0);
        }
    }

    /// Apply ascending, non-overlapping replacements as one undo group.
    /// Post-edit selections default to carets after each replacement;
    /// `after` overrides them (used by line transforms so undo/redo and the
    /// live state both restore the intended selections).
    fn apply_ranges(&mut self, ranges: Vec<(usize, usize, String)>) {
        self.apply_ranges_inner(ranges, None);
    }

    fn apply_ranges_with_after(
        &mut self,
        ranges: Vec<(usize, usize, String)>,
        after: Vec<Selection>,
    ) {
        self.apply_ranges_inner(ranges, Some(after));
    }

    fn apply_ranges_inner(
        &mut self,
        mut ranges: Vec<(usize, usize, String)>,
        after: Option<Vec<Selection>>,
    ) {
        // Merge overlaps (can arise from multi-cursor delete expansion).
        ranges.sort_by_key(|r| r.0);
        let mut merged: Vec<(usize, usize, String)> = Vec::with_capacity(ranges.len());
        for (s, e, t) in ranges {
            if let Some(last) = merged.last_mut() {
                if s < last.1 {
                    last.1 = last.1.max(e);
                    continue;
                }
            }
            merged.push((s, e, t));
        }
        let ranges = merged;
        if ranges.iter().all(|(s, e, t)| s == e && t.is_empty()) {
            // Nothing to do (e.g. delete-selection on a caret), but an
            // attempted edit still resets vertical goal columns.
            self.reset_goals();
            self.clear_expand_stack();
            return;
        }

        let sel_before = self.selections.clone();
        let mut new_sels = Vec::with_capacity(ranges.len());
        let mut shift: isize = 0;
        for (s, e, t) in &ranges {
            let caret = ((*s as isize) + shift + t.len() as isize) as usize;
            new_sels.push(Selection::caret(caret));
            shift += t.len() as isize - (*e - *s) as isize;
        }
        self.selections = normalize(match after {
            Some(s) => s,
            None => new_sels,
        });
        self.reset_goals();
        self.clear_expand_stack();

        let bulk = ranges.len() > Self::BULK_EDIT_THRESHOLD;
        let mut replacements = Vec::with_capacity(ranges.len());
        for (s, e, t) in ranges.iter().rev() {
            let old = self.slice(*s, *e);
            if bulk {
                self.apply_replace_raw_bulk(*s, *e, t);
            } else {
                self.apply_replace_raw(*s, *e, t);
            }
            replacements.push(Replacement {
                start: *s,
                old,
                new: t.clone(),
            });
        }
        if bulk {
            self.rebuild_line_index();
            self.dirty_from_line = Some(0);
        }
        self.undo_tree.record(
            EditGroup { replacements },
            sel_before,
            self.selections.clone(),
        );
    }

    // -- search / replace -------------------------------------------------------

    /// Matches within one line's content (terminator excluded). Uses the
    /// rope slice directly when it is contiguous (the common case), avoiding
    /// a per-line `String` allocation on whole-document scans.
    pub fn find_in_line(&self, matcher: &Matcher, line: usize) -> Vec<Match> {
        let mut out = Vec::new();
        self.find_in_line_into(matcher, line, &mut out);
        out
    }

    /// Append a line's matches to `out` (no per-line temporary Vec, so the
    /// UI's progressive scan allocates only its own match buffer).
    pub fn find_in_line_into(&self, matcher: &Matcher, line: usize, out: &mut Vec<Match>) -> usize {
        let Some((s, e)) = self.line_content_range(line) else {
            return 0;
        };
        let before = out.len();
        let slice = self.rope.byte_slice(s..e);
        match slice.as_str() {
            Some(text) => matcher.find_in(text, s, out),
            None => matcher.find_in(&slice.to_string(), s, out),
        }
        out.len() - before
    }

    /// All matches in the document, in ascending order. Sync whole-document
    /// API for tests/benches; the UI scans line-by-line in bounded slices.
    pub fn find_matches(&self, matcher: &Matcher) -> Vec<Match> {
        let mut out = Vec::new();
        for line in 0..self.len_lines() {
            out.extend(self.find_in_line(matcher, line));
        }
        out
    }

    pub fn count_matches(&self, matcher: &Matcher) -> usize {
        let mut n = 0usize;
        for line in 0..self.len_lines() {
            let Some((s, e)) = self.line_content_range(line) else {
                continue;
            };
            let slice = self.rope.byte_slice(s..e);
            let mut count = |_m: Match| n += 1;
            match slice.as_str() {
                Some(text) => matcher.for_each_in(text, s, &mut count),
                None => matcher.for_each_in(&slice.to_string(), s, &mut count),
            }
        }
        n
    }

    /// Apply sorted, non-overlapping replacements as one undo group
    /// (replace-all). Returns the number of replacements applied.
    pub fn replace_matches(&mut self, edits: Vec<(usize, usize, String)>) -> usize {
        self.apply_match_edits(edits, false)
    }

    pub fn replace_matches_preserving_selections(
        &mut self,
        edits: Vec<(usize, usize, String)>,
    ) -> usize {
        self.apply_match_edits(edits, true)
    }

    fn apply_match_edits(
        &mut self,
        mut edits: Vec<(usize, usize, String)>,
        preserve_selections: bool,
    ) -> usize {
        edits.sort_by_key(|e| e.0);
        edits.dedup_by(|a, b| a.0 == b.0 && a.1 == b.1);
        // Drop any overlapping ranges defensively (finders never emit them).
        let mut filtered: Vec<(usize, usize, String)> = Vec::with_capacity(edits.len());
        for (s, e, t) in edits {
            let s = self.snap_down_char(s.min(self.len_bytes()));
            let e = self.snap_down_char(e.min(self.len_bytes()));
            if s > e {
                continue;
            }
            if let Some(last) = filtered.last() {
                if s < last.1 {
                    continue;
                }
            }
            filtered.push((s, e, t));
        }
        let n = filtered.len();
        if n == 0 {
            return 0;
        }
        if preserve_selections {
            self.apply_preserving_selections(filtered);
        } else {
            self.apply_ranges(filtered);
        }
        n
    }

    // -- editing commands ----------------------------------------------------

    /// Replace every selection with `text` (multi-cursor typing/paste).
    pub fn insert_str(&mut self, text: &str) {
        let ranges: Vec<(usize, usize, String)> = self
            .selections
            .iter()
            .map(|s| (s.start(), s.end(), text.to_owned()))
            .collect();
        self.apply_ranges(ranges);
    }

    pub fn insert_char(&mut self, c: char) {
        let mut buf = [0u8; 4];
        self.insert_str(c.encode_utf8(&mut buf));
    }

    /// Insert a newline with the leading indentation up to each selection.
    pub fn insert_indented_newline(&mut self) {
        let term = self.new_line_terminator();
        let ranges = self
            .selections
            .iter()
            .map(|selection| {
                let start = selection.start();
                let line_start = self.line_start(self.line_of_offset(start)).unwrap();
                let mut text = term.to_owned();
                text.extend(
                    self.rope
                        .byte_slice(line_start..start)
                        .chars()
                        .take_while(|ch| matches!(ch, ' ' | '\t')),
                );
                (start, selection.end(), text)
            })
            .collect();
        self.apply_ranges(ranges);
    }

    /// Indent the touched lines as one edit, preserving the selected text and caret positions.
    pub fn indent_lines(&mut self, unindent: bool) -> bool {
        self.indent_lines_with(unindent, "\t", 4)
    }

    pub fn indent_lines_with(&mut self, unindent: bool, indent: &str, width: usize) -> bool {
        let mut ranges = Vec::new();
        for (first, last) in self.affected_line_blocks() {
            for line in first..=last {
                let (start, end) = self.line_content_range(line).unwrap();
                let (removed, text) = if unindent {
                    let mut chars = self.rope.byte_slice(start..end).chars();
                    let removed = match chars.next() {
                        Some('\t') => 1,
                        Some(' ') => {
                            1 + chars
                                .take(width.saturating_sub(1))
                                .take_while(|ch| *ch == ' ')
                                .count()
                        }
                        _ => continue,
                    };
                    (removed, "")
                } else {
                    (0, indent)
                };
                ranges.push((start, start + removed, text.to_owned()));
            }
        }
        self.apply_preserving_selections(ranges)
    }

    pub fn toggle_line_comments(&mut self, prefix: &str) -> bool {
        if prefix.is_empty() {
            return false;
        }
        let mut lines = Vec::new();
        for (first, last) in self.affected_line_blocks() {
            for line in first..=last {
                let (start, end) = self.line_content_range(line).unwrap();
                let text = self.slice(start, end);
                let trimmed = text.trim_start_matches([' ', '\t']);
                if !trimmed.is_empty() {
                    let marker = trimmed.strip_prefix(prefix);
                    let removed =
                        marker.map(|tail| prefix.len() + usize::from(tail.starts_with(' ')));
                    lines.push((end - trimmed.len(), removed));
                }
            }
        }
        let uncomment = lines.iter().all(|(_, removed)| removed.is_some());
        let ranges = lines
            .into_iter()
            .map(|(start, removed)| {
                if uncomment {
                    (start, start + removed.unwrap(), String::new())
                } else {
                    (start, start, format!("{prefix} "))
                }
            })
            .collect();
        self.apply_preserving_selections(ranges)
    }

    pub fn surround_selections(&mut self, open: char, close: char) {
        let mut delta = 0;
        let mut ranges = Vec::new();
        let mut after = Vec::new();
        for selection in &self.selections {
            let start = selection.start();
            let end = selection.end();
            ranges.push((
                start,
                end,
                format!("{open}{}{close}", self.slice(start, end)),
            ));
            let inside = delta + open.len_utf8();
            after.push(Selection {
                anchor: selection.anchor + inside,
                head: selection.head + inside,
            });
            delta += open.len_utf8() + close.len_utf8();
        }
        self.apply_ranges_with_after(ranges, after);
    }

    fn apply_preserving_selections(&mut self, ranges: Vec<(usize, usize, String)>) -> bool {
        let mut shift = 0isize;
        let shifts: Vec<_> = ranges
            .iter()
            .map(|(start, end, text)| {
                shift += text.len() as isize - (end - start) as isize;
                shift
            })
            .collect();
        if ranges.is_empty() {
            return false;
        }
        let remap = |offset: usize| {
            let index = ranges.partition_point(|(start, _, _)| *start <= offset);
            if index == 0 {
                return offset;
            }
            let (_, end, _) = ranges[index - 1];
            Self::shift_offset(offset.max(end), shifts[index - 1])
        };
        let after = self
            .selections
            .iter()
            .map(|sel| Selection {
                anchor: remap(sel.anchor),
                head: remap(sel.head),
            })
            .collect();
        self.apply_ranges_with_after(ranges, after);
        true
    }

    /// Backspace: delete the selection range, or the grapheme before each caret.
    pub fn delete_backward(&mut self) {
        let ranges: Vec<(usize, usize, String)> = self
            .selections
            .iter()
            .map(|s| {
                if s.is_caret() {
                    (self.prev_grapheme_boundary(s.head), s.head, String::new())
                } else {
                    (s.start(), s.end(), String::new())
                }
            })
            .collect();
        self.apply_ranges(ranges);
    }

    /// Delete key: delete the selection range, or the grapheme after each caret.
    pub fn delete_forward(&mut self) {
        let ranges: Vec<(usize, usize, String)> = self
            .selections
            .iter()
            .map(|s| {
                if s.is_caret() {
                    (s.head, self.next_grapheme_boundary(s.head), String::new())
                } else {
                    (s.start(), s.end(), String::new())
                }
            })
            .collect();
        self.apply_ranges(ranges);
    }

    /// Delete the selected ranges without expanding carets to neighbours.
    pub fn delete_selection(&mut self) {
        let ranges: Vec<(usize, usize, String)> = self
            .selections
            .iter()
            .map(|s| (s.start(), s.end(), String::new()))
            .collect();
        self.apply_ranges(ranges);
    }

    /// Replace `[start, end)` with `text`; caret lands after the insertion.
    pub fn replace_range(&mut self, start: usize, end: usize, text: &str) {
        let s = self.snap_down_char(start.min(self.len_bytes()));
        let e = self.snap_up_char(end.min(self.len_bytes()));
        let (s, e) = if s <= e { (s, e) } else { (e, s) };
        self.apply_ranges(vec![(s, e, text.to_owned())]);
    }

    // -- selection commands --------------------------------------------------

    pub fn set_selection(&mut self, anchor: usize, head: usize) {
        let a = self.snap_down_char(anchor.min(self.len_bytes()));
        let h = self.snap_down_char(head.min(self.len_bytes()));
        self.selections = normalize(vec![Selection { anchor: a, head: h }]);
        self.reset_goals();
        self.clear_expand_stack();
    }

    pub fn set_selections(&mut self, sels: Vec<Selection>) {
        let len = self.len_bytes();
        self.selections = normalize(
            sels.into_iter()
                .map(|s| Selection {
                    anchor: self.snap_down_char(s.anchor.min(len)),
                    head: self.snap_down_char(s.head.min(len)),
                })
                .collect(),
        );
        self.reset_goals();
        self.clear_expand_stack();
    }

    pub fn move_left(&mut self, extend: bool) {
        self.selections = self
            .selections
            .iter()
            .map(|s| {
                if extend {
                    Selection {
                        anchor: s.anchor,
                        head: self.prev_grapheme_boundary(s.head),
                    }
                } else if s.is_caret() {
                    Selection::caret(self.prev_grapheme_boundary(s.head))
                } else {
                    Selection::caret(s.start())
                }
            })
            .collect();
        self.selections = normalize(self.selections.clone());
        self.reset_goals();
        self.clear_expand_stack();
    }

    pub fn move_right(&mut self, extend: bool) {
        self.selections = self
            .selections
            .iter()
            .map(|s| {
                if extend {
                    Selection {
                        anchor: s.anchor,
                        head: self.next_grapheme_boundary(s.head),
                    }
                } else if s.is_caret() {
                    Selection::caret(self.next_grapheme_boundary(s.head))
                } else {
                    Selection::caret(s.end())
                }
            })
            .collect();
        self.selections = normalize(self.selections.clone());
        self.reset_goals();
        self.clear_expand_stack();
    }

    pub fn move_to_line_start(&mut self, extend: bool) {
        self.selections = self
            .selections
            .iter()
            .map(|s| {
                let (line, _) = self.offset_to_line_col(s.head);
                let (start, _) = self.line_content_range(line).unwrap();
                if extend {
                    Selection {
                        anchor: s.anchor,
                        head: start,
                    }
                } else {
                    Selection::caret(start)
                }
            })
            .collect();
        self.selections = normalize(self.selections.clone());
        self.reset_goals();
        self.clear_expand_stack();
    }

    pub fn move_to_line_end(&mut self, extend: bool) {
        self.selections = self
            .selections
            .iter()
            .map(|s| {
                let (line, _) = self.offset_to_line_col(s.head);
                let (_, end) = self.line_content_range(line).unwrap();
                let end = self.snap_down_grapheme(end);
                if extend {
                    Selection {
                        anchor: s.anchor,
                        head: end,
                    }
                } else {
                    Selection::caret(end)
                }
            })
            .collect();
        self.selections = normalize(self.selections.clone());
        self.reset_goals();
        self.clear_expand_stack();
    }

    pub fn move_up(&mut self, extend: bool) {
        self.move_vertical(-1, extend);
    }

    pub fn move_down(&mut self, extend: bool) {
        self.move_vertical(1, extend);
    }

    fn move_vertical(&mut self, delta: isize, extend: bool) {
        if self.goal_cols.len() != self.selections.len() {
            self.goal_cols = vec![None; self.selections.len()];
        }
        let mut pairs: Vec<(Selection, Option<usize>)> = Vec::with_capacity(self.selections.len());
        for (s, goal) in self.selections.iter().zip(self.goal_cols.iter()) {
            let (line, col) = self.offset_to_line_col(s.head);
            let desired = goal.unwrap_or(col);
            let target = (line as isize + delta).clamp(0, self.len_lines() as isize - 1) as usize;
            let head = self.line_col_to_offset(target, desired);
            let sel = if extend {
                Selection {
                    anchor: s.anchor,
                    head,
                }
            } else {
                Selection::caret(head)
            };
            pairs.push((sel, Some(desired)));
        }
        self.assign_paired(pairs);
        self.clear_expand_stack();
    }

    // -- multi-cursor construction --------------------------------------------

    fn add_cursor_vertical(&mut self, delta: isize) -> bool {
        if self.selections.is_empty() {
            return false;
        }
        if self.goal_cols.len() != self.selections.len() {
            self.goal_cols = vec![None; self.selections.len()];
        }
        // Sublime/VS Code semantics: above grows from the topmost selection,
        // below from the bottommost — repeated presses walk outward.
        let idx = if delta < 0 {
            0
        } else {
            self.selections.len() - 1
        };
        let sel = self.selections[idx];
        let goal = self.goal_cols[idx];
        let (line, head_col) = self.offset_to_line_col(sel.head);
        let target = line as isize + delta;
        if target < 0 || target >= self.len_lines() as isize {
            return false;
        }
        let target = target as usize;
        let desired = goal.unwrap_or(head_col);
        let (_, anchor_col) = if sel.is_caret() {
            (0, desired) // caret anchor tracks the goal column, not the clamped spot
        } else {
            self.offset_to_line_col(sel.anchor)
        };
        let new_sel = Selection {
            anchor: self.line_col_to_offset(target, anchor_col),
            head: self.line_col_to_offset(target, desired),
        };
        let mut pairs: Vec<(Selection, Option<usize>)> = self
            .selections
            .iter()
            .copied()
            .zip(self.goal_cols.iter().copied())
            .collect();
        pairs.push((new_sel, Some(desired)));
        let before = self.selections.len();
        self.assign_paired(pairs);
        self.clear_expand_stack();
        self.selections.len() > before
    }

    /// Add a caret/selection one line above the topmost selection.
    pub fn add_cursor_above(&mut self) -> bool {
        self.add_cursor_vertical(-1)
    }

    /// Add a caret/selection one line below the bottommost selection.
    pub fn add_cursor_below(&mut self) -> bool {
        self.add_cursor_vertical(1)
    }

    /// Replace selections with a rectangular (column) selection between the
    /// anchor and head points: one selection per line in between, spanning
    /// the two columns (clamped to each line's content).
    pub fn add_cursors_in_column(&mut self, anchor: usize, head: usize) {
        let (la, ca) = self.offset_to_line_col(anchor);
        let (lh, ch) = self.offset_to_line_col(head);
        let (lo, hi) = (la.min(lh), la.max(lh));
        let mut pairs = Vec::with_capacity(hi - lo + 1);
        for line in lo..=hi {
            pairs.push((
                Selection {
                    anchor: self.line_col_to_offset(line, ca),
                    head: self.line_col_to_offset(line, ch),
                },
                Some(ch),
            ));
        }
        self.assign_paired(pairs);
        self.clear_expand_stack();
    }

    // -- word helpers -----------------------------------------------------------

    fn char_range_at(&self, offset: usize) -> Option<(usize, usize, char)> {
        if offset >= self.len_bytes() {
            return None;
        }
        let s = self.snap_down_char(offset);
        let c = self.char_at_byte(s)?;
        Some((s, s + c.len_utf8(), c))
    }

    fn char_before(&self, offset: usize) -> Option<(usize, usize, char)> {
        if offset == 0 {
            return None;
        }
        let s = self.snap_down_char(offset - 1);
        let c = self.char_at_byte(s)?;
        Some((s, s + c.len_utf8(), c))
    }

    /// Expand `[start, end)` outward while neighbouring chars are word chars.
    fn expand_word_range(&self, start: usize, end: usize) -> (usize, usize) {
        let len = self.len_bytes();
        let mut s = self.snap_down_char(start.min(len));
        let mut e = self.snap_down_char(end.min(len));
        while let Some((ps, _, c)) = self.char_before(s) {
            if is_word_char(c) {
                s = ps;
            } else {
                break;
            }
        }
        while let Some((_, ce, c)) = self.char_range_at(e) {
            if is_word_char(c) {
                e = ce;
            } else {
                break;
            }
        }
        (s, e)
    }

    /// Word range touching `offset` (the char at, else just before, the
    /// caret), or `None` if neither side is a word char.
    fn word_range_at(&self, offset: usize) -> Option<(usize, usize)> {
        let offset = self.snap_down_char(offset.min(self.len_bytes()));
        if let Some((s, e, c)) = self.char_range_at(offset) {
            if is_word_char(c) {
                return Some(self.expand_word_range(s, e));
            }
        }
        if let Some((s, e, c)) = self.char_before(offset) {
            if is_word_char(c) {
                return Some(self.expand_word_range(s, e));
            }
        }
        None
    }

    /// Select the word or grapheme at a mouse hit. Limit the amount of text
    /// inspected around the hit so a single very long line stays responsive.
    pub fn selection_at_word(&self, offset: usize) -> Selection {
        const LIMIT: usize = 32 * 1024;
        let offset = self.snap_down_char(offset.min(self.len_bytes()));
        let (start, end) = self
            .line_content_range(self.line_of_offset(offset))
            .unwrap();
        let start = self.snap_up_char(start.max(offset.saturating_sub(LIMIT)));
        let end = self.snap_down_char(end.min(offset.saturating_add(LIMIT)));
        let text = self.slice(start, end);
        let at = offset.min(end) - start;
        for (index, segment) in text.split_word_bound_indices() {
            let next = index + segment.len();
            if at < next || (at == next && next == text.len()) {
                if segment.chars().any(is_word_char) {
                    return Selection::range(start + index, start + next);
                }
                if let Some((i, grapheme)) = segment
                    .grapheme_indices(true)
                    .find(|(i, grapheme)| at < index + i + grapheme.len())
                {
                    let begin = start + index + i;
                    return Selection::range(begin, begin + grapheme.len());
                }
                break;
            }
        }
        Selection::caret(offset)
    }

    /// First occurrence of `needle` starting at or after `from` whose start
    /// is < `max_start` (when given). Single-line needles scan line slices
    /// (no whole-document copy); multi-line needles fall back to a full
    /// text scan (rare: only from multi-line selections).
    fn search_from_bounded(
        &self,
        needle: &str,
        from: usize,
        max_start: Option<usize>,
    ) -> Option<usize> {
        if needle.is_empty() {
            return None;
        }
        let from = self.snap_down_char(from.min(self.len_bytes()));
        if max_start.is_some_and(|m| from >= m) {
            return None;
        }
        if needle.contains('\n') || needle.contains('\r') {
            let text = self.text();
            let mut start = from;
            while let Some(i) = text[start..].find(needle) {
                let f = start + i;
                if max_start.is_none_or(|m| f < m) {
                    return Some(f);
                }
                start = f + needle.chars().next().unwrap().len_utf8();
                if start >= text.len() {
                    break;
                }
            }
            return None;
        }
        let start_line = self.line_of_offset(from);
        for line in start_line..self.len_lines() {
            let (ls, le) = self.line_content_range(line).unwrap();
            if max_start.is_some_and(|m| ls >= m) {
                return None;
            }
            let seg_start = if line == start_line { from.max(ls) } else { ls };
            if seg_start > le {
                continue;
            }
            let seg = self.slice(seg_start, le);
            if let Some(i) = seg.find(needle) {
                let f = seg_start + i;
                return if max_start.is_none_or(|m| f < m) {
                    Some(f)
                } else {
                    None
                };
            }
        }
        None
    }

    fn find_unused_occurrence(
        &self,
        needle: &str,
        existing: &HashSet<(usize, usize)>,
        mut pos: usize,
        bound: Option<usize>,
        tries: usize,
    ) -> Option<usize> {
        for _ in 0..tries {
            let f = self.search_from_bounded(needle, pos, bound)?;
            if !existing.contains(&(f, f + needle.len())) {
                return Some(f);
            }
            pos = self.snap_up_char(f + 1);
        }
        None
    }

    /// The text to search for: the last selection's range, or the word at
    /// the last caret when it is bare.
    fn occurrence_needle(&self) -> Option<((usize, usize), String)> {
        let last = *self.selections.last()?;
        if last.is_caret() {
            let w = self.word_range_at(last.head)?;
            Some((w, self.slice(w.0, w.1)))
        } else {
            let r = (last.start(), last.end());
            Some((r, self.slice(r.0, r.1)))
        }
    }

    /// Select the next occurrence of the current word/selection text
    /// (wrapping), adding it as a new selection. With a single bare caret
    /// the first press just selects the word at the caret.
    pub fn select_next_occurrence(&mut self) -> bool {
        if self.selections.len() == 1 && self.selections[0].is_caret() {
            let head = self.selections[0].head;
            let Some(w) = self.word_range_at(head) else {
                return false;
            };
            self.set_selections(vec![Selection::range(w.0, w.1)]);
            return true;
        }
        let Some((needle_range, needle)) = self.occurrence_needle() else {
            return false;
        };
        if needle.is_empty() {
            return false;
        }
        let existing: HashSet<(usize, usize)> = self
            .selections
            .iter()
            .map(|s| (s.start(), s.end()))
            .collect();
        let tries = existing.len() + 1;
        let found = self
            .find_unused_occurrence(&needle, &existing, needle_range.1, None, tries)
            .or_else(|| {
                self.find_unused_occurrence(&needle, &existing, 0, Some(needle_range.0), tries)
            });
        let Some(f) = found else { return false };
        let mut sels = self.selections.clone();
        sels.push(Selection::range(f, f + needle.len()));
        self.set_selections(sels);
        true
    }

    /// Skip the last selected occurrence: replace it with the next
    /// occurrence after it (wrapping), or just remove it if every
    /// occurrence is already selected.
    pub fn skip_occurrence(&mut self) -> bool {
        if self.selections.is_empty() {
            return false;
        }
        let last = *self.selections.last().unwrap();
        if last.is_caret() {
            return false;
        }
        let needle = self.slice(last.start(), last.end());
        if needle.is_empty() {
            return false;
        }
        let mut sels: Vec<Selection> = self.selections[..self.selections.len() - 1].to_vec();
        let mut existing: HashSet<(usize, usize)> =
            sels.iter().map(|s| (s.start(), s.end())).collect();
        existing.insert((last.start(), last.end()));
        let tries = existing.len() + 1;
        if let Some(f) = self
            .find_unused_occurrence(&needle, &existing, last.end(), None, tries)
            .or_else(|| {
                self.find_unused_occurrence(&needle, &existing, 0, Some(last.start()), tries)
            })
        {
            sels.push(Selection::range(f, f + needle.len()));
        }
        if sels.is_empty() {
            sels.push(Selection::caret(last.start()));
        }
        if sels == self.selections {
            return false;
        }
        self.set_selections(sels);
        true
    }

    /// Select every occurrence of the current word/selection text.
    pub fn select_all_occurrences(&mut self) -> bool {
        let Some((_, needle)) = self.occurrence_needle() else {
            return false;
        };
        if needle.is_empty() {
            return false;
        }
        let mut sels = Vec::new();
        let mut pos = 0usize;
        while let Some(f) = self.search_from_bounded(&needle, pos, None) {
            sels.push(Selection::range(f, f + needle.len()));
            pos = f + needle.len();
            if pos >= self.len_bytes() {
                break;
            }
        }
        if sels.is_empty() {
            return false;
        }
        self.set_selections(sels);
        true
    }

    // -- expand / shrink selection ----------------------------------------------

    /// Inclusive line span touched by a selection (end at a line start
    /// belongs to the previous line when the selection is non-empty).
    fn selection_line_span(&self, sel: &Selection) -> (usize, usize) {
        let first = self.line_of_offset(sel.start());
        let last = if sel.end() > sel.start() {
            self.line_of_offset(sel.end() - 1)
        } else {
            self.line_of_offset(sel.head)
        };
        (first, last)
    }

    /// Bracket pairs `(open_start, close_end, open_len, close_len)` in a
    /// window of ±200 lines around the selections. Brackets outside the
    /// window are invisible to expansion (v1 limitation); strings/comments
    /// are not parsed, so brackets inside them count.
    fn bracket_pairs_around(&self) -> Vec<(usize, usize, usize, usize)> {
        let mut first_line = usize::MAX;
        let mut last_line = 0usize;
        for s in &self.selections {
            let (f, l) = self.selection_line_span(s);
            first_line = first_line.min(f);
            last_line = last_line.max(l);
        }
        if first_line == usize::MAX {
            return Vec::new();
        }
        let lo = first_line.saturating_sub(200);
        let hi = (last_line + 200).min(self.len_lines() - 1);
        let start = self.line_start(lo).unwrap_or(0);
        let end = self.line_range(hi).map(|r| r.1).unwrap_or(self.len_bytes());
        let text = self.slice(start, end);
        let mut stack: Vec<(char, usize, usize)> = Vec::new();
        let mut pairs = Vec::new();
        for (i, c) in text.char_indices() {
            let gs = start + i;
            let ge = gs + c.len_utf8();
            match c {
                '(' | '[' | '{' => stack.push((c, gs, ge)),
                ')' | ']' | '}' => {
                    let open = match c {
                        ')' => '(',
                        ']' => '[',
                        _ => '{',
                    };
                    if let Some(pos) = stack.iter().rposition(|(o, _, _)| *o == open) {
                        let (_, os, oe) = stack.remove(pos);
                        stack.truncate(pos);
                        pairs.push((os, ge, oe - os, c.len_utf8()));
                    }
                }
                _ => {}
            }
        }
        pairs
    }

    fn expand_one(
        &self,
        sel: &Selection,
        pairs: &[(usize, usize, usize, usize)],
    ) -> Option<(usize, usize)> {
        let cur = (sel.start(), sel.end());
        let mut candidates: Vec<(usize, usize)> = Vec::with_capacity(8);
        // Word (or word-enlarged range).
        candidates.push(self.expand_word_range(cur.0, cur.1));
        // Innermost enclosing bracket pair: inner contents, then including.
        if let Some(p) = pairs
            .iter()
            .filter(|p| p.0 <= cur.0 && cur.1 <= p.1)
            .min_by_key(|p| p.1 - p.0)
        {
            candidates.push((p.0 + p.2, p.1 - p.3));
            candidates.push((p.0, p.1));
        }
        // Line span: content, then including terminators.
        let (fl, ll) = self.selection_line_span(sel);
        let content_s = self.line_start(fl).unwrap_or(0);
        let content_e = self.line_content_range(ll).map(|r| r.1).unwrap_or(0);
        let incl_e = self.line_range(ll).map(|r| r.1).unwrap_or(0);
        candidates.push((content_s, content_e));
        candidates.push((content_s, incl_e));
        // Paragraph: expand over adjacent non-blank lines.
        let is_blank = |line: usize| match self.line_content_range(line) {
            Some((s, e)) => self.slice(s, e).trim().is_empty(),
            None => true,
        };
        let mut pf = fl;
        while pf > 0 && !is_blank(pf - 1) {
            pf -= 1;
        }
        let mut pl = ll;
        while pl + 1 < self.len_lines() && !is_blank(pl + 1) {
            pl += 1;
        }
        let pcontent_e = self.line_content_range(pl).map(|r| r.1).unwrap_or(0);
        let pincl_e = self.line_range(pl).map(|r| r.1).unwrap_or(0);
        let pcontent_s = self.line_start(pf).unwrap_or(0);
        candidates.push((pcontent_s, pcontent_e));
        candidates.push((pcontent_s, pincl_e));
        // Whole document.
        candidates.push((0, self.len_bytes()));
        candidates
            .into_iter()
            .find(|c| c.0 <= cur.0 && c.1 >= cur.1 && (c.0 < cur.0 || c.1 > cur.1))
    }

    /// Grow every selection to the next enclosing unit (word → brackets →
    /// line → paragraph → file). The previous set is pushed for `shrink`.
    pub fn expand_selection(&mut self) -> bool {
        if self.selections.is_empty() {
            return false;
        }
        let pairs = self.bracket_pairs_around();
        let mut expanded = Vec::with_capacity(self.selections.len());
        let mut changed = false;
        for sel in &self.selections {
            match self.expand_one(sel, &pairs) {
                Some(c) => {
                    if c != (sel.start(), sel.end()) {
                        changed = true;
                    }
                    expanded.push(Selection::range(c.0, c.1));
                }
                None => expanded.push(*sel),
            }
        }
        if !changed {
            return false;
        }
        self.expand_stack.push(self.selections.clone());
        if self.expand_stack.len() > 32 {
            self.expand_stack.remove(0);
        }
        self.selections = normalize(expanded);
        self.reset_goals();
        true
    }

    /// Undo the last `expand_selection` step.
    pub fn shrink_selection(&mut self) -> bool {
        let Some(prev) = self.expand_stack.pop() else {
            return false;
        };
        self.selections = normalize(prev);
        self.reset_goals();
        true
    }

    // -- line transforms ---------------------------------------------------------

    /// Merged inclusive line blocks touched by the selections (adjacent
    /// blocks coalesce so transforms never double-apply to a shared line).
    fn affected_line_blocks(&self) -> Vec<(usize, usize)> {
        let mut blocks: Vec<(usize, usize)> = Vec::new();
        for sel in &self.selections {
            let (f, l) = self.selection_line_span(sel);
            if let Some(last) = blocks.last_mut() {
                if f <= last.1 + 1 {
                    last.1 = last.1.max(l);
                    continue;
                }
            }
            blocks.push((f, l));
        }
        blocks
    }

    fn block_incl_range(&self, first: usize, last: usize) -> (usize, usize) {
        let s = self.line_start(first).unwrap_or(0);
        let e = self.line_range(last).map(|r| r.1).unwrap_or(s);
        (s, e)
    }

    fn block_content_range(&self, first: usize, last: usize) -> (usize, usize) {
        let s = self.line_start(first).unwrap_or(0);
        let e = self.line_content_range(last).map(|r| r.1).unwrap_or(s);
        (s, e)
    }

    fn ends_with_terminator(&self, s: usize, e: usize) -> bool {
        e > s && matches!(self.char_at_byte(e - 1), Some('\n' | '\r'))
    }

    fn shift_offset(offset: usize, shift: isize) -> usize {
        (offset as isize + shift).max(0) as usize
    }

    fn shifted(sel: &Selection, shift: isize) -> Selection {
        Selection {
            anchor: Self::shift_offset(sel.anchor, shift),
            head: Self::shift_offset(sel.head, shift),
        }
    }

    /// Index of the block containing `line`, if any.
    fn block_of_line(blocks: &[(usize, usize)], line: usize) -> Option<usize> {
        blocks.iter().position(|&(f, l)| line >= f && line <= l)
    }

    /// Duplicate the lines touched by each selection (below the originals).
    pub fn duplicate_lines(&mut self) -> bool {
        let blocks = self.affected_line_blocks();
        if blocks.is_empty() {
            return false;
        }
        let term = self.new_line_terminator();
        let mut ranges = Vec::new();
        let mut shifts_before: Vec<isize> = Vec::with_capacity(blocks.len());
        let mut shift: isize = 0;
        for &(f, l) in &blocks {
            shifts_before.push(shift);
            let (s, e) = self.block_incl_range(f, l);
            let text = self.slice(s, e);
            let repl = if self.ends_with_terminator(s, e) {
                format!("{text}{text}")
            } else {
                format!("{text}{term}{text}")
            };
            shift += repl.len() as isize - (e - s) as isize;
            ranges.push((s, e, repl));
        }
        let after: Vec<Selection> = self
            .selections
            .iter()
            .map(|sel| {
                let (f, _) = self.selection_line_span(sel);
                let sh = Self::block_of_line(&blocks, f).map_or(0, |i| shifts_before[i]);
                Self::shifted(sel, sh)
            })
            .collect();
        self.apply_ranges_with_after(ranges, after);
        true
    }

    /// Delete the lines touched by each selection (with their terminators;
    /// deleting unterminated last lines takes the preceding terminator).
    pub fn delete_lines(&mut self) -> bool {
        let blocks = self.affected_line_blocks();
        if blocks.is_empty() {
            return false;
        }
        let mut ranges = Vec::new();
        // (delete_start, applied?) per block, for caret placement.
        let mut info: Vec<(usize, bool)> = Vec::with_capacity(blocks.len());
        let mut shift: isize = 0;
        let mut shifts_before: Vec<isize> = Vec::with_capacity(blocks.len());
        for &(f, l) in &blocks {
            shifts_before.push(shift);
            let (mut s, e) = self.block_incl_range(f, l);
            if e == self.len_bytes() && s > 0 && !self.ends_with_terminator(s, e) {
                s = self.line_content_range(f - 1).map(|r| r.1).unwrap_or(s);
            }
            let applied = s < e;
            if applied {
                shift -= (e - s) as isize;
                ranges.push((s, e, String::new()));
            }
            info.push((s, applied));
        }
        if ranges.is_empty() {
            return false;
        }
        let after: Vec<Selection> = self
            .selections
            .iter()
            .map(|sel| {
                let (f, _) = self.selection_line_span(sel);
                match Self::block_of_line(&blocks, f) {
                    Some(i) if info[i].1 => {
                        Selection::caret(Self::shift_offset(info[i].0, shifts_before[i]))
                    }
                    Some(i) => Self::shifted(sel, shifts_before[i]),
                    None => *sel,
                }
            })
            .collect();
        self.apply_ranges_with_after(ranges, after);
        true
    }

    fn move_lines(&mut self, delta: isize) -> bool {
        let blocks = self.affected_line_blocks();
        if blocks.is_empty() {
            return false;
        }
        let mut ranges = Vec::new();
        let mut own_shift: Vec<isize> = Vec::with_capacity(blocks.len());
        for &(f, l) in &blocks {
            let (s, e) = self.block_incl_range(f, l);
            // Swap *contents* with the terminator staying between the lines:
            // the block may end without a terminator (EOF), so concatenating
            // whole incl-terminator texts would glue contents together.
            let block_span_end = self.block_content_range(f, l).1;
            let block_span = self.slice(s, block_span_end);
            let (range, repl, shift) = if delta < 0 {
                if f == 0 {
                    own_shift.push(0);
                    continue;
                }
                let (ps, pe) = self.block_incl_range(f - 1, f - 1);
                let prev_content_end = self.line_content_range(f - 1).unwrap().1;
                let term = self.slice(prev_content_end, pe);
                let trailing = if self.ends_with_terminator(s, e) {
                    term.clone()
                } else {
                    String::new()
                };
                (
                    (ps, e),
                    format!(
                        "{}{}{}{}",
                        block_span,
                        term,
                        self.slice(ps, prev_content_end),
                        trailing
                    ),
                    -((pe - ps) as isize),
                )
            } else {
                if l + 1 >= self.len_lines() {
                    own_shift.push(0);
                    continue;
                }
                let (ns, ne) = self.block_incl_range(l + 1, l + 1);
                let next_content_end = self.line_content_range(l + 1).unwrap().1;
                let term = self.slice(block_span_end, e);
                let trailing = self.slice(next_content_end, ne);
                (
                    (s, ne),
                    format!(
                        "{}{}{}{}",
                        self.slice(ns, next_content_end),
                        term,
                        block_span,
                        trailing
                    ),
                    (ne - ns) as isize,
                )
            };
            if self.slice(range.0, range.1) == repl {
                own_shift.push(0);
                continue;
            }
            own_shift.push(shift);
            ranges.push((range.0, range.1, repl));
        }
        if ranges.is_empty() {
            return false;
        }
        let after: Vec<Selection> = self
            .selections
            .iter()
            .map(|sel| {
                let (f, _) = self.selection_line_span(sel);
                let sh = Self::block_of_line(&blocks, f).map_or(0, |i| own_shift[i]);
                Self::shifted(sel, sh)
            })
            .collect();
        self.apply_ranges_with_after(ranges, after);
        true
    }

    /// Move the lines touched by each selection up one line.
    pub fn move_lines_up(&mut self) -> bool {
        self.move_lines(-1)
    }

    /// Move the lines touched by each selection down one line.
    pub fn move_lines_down(&mut self) -> bool {
        self.move_lines(1)
    }

    /// Join the lines of each block into one line (single-space separated,
    /// later lines' indentation dropped).
    pub fn join_lines(&mut self) -> bool {
        let blocks = self.affected_line_blocks();
        let mut ranges = Vec::new();
        let mut info: Vec<(usize, usize, isize)> = Vec::with_capacity(blocks.len());
        let mut shift: isize = 0;
        for &(f, l) in &blocks {
            let (s, e) = self.block_content_range(f, l);
            if l == f {
                info.push((s, e - s, shift));
                continue;
            }
            let mut pieces: Vec<String> = Vec::new();
            for line in f..=l {
                let (ls, le) = self.line_content_range(line).unwrap();
                let raw = self.slice(ls, le);
                let p = raw.trim_end().to_owned();
                pieces.push(if line > f {
                    p.trim_start().to_owned()
                } else {
                    p
                });
            }
            let joined = pieces
                .iter()
                .filter(|p| !p.is_empty())
                .cloned()
                .collect::<Vec<_>>()
                .join(" ");
            let applied = self.slice(s, e) != joined;
            info.push((s, joined.len(), shift));
            if applied {
                shift += joined.len() as isize - (e - s) as isize;
                ranges.push((s, e, joined));
            }
        }
        if ranges.is_empty() {
            return false;
        }
        let after: Vec<Selection> = self
            .selections
            .iter()
            .map(|sel| {
                let (f, _) = self.selection_line_span(sel);
                match Self::block_of_line(&blocks, f) {
                    Some(i) => {
                        let (bs, blen, bshift) = info[i];
                        let map = |o: usize| {
                            Self::shift_offset(bs, bshift) + o.saturating_sub(bs).min(blen)
                        };
                        Selection {
                            anchor: map(sel.anchor),
                            head: map(sel.head),
                        }
                    }
                    None => *sel,
                }
            })
            .collect();
        self.apply_ranges_with_after(ranges, after);
        true
    }

    /// Sort the lines of each block (by content, terminators preserved).
    pub fn sort_lines(&mut self) -> bool {
        let blocks = self.affected_line_blocks();
        let term = self.new_line_terminator();
        let mut ranges = Vec::new();
        let mut shifts_before: Vec<isize> = Vec::with_capacity(blocks.len());
        let mut shift: isize = 0;
        for &(f, l) in &blocks {
            shifts_before.push(shift);
            if l == f {
                continue;
            }
            let (s, e) = self.block_incl_range(f, l);
            let ends_term = self.ends_with_terminator(s, e);
            let mut contents: Vec<String> = (f..=l)
                .map(|line| {
                    let (ls, le) = self.line_content_range(line).unwrap();
                    self.slice(ls, le)
                })
                .collect();
            contents.sort();
            let mut repl = String::new();
            for (i, c) in contents.iter().enumerate() {
                repl.push_str(c);
                if i + 1 < contents.len() || ends_term {
                    repl.push_str(term);
                }
            }
            if self.slice(s, e) != repl {
                shift += repl.len() as isize - (e - s) as isize;
                ranges.push((s, e, repl));
            }
        }
        if ranges.is_empty() {
            return false;
        }
        let after: Vec<Selection> = self
            .selections
            .iter()
            .map(|sel| {
                let (f, _) = self.selection_line_span(sel);
                let sh = Self::block_of_line(&blocks, f).map_or(0, |i| shifts_before[i]);
                Self::shifted(sel, sh)
            })
            .collect();
        self.apply_ranges_with_after(ranges, after);
        true
    }

    /// Change the case of each selection's text (carets are unaffected).
    pub fn transform_selection_case(&mut self, mode: CaseTransform) -> bool {
        let mut ranges = Vec::new();
        let mut after: Vec<Selection> = Vec::with_capacity(self.selections.len());
        let mut shift: isize = 0;
        for sel in self.selections.clone() {
            if sel.is_caret() {
                after.push(Self::shifted(&sel, shift));
                continue;
            }
            let text = self.slice(sel.start(), sel.end());
            let new = transform_case_text(&text, mode);
            let ns = Self::shift_offset(sel.start(), shift);
            after.push(Selection::range(ns, ns + new.len()));
            if new != text {
                shift += new.len() as isize - (sel.end() - sel.start()) as isize;
                ranges.push((sel.start(), sel.end(), new));
            }
        }
        if ranges.is_empty() {
            return false;
        }
        self.apply_ranges_with_after(ranges, after);
        true
    }

    // -- undo / redo ----------------------------------------------------------

    pub fn undo(&mut self) -> bool {
        match self.undo_tree.step_back() {
            Some((edit, sel)) => {
                self.apply_group(&edit, false);
                self.selections = sel;
                self.reset_goals();
                self.clear_expand_stack();
                true
            }
            None => {
                self.reset_goals();
                self.clear_expand_stack();
                false
            }
        }
    }

    pub fn redo(&mut self) -> bool {
        match self.undo_tree.step_forward() {
            Some((edit, sel)) => {
                self.apply_group(&edit, true);
                self.selections = sel;
                self.reset_goals();
                self.clear_expand_stack();
                true
            }
            None => {
                self.reset_goals();
                self.clear_expand_stack();
                false
            }
        }
    }

    pub fn can_undo(&self) -> bool {
        self.undo_tree.can_undo()
    }
    pub fn can_redo(&self) -> bool {
        self.undo_tree.can_redo()
    }
    /// Number of redo branches at the current undo point (>1 means the
    /// undone work forked; redo follows the most recent branch).
    pub fn branch_count(&self) -> usize {
        self.undo_tree.branch_count()
    }
}

impl Default for Buffer {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pointer_word_selection_preserves_unicode_words_and_graphemes() {
        let buffer = Buffer::from_text("one tiếng, 👋🏽\r\nlast");
        let text = buffer.text();
        for (hit, expected) in [("ế", "tiếng"), (",", ","), ("🏽", "👋🏽"), ("ast", "last")]
        {
            let selection = buffer.selection_at_word(text.find(hit).unwrap());
            assert_eq!(buffer.slice(selection.start(), selection.end()), expected);
        }
        assert!(buffer
            .selection_at_word(text.find('\r').unwrap())
            .is_caret());
    }

    #[test]
    fn comment_toggle_and_pair_wrapping_are_individually_undoable() {
        let mut b = Buffer::from_text("  one\r\n  two");
        b.set_selection(b.len_bytes(), 0);
        assert!(b.toggle_line_comments("//"));
        assert_eq!(b.text(), "  // one\r\n  // two");
        assert!(b.toggle_line_comments("//"));
        assert_eq!(b.text(), "  one\r\n  two");
        assert!(b.undo());
        assert_eq!(b.text(), "  // one\r\n  // two");
        assert!(b.undo());
        assert_eq!(b.selections()[0].anchor, b.len_bytes());

        let mut b = Buffer::from_text("é and β");
        b.set_selections(vec![Selection::caret(0), Selection { anchor: 9, head: 7 }]);
        b.surround_selections('(', ')');
        assert_eq!(b.text(), "()é and (β)");
        assert_eq!(
            b.selections(),
            &[
                Selection::caret(1),
                Selection {
                    anchor: 12,
                    head: 10
                }
            ]
        );
        assert!(b.undo());
        assert_eq!(b.text(), "é and β");
    }

    #[test]
    fn indent_and_unindent_preserve_a_backward_selection() {
        let mut buffer = Buffer::from_text("one\ntwo");
        let backward = Selection { anchor: 7, head: 0 };
        buffer.set_selection(backward.anchor, backward.head);

        assert!(buffer.indent_lines(false));
        assert_eq!(buffer.text(), "\tone\n\ttwo");
        assert_eq!(buffer.selections(), &[Selection { anchor: 9, head: 1 }]);

        assert!(buffer.indent_lines(true));
        assert_eq!(buffer.text(), "one\ntwo");
        assert_eq!(buffer.selections(), &[backward]);
        assert!(buffer.undo());
        assert_eq!(buffer.text(), "\tone\n\ttwo");
    }

    #[test]
    fn preserves_indentation_selections_and_saved_revision_through_undo() {
        let mut b = Buffer::from_text("    α\r\n\tb");
        let original = b.revision();
        b.set_selection(0, b.len_bytes());
        assert!(b.indent_lines(true));
        assert_eq!(b.text(), "α\r\nb");
        let clean_indent = b.revision();
        assert_ne!(original, clean_indent);
        assert!(b.undo());
        assert_eq!(b.revision(), original);
        assert!(b.redo());
        assert_eq!(b.revision(), clean_indent);
        assert!(b.undo());
        b.set_selections(vec![Selection::caret(6), Selection::caret(b.len_bytes())]);
        b.insert_indented_newline();
        assert_eq!(b.text(), "    α\r\n    \r\n\tb\r\n\t");
        assert!(b.undo());
        assert_eq!(b.text(), "    α\r\n\tb");
    }

    #[test]
    fn line_index_lf_crlf_cr_and_trailing_newline() {
        let b = Buffer::from_text("a\nbb\nccc");
        assert_eq!(b.len_lines(), 3);
        assert_eq!(b.line_start(1), Some(2));
        assert_eq!(b.line_range(2), Some((5, 8)));
        assert_eq!(b.line_ending(), LineEnding::Lf);

        let b = Buffer::from_text("a\r\nbb\r\n");
        assert_eq!(b.len_lines(), 3); // trailing empty line
        assert_eq!(b.line_start(2), Some(7));
        assert_eq!(b.line_content_range(0), Some((0, 1)));
        assert_eq!(b.line_ending(), LineEnding::Crlf);
        assert_eq!(b.new_line_terminator(), "\r\n");

        let b = Buffer::from_text("a\rb");
        assert_eq!(b.len_lines(), 2);
        assert_eq!(b.line_start(1), Some(2));

        assert_eq!(Buffer::from_text("").len_lines(), 1);
        assert_eq!(Buffer::from_text("\n").len_lines(), 2);
    }

    #[test]
    fn line_index_updates_on_edits() {
        let mut b = Buffer::from_text("one\ntwo\nthree\n");
        // Delete "two\n" via range replace.
        b.replace_range(4, 8, "");
        assert_eq!(b.text(), "one\nthree\n");
        assert_eq!(b.len_lines(), 3);
        assert_eq!(b.line_start(1), Some(4));

        // Insert lines at EOF after trailing newline.
        b.set_selection(b.len_bytes(), b.len_bytes());
        b.insert_str("four\nfive");
        assert_eq!(b.text(), "one\nthree\nfour\nfive");
        assert_eq!(b.line_start(3), Some(15));
        assert_eq!(b.line_of_offset(15), 3);
        assert_eq!(b.line_of_offset(14), 2); // the '\n' belongs to line 2

        // Undo restores index too.
        assert!(b.undo());
        assert_eq!(b.text(), "one\nthree\n");
        assert_eq!(b.len_lines(), 3);
        assert!(b.redo());
        assert_eq!(b.len_lines(), 4);
    }

    #[test]
    fn grapheme_movement_and_delete() {
        // e + combining acute = one grapheme; ZWJ family = one grapheme.
        let mut b = Buffer::from_text("e\u{301}\u{1f468}\u{200d}\u{1f469}\u{200d}\u{1f467}!");
        assert_eq!(b.next_grapheme_boundary(0), 3); // "é" = 1 + 2 bytes
        assert_eq!(b.next_grapheme_boundary(3), 21); // whole ZWJ family = 18 bytes
        b.set_selection(b.len_bytes(), b.len_bytes());
        b.delete_backward(); // removes '!'
        b.delete_backward(); // removes whole ZWJ family
        assert_eq!(b.text(), "e\u{301}");
        b.delete_backward(); // removes e+combining as one grapheme
        assert_eq!(b.text(), "");
    }

    #[test]
    fn multi_cursor_insert_and_delete() {
        let mut b = Buffer::from_text("a b c");
        b.set_selections(vec![
            Selection::caret(0),
            Selection::caret(2),
            Selection::caret(4),
        ]);
        b.insert_str(">");
        assert_eq!(b.text(), ">a >b >c");
        assert_eq!(b.selections.len(), 3);
        assert_eq!(b.selections[1].head, 4);
        assert!(b.undo());
        assert_eq!(b.text(), "a b c");

        b.redo();
        b.delete_backward(); // each caret eats the '>' before it
        assert_eq!(b.text(), "a b c");
    }

    #[test]
    fn undo_branching_keeps_both_branches() {
        let mut b = Buffer::from_text("");
        b.insert_str("A");
        b.insert_str("B");
        assert_eq!(b.text(), "AB");
        assert!(b.undo());
        assert_eq!(b.text(), "A");
        b.insert_str("C"); // new branch
        assert_eq!(b.text(), "AC");
        assert!(b.undo());
        assert_eq!(b.text(), "A");
        assert_eq!(b.branch_count(), 2); // B-branch and C-branch both exist
        assert!(b.redo()); // follows most recent (C)
        assert_eq!(b.text(), "AC");
        assert!(b.undo());
        assert!(b.undo());
        assert_eq!(b.text(), "");
        assert!(!b.can_undo());
        assert!(b.redo());
        assert_eq!(b.text(), "A");
    }

    #[test]
    fn crlf_round_trip_via_save_and_load() {
        let dir = std::env::temp_dir().join(format!("nib-core-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("crlf.txt");
        std::fs::write(&path, b"one\r\ntwo\r\nthree").unwrap();
        let mut b = Buffer::open_path(&path).unwrap();
        assert_eq!(b.line_ending(), LineEnding::Crlf);
        b.save_path(&path).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"one\r\ntwo\r\nthree");

        // Edit + save preserves CRLF of untouched lines.
        b.set_selection(0, 0);
        b.insert_str("zero");
        b.save_path(&path).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"zeroone\r\ntwo\r\nthree");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn line_col_round_trip_and_clamping() {
        let b = Buffer::from_text("abcd\nxy\nlonger line");
        assert_eq!(b.line_col_to_offset(1, 99), 7); // clamped to "xy" end (5+2)
        assert_eq!(b.offset_to_line_col(7), (1, 2));
        assert_eq!(b.offset_to_line_col(4), (0, 4)); // at '\n'
        assert_eq!(b.line_col_to_offset(0, 4), 4);
    }

    #[test]
    fn version_and_dirty_line_tracking() {
        let mut b = Buffer::from_text("one\ntwo\nthree\n");
        assert_eq!(b.version(), 0);
        assert_eq!(b.take_dirty_from_line(), None);
        b.replace_range(8, 13, "3"); // edit on line 2
        assert!(b.version() > 0);
        assert_eq!(b.take_dirty_from_line(), Some(2));
        assert_eq!(b.take_dirty_from_line(), None);
        // Edit on line 0 then undo: dirty reports line 0 both times.
        b.replace_range(0, 3, "ONE");
        assert_eq!(b.take_dirty_from_line(), Some(0));
        assert!(b.undo());
        assert_eq!(b.take_dirty_from_line(), Some(0));
    }

    #[test]
    fn home_and_end() {
        let mut b = Buffer::from_text("abcd\nef\n");
        b.set_selection(6, 6); // line 1 ("ef"), col 1
        b.move_to_line_end(false);
        assert_eq!(b.selections[0].head, 7);
        b.move_to_line_start(true);
        assert_eq!(b.selections[0], Selection { anchor: 7, head: 5 });
    }

    #[test]
    fn move_up_down_extend() {
        let mut b = Buffer::from_text("abcd\nef\ngh");
        b.set_selection(1, 1);
        b.move_down(true);
        assert_eq!(b.selections[0], Selection { anchor: 1, head: 6 }); // line1 col1
        b.move_down(false);
        assert_eq!(b.selections[0], Selection::caret(9)); // line2 "gh" starts at 8, col 1
    }

    #[test]
    fn goal_column_survives_short_lines() {
        let mut b = Buffer::from_text("abcd\nxy\nlonger line");
        b.set_selection(3, 3); // line 0, col 3
        b.move_down(false); // line 1 clamped to col 2
        assert_eq!(b.selections[0], Selection::caret(7));
        b.move_down(false); // goal col 3 restored on line 2 (starts at 8)
        assert_eq!(b.selections[0], Selection::caret(11));
        b.move_up(false);
        assert_eq!(b.selections[0], Selection::caret(7));
        // Horizontal move resets the goal.
        b.move_left(false); // col 1 on line 1
        b.move_down(false);
        assert_eq!(b.selections[0], Selection::caret(9)); // line 2 col 1
    }

    #[test]
    fn add_cursor_above_below_uses_goal_column() {
        let mut b = Buffer::from_text("aa\nbbbb\ncc\ndddd");
        b.set_selection(6, 6); // line 1 ("bbbb"), col 3
        assert!(b.add_cursor_below()); // line 2 "cc" clamped to col 2
        assert_eq!(b.selections.len(), 2);
        assert_eq!(b.selections[1], Selection::caret(10));
        assert!(b.add_cursor_below()); // goal col 3 on line 3
        assert_eq!(b.selections.len(), 3);
        assert_eq!(b.selections[2], Selection::caret(14));
        assert!(b.add_cursor_above()); // topmost line 1 -> line 0 col 2
        assert_eq!(b.selections.len(), 4);
        assert_eq!(b.selections[0], Selection::caret(2));
        b.insert_str("X");
        assert_eq!(b.text(), "aaX\nbbbXb\nccX\ndddXd");
        assert!(b.undo());
        assert_eq!(b.text(), "aa\nbbbb\ncc\ndddd");
    }

    #[test]
    fn add_cursor_at_edges_is_noop() {
        let mut b = Buffer::from_text("one\ntwo");
        b.set_selection(0, 0);
        assert!(!b.add_cursor_above());
        b.set_selection(b.len_bytes(), b.len_bytes());
        assert!(!b.add_cursor_below());
    }

    #[test]
    fn column_selection() {
        let mut b = Buffer::from_text("abcd\nxy\nwxyz");
        b.add_cursors_in_column(1, 11); // line0 col1 .. line2 col3
        assert_eq!(b.selections.len(), 3);
        b.insert_str("-");
        assert_eq!(b.text(), "a-d\nx-\nw-z");
    }

    #[test]
    fn occurrence_select_next_skip_all_and_rename() {
        let mut b = Buffer::from_text("foo bar foo baz foo");
        b.set_selection(1, 1); // caret inside first "foo"
        assert!(b.select_next_occurrence()); // selects the word at caret
        assert_eq!(b.selections, &[Selection::range(0, 3)]);
        assert!(b.select_next_occurrence());
        assert!(b.select_next_occurrence());
        assert_eq!(b.selections.len(), 3);
        assert_eq!(b.selections[2], Selection::range(16, 19));
        // The 3A gate, core level: rename all, one undo restores all.
        b.insert_str("qux");
        assert_eq!(b.text(), "qux bar qux baz qux");
        assert!(b.undo());
        assert_eq!(b.text(), "foo bar foo baz foo");

        // Skip replaces the last occurrence with the following one.
        b.set_selection(1, 1);
        assert!(b.select_next_occurrence());
        assert!(b.select_next_occurrence());
        assert!(b.skip_occurrence());
        assert_eq!(
            b.selections,
            &[Selection::range(0, 3), Selection::range(16, 19)]
        );

        // Select all, then next wraps to the first (already selected) -> false.
        assert!(b.select_all_occurrences());
        assert_eq!(b.selections.len(), 3);
        assert!(!b.select_next_occurrence());

        // Wrap-around from the last occurrence selects the first.
        let mut b = Buffer::from_text("foo bar foo");
        b.set_selection(8, 11);
        assert!(b.select_next_occurrence());
        assert_eq!(b.selections.len(), 2);
        assert_eq!(b.selections[0], Selection::range(0, 3));

        // Word chars include '_' and digits: "foo_1" is one word.
        let mut b = Buffer::from_text("foo_1 foo");
        b.set_selection(0, 0);
        assert!(b.select_next_occurrence());
        assert_eq!(b.selections, &[Selection::range(0, 5)]);

        // No word at caret -> no-op (second space: neither neighbour is a word char).
        let mut b = Buffer::from_text("a  b");
        b.set_selection(2, 2);
        assert!(!b.select_next_occurrence());
    }

    #[test]
    fn expand_and_shrink_selection() {
        let mut b = Buffer::from_text("let x = (a + b);");
        b.set_selection(9, 9); // caret on 'a'
        assert!(b.expand_selection()); // word
        assert_eq!(b.selections, &[Selection::range(9, 10)]);
        assert!(b.expand_selection()); // bracket inner
        assert_eq!(b.selections, &[Selection::range(9, 14)]);
        assert!(b.expand_selection()); // bracket incl.
        assert_eq!(b.selections, &[Selection::range(8, 15)]);
        assert!(b.expand_selection()); // line content
        assert_eq!(b.selections, &[Selection::range(0, 16)]);
        assert!(!b.expand_selection()); // already whole buffer
        assert!(b.shrink_selection());
        assert_eq!(b.selections, &[Selection::range(8, 15)]);
        assert!(b.shrink_selection());
        assert_eq!(b.selections, &[Selection::range(9, 14)]);

        // Paragraph expansion stops at blank lines.
        let mut b = Buffer::from_text("one\ntwo\n\nthree\nfour");
        b.set_selection(1, 1);
        assert!(b.expand_selection()); // word "one"
        assert!(b.expand_selection()); // whole line incl. terminator
        assert_eq!(b.selections, &[Selection::range(0, 4)]);
        assert!(b.expand_selection()); // paragraph "one\ntwo"
        assert_eq!(b.selections, &[Selection::range(0, 7)]);
    }

    #[test]
    fn duplicate_and_delete_lines() {
        let mut b = Buffer::from_text("one\ntwo\nthree");
        b.set_selection(5, 5); // line 1
        assert!(b.duplicate_lines());
        assert_eq!(b.text(), "one\ntwo\ntwo\nthree");
        assert!(b.undo());

        b.set_selection(b.len_bytes(), b.len_bytes()); // last line, no terminator
        assert!(b.duplicate_lines());
        assert_eq!(b.text(), "one\ntwo\nthree\nthree");

        let mut b = Buffer::from_text("one\ntwo\nthree");
        b.set_selection(5, 5);
        assert!(b.delete_lines());
        assert_eq!(b.text(), "one\nthree");
        assert_eq!(b.selections, &[Selection::caret(4)]);

        let mut b = Buffer::from_text("one\ntwo\nthree");
        b.set_selection(b.len_bytes(), b.len_bytes());
        assert!(b.delete_lines()); // preceding terminator goes too
        assert_eq!(b.text(), "one\ntwo");

        let mut b = Buffer::from_text("a\r\nb");
        b.set_selection(3, 3); // line 1 in CRLF file
        assert!(b.duplicate_lines());
        assert_eq!(b.text(), "a\r\nb\r\nb");

        let mut b = Buffer::from_text("a\r\nb\r\n");
        b.set_selection(3, 3);
        assert!(b.delete_lines());
        assert_eq!(b.text(), "a\r\n");
    }

    #[test]
    fn move_lines_up_down() {
        let mut b = Buffer::from_text("one\ntwo\nthree");
        b.set_selection(10, 10); // line 2, col 2
        assert!(b.move_lines_up());
        assert_eq!(b.text(), "one\nthree\ntwo");
        assert_eq!(b.selections, &[Selection::caret(6)]); // travelled with "three"
        assert!(b.undo());
        assert_eq!(b.text(), "one\ntwo\nthree");

        b.set_selection(1, 1); // line 0
        assert!(!b.move_lines_up());
        assert!(b.move_lines_down());
        assert_eq!(b.text(), "two\none\nthree");
        assert_eq!(b.selections, &[Selection::caret(5)]); // travelled with "one"

        b.set_selection(b.len_bytes(), b.len_bytes());
        assert!(!b.move_lines_down());
    }

    #[test]
    fn join_and_sort_lines() {
        let mut b = Buffer::from_text("one\n  two  \nthree");
        b.set_selection(0, 11); // lines 0..=1
        assert!(b.join_lines());
        assert_eq!(b.text(), "one two\nthree");

        let mut b = Buffer::from_text("pear\nkiwi\napple");
        b.set_selection(0, b.len_bytes());
        assert!(b.sort_lines());
        assert_eq!(b.text(), "apple\nkiwi\npear");
        assert!(!b.sort_lines()); // already sorted
        assert!(b.undo());
        assert_eq!(b.text(), "pear\nkiwi\napple");

        // Selection-scoped sort leaves other lines alone.
        let mut b = Buffer::from_text("pear\nkiwi\napple");
        b.set_selection(5, b.len_bytes()); // lines 1..=2
        assert!(b.sort_lines());
        assert_eq!(b.text(), "pear\napple\nkiwi");
    }

    #[test]
    fn find_in_line_and_replace_matches() {
        use crate::search::{Matcher, SearchOptions};
        let mut b = Buffer::from_text("foo bar\nFOO baz\nfoo");
        let opts = SearchOptions {
            case_sensitive: true,
            whole_word: true,
            regex: false,
        };
        let m = Matcher::new("foo", opts).unwrap();
        let found = b.find_matches(&m);
        // Case-sensitive: the uppercase FOO line is not a match.
        assert_eq!(
            found,
            vec![Match { start: 0, end: 3 }, Match { start: 16, end: 19 }]
        );
        assert_eq!(b.count_matches(&m), 2);

        // Replace all as one undo group.
        let edits: Vec<(usize, usize, String)> = found
            .iter()
            .map(|m| (m.start, m.end, "qux".to_string()))
            .collect();
        assert_eq!(b.replace_matches(edits), 2);
        assert_eq!(b.text(), "qux bar\nFOO baz\nqux");
        assert!(b.undo());
        assert_eq!(b.text(), "foo bar\nFOO baz\nfoo");
        assert!(b.redo());
        assert_eq!(b.text(), "qux bar\nFOO baz\nqux");

        // CRLF file: matches never include the terminator.
        let b = Buffer::from_text("foo\r\nbar foo\r\n");
        let found = b.find_matches(&m);
        assert_eq!(
            found,
            vec![Match { start: 0, end: 3 }, Match { start: 9, end: 12 }]
        );

        // Case-insensitive via the search matcher.
        let ci = SearchOptions {
            case_sensitive: false,
            whole_word: false,
            regex: false,
        };
        let m = Matcher::new("foo", ci).unwrap();
        assert_eq!(b.count_matches(&m), 2);
    }

    #[test]
    fn bulk_replace_keeps_line_index_and_undo() {
        use crate::search::Matcher;
        // > BULK_EDIT_THRESHOLD matches so the rebuild path runs.
        let mut src = String::new();
        for i in 0..200 {
            src.push_str(&format!("line {i} alpha beta\n"));
        }
        let mut b = Buffer::from_text(&src);
        let m = Matcher::new("alpha", Default::default()).unwrap();
        let found = b.find_matches(&m);
        assert_eq!(found.len(), 200);
        let edits: Vec<(usize, usize, String)> = found
            .iter()
            .map(|m| (m.start, m.end, "ALPHA".to_string()))
            .collect();
        assert_eq!(b.replace_matches(edits), 200);
        assert_eq!(b.text().matches("ALPHA").count(), 200);
        assert_eq!(b.len_lines(), 201);
        // Line index rebuilt consistently: every line start still points at
        // the start of its line, and offsets round-trip.
        for line in 0..b.len_lines() {
            let start = b.line_start(line).unwrap();
            assert_eq!(b.line_of_offset(start), line);
        }
        assert!(b.undo());
        assert_eq!(b.text(), src);
        assert_eq!(b.text().matches("alpha").count(), 200);
        assert!(b.redo());
        assert_eq!(b.text().matches("ALPHA").count(), 200);
    }

    #[test]
    fn transform_case_variants() {
        let mut b = Buffer::from_text("hello World foo1bar");
        b.set_selection(0, b.len_bytes());
        assert!(b.transform_selection_case(CaseTransform::Title));
        assert_eq!(b.text(), "Hello World Foo1bar");
        assert_eq!(b.selections, &[Selection::range(0, 19)]);

        assert!(b.transform_selection_case(CaseTransform::Upper));
        assert_eq!(b.text(), "HELLO WORLD FOO1BAR");
        assert!(b.transform_selection_case(CaseTransform::Lower));
        assert_eq!(b.text(), "hello world foo1bar");

        // Unicode uppercase can change byte length; selection follows.
        let mut b = Buffer::from_text("abß");
        b.set_selection(0, b.len_bytes());
        assert!(b.transform_selection_case(CaseTransform::Upper));
        assert_eq!(b.text(), "ABSS");
        assert_eq!(b.selections, &[Selection::range(0, 4)]);

        // Bare carets are unaffected.
        let mut b = Buffer::from_text("abc");
        b.set_selection(1, 1);
        assert!(!b.transform_selection_case(CaseTransform::Upper));
    }
}
