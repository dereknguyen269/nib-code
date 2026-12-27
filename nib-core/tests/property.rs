//! Random edit sequences checked against a naive model after every step.
//! Model text is ASCII-only, so grapheme == char == byte there; grapheme
//! behaviour is covered by dedicated unit tests.

use nib_core::{Buffer, Selection};
use proptest::prelude::*;

#[derive(Clone, Debug)]
enum Op {
    Insert(&'static str),
    DeleteBackward,
    DeleteForward,
    DeleteSelection,
    MoveLeft(bool),
    MoveRight(bool),
    MoveUp(bool),
    MoveDown(bool),
    SetSelection(usize, usize),
    Undo,
    Redo,
}

struct Node {
    parent: Option<usize>,
    last_child: Option<usize>,
    text: String,
    sel_before: (usize, usize),
    sel_after: (usize, usize),
}

struct Model {
    nodes: Vec<Node>,
    cur: usize,
    /// Live selection; selection-only ops change this without touching
    /// history snapshots (movement after an edit must not corrupt redo).
    sel: (usize, usize),
    /// Desired column remembered across vertical moves (mirrors core).
    goal: Option<usize>,
}

impl Model {
    fn new(text: String) -> Self {
        Self {
            nodes: vec![Node {
                parent: None,
                last_child: None,
                text,
                sel_before: (0, 0),
                sel_after: (0, 0),
            }],
            cur: 0,
            sel: (0, 0),
            goal: None,
        }
    }
    fn text(&self) -> &str {
        &self.nodes[self.cur].text
    }
    fn sel(&self) -> (usize, usize) {
        self.sel
    }
    /// Apply a mutation closure to a copy of the current state; record a new
    /// tree node iff the state actually changed (mirrors core no-op elision).
    fn edit<F: FnMut(&mut String, &mut (usize, usize))>(&mut self, mut f: F) {
        let mut text = self.nodes[self.cur].text.clone();
        let mut sel = self.sel;
        f(&mut text, &mut sel);
        if text == self.nodes[self.cur].text && sel == self.sel {
            return;
        }
        let id = self.nodes.len();
        self.nodes.push(Node {
            parent: Some(self.cur),
            last_child: None,
            text,
            sel_before: self.sel,
            sel_after: sel,
        });
        self.nodes[self.cur].last_child = Some(id);
        self.cur = id;
        self.sel = sel;
    }

    fn undo(&mut self) {
        if let Some(p) = self.nodes[self.cur].parent {
            self.sel = self.nodes[self.cur].sel_before;
            self.cur = p;
        }
    }
    fn redo(&mut self) {
        if let Some(c) = self.nodes[self.cur].last_child {
            self.sel = self.nodes[c].sel_after;
            self.cur = c;
        }
    }
}

fn line_starts(text: &str) -> Vec<usize> {
    let mut v = vec![0];
    for (i, b) in text.bytes().enumerate() {
        if b == b'\n' {
            v.push(i + 1);
        }
    }
    v
}

fn model_line_col(text: &str, offset: usize) -> (usize, usize) {
    let starts = line_starts(text);
    let line = starts.partition_point(|&s| s <= offset) - 1;
    (line, offset - starts[line])
}

fn model_offset_line_col(text: &str, line: usize, col: usize) -> usize {
    let starts = line_starts(text);
    let line = line.min(starts.len() - 1);
    let start = starts[line];
    let content_end = if line + 1 < starts.len() {
        starts[line + 1] - 1
    } else {
        text.len()
    };
    (start + col).min(content_end)
}

fn apply(buf: &mut Buffer, model: &mut Model, op: &Op) {
    if !matches!(op, Op::MoveUp(_) | Op::MoveDown(_)) {
        model.goal = None; // mirrors core: vertical moves are the only goal keepers
    }
    match op {
        Op::Insert(s) => {
            buf.insert_str(s);
            model.edit(|text, sel| {
                let (a, h) = *sel;
                let (lo, hi) = (a.min(h), a.max(h));
                text.replace_range(lo..hi, s);
                *sel = (lo + s.len(), lo + s.len());
            });
        }
        Op::DeleteBackward => {
            buf.delete_backward();
            model.edit(|text, sel| {
                let (a, h) = *sel;
                let (lo, hi) = if a == h {
                    (h.saturating_sub(1), h)
                } else {
                    (a.min(h), a.max(h))
                };
                text.replace_range(lo..hi, "");
                *sel = (lo, lo);
            });
        }
        Op::DeleteForward => {
            buf.delete_forward();
            model.edit(|text, sel| {
                let (a, h) = *sel;
                let (lo, hi) = if a == h {
                    (h, (h + 1).min(text.len()))
                } else {
                    (a.min(h), a.max(h))
                };
                text.replace_range(lo..hi, "");
                *sel = (lo, lo);
            });
        }
        Op::DeleteSelection => {
            buf.delete_selection();
            model.edit(|text, sel| {
                let (a, h) = *sel;
                let lo = a.min(h);
                text.replace_range(lo..a.max(h), "");
                *sel = (lo, lo);
            });
        }
        Op::MoveLeft(extend) => {
            buf.move_left(*extend);
            let (a, h) = model.sel();
            let nsel = if *extend {
                (a, h.saturating_sub(1))
            } else if a == h {
                (h.saturating_sub(1), h.saturating_sub(1))
            } else {
                (a.min(h), a.min(h))
            };
            model.sel = nsel;
        }
        Op::MoveRight(extend) => {
            buf.move_right(*extend);
            let (a, h) = model.sel();
            let len = model.text().len();
            let nsel = if *extend {
                (a, (h + 1).min(len))
            } else if a == h {
                ((h + 1).min(len), (h + 1).min(len))
            } else {
                (a.max(h), a.max(h))
            };
            model.sel = nsel;
        }
        Op::MoveUp(extend) => {
            buf.move_up(*extend);
            move_vertical_model(model, -1, *extend);
        }
        Op::MoveDown(extend) => {
            buf.move_down(*extend);
            move_vertical_model(model, 1, *extend);
        }
        Op::SetSelection(a, h) => {
            let len = buf.len_bytes();
            let (a, h) = (a % (len + 1), h % (len + 1));
            buf.set_selection(a, h);
            model.sel = (a, h);
        }
        Op::Undo => {
            buf.undo();
            model.undo();
        }
        Op::Redo => {
            buf.redo();
            model.redo();
        }
    }
}

fn move_vertical_model(model: &mut Model, delta: isize, extend: bool) {
    let (a, h) = model.sel();
    let text = model.text().to_owned();
    let (line, col) = model_line_col(&text, h);
    let desired = model.goal.unwrap_or(col);
    model.goal = Some(desired);
    let starts = line_starts(&text);
    let target = (line as isize + delta).clamp(0, starts.len() as isize - 1) as usize;
    let head = model_offset_line_col(&text, target, desired);
    model.sel = if extend { (a, head) } else { (head, head) };
}

fn check(buf: &Buffer, model: &Model) {
    assert_eq!(buf.text(), model.text(), "text diverged");
    let (a, h) = model.sel();
    assert_eq!(
        buf.selections(),
        &[Selection { anchor: a, head: h }],
        "selection diverged"
    );
    let text = model.text();
    assert_eq!(
        buf.len_lines(),
        text.matches('\n').count() + 1,
        "line count"
    );
    for pos in 0..=text.len() {
        let (line, col) = model_line_col(text, pos);
        assert_eq!(buf.line_of_offset(pos), line, "line_of_offset({pos})");
        assert_eq!(
            buf.offset_to_line_col(pos),
            (line, col),
            "offset_to_line_col({pos})"
        );
    }
}

fn op_strategy() -> impl Strategy<Value = Op> {
    prop_oneof![
        "[abc]".prop_map(|_| Op::Insert("x")),
        Just(Op::Insert("hello")),
        Just(Op::Insert("\n")),
        Just(Op::Insert("a b\nzz")),
        Just(Op::Insert("")),
        Just(Op::DeleteBackward),
        Just(Op::DeleteForward),
        Just(Op::DeleteSelection),
        Just(Op::MoveLeft(false)),
        Just(Op::MoveLeft(true)),
        Just(Op::MoveRight(false)),
        Just(Op::MoveRight(true)),
        Just(Op::MoveUp(false)),
        Just(Op::MoveUp(true)),
        Just(Op::MoveDown(false)),
        Just(Op::MoveDown(true)),
        (0..1000usize, 0..1000usize).prop_map(|(a, h)| Op::SetSelection(a, h)),
        Just(Op::Undo),
        Just(Op::Redo),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(128))]

    #[test]
    fn random_edit_sequences_match_model(
        initial in prop::collection::vec(
            prop_oneof![Just("a"), Just("b"), Just(" "), Just("\n"), Just("xy")], 0..16),
        ops in prop::collection::vec(op_strategy(), 0..160),
    ) {
        let initial: String = initial.concat();
        let mut buf = Buffer::from_text(&initial);
        let mut model = Model::new(initial);
        check(&buf, &model);
        for op in &ops {
            apply(&mut buf, &mut model, op);
            check(&buf, &model);
        }
    }
}

// -- Phase 3A ops: invariant-only coverage -----------------------------------
// Exact semantics for these commands are unit-tested in nib-core; here we
// interleave them randomly with edits/undo and assert the buffer invariants
// (normalized selections, char boundaries, line-index consistency) hold.

#[derive(Clone, Debug)]
enum NewOp {
    AddAbove,
    AddBelow,
    Column(usize, usize),
    NextOccurrence,
    SkipOccurrence,
    AllOccurrences,
    Expand,
    Shrink,
    DuplicateLines,
    DeleteLines,
    MoveLinesUp,
    MoveLinesDown,
    JoinLines,
    SortLines,
    CaseUpper,
    CaseLower,
    CaseTitle,
    EditInsert(usize),
    DeleteBackward,
    Undo,
    Redo,
}

fn check_invariants(buf: &Buffer) {
    let sels = buf.selections();
    assert!(!sels.is_empty(), "selections never empty");
    let mut prev_end: Option<usize> = None;
    for s in sels {
        assert!(s.anchor <= buf.len_bytes() && s.head <= buf.len_bytes());
        assert!(buf.is_char_boundary(s.anchor) && buf.is_char_boundary(s.head));
        if let Some(pe) = prev_end {
            assert!(
                s.start() >= pe,
                "selections sorted/non-overlapping: {sels:?}"
            );
        }
        prev_end = Some(s.end());
    }
    let text = buf.text();
    assert_eq!(
        buf.len_lines(),
        text.matches('\n').count() + 1,
        "line index"
    );
}

fn apply_new(buf: &mut Buffer, op: &NewOp) {
    match op {
        NewOp::AddAbove => {
            buf.add_cursor_above();
        }
        NewOp::AddBelow => {
            buf.add_cursor_below();
        }
        NewOp::Column(a, h) => {
            let len = buf.len_bytes() + 1;
            buf.add_cursors_in_column(a % len, h % len);
        }
        NewOp::NextOccurrence => {
            buf.select_next_occurrence();
        }
        NewOp::SkipOccurrence => {
            buf.skip_occurrence();
        }
        NewOp::AllOccurrences => {
            buf.select_all_occurrences();
        }
        NewOp::Expand => {
            buf.expand_selection();
        }
        NewOp::Shrink => {
            buf.shrink_selection();
        }
        NewOp::DuplicateLines => {
            buf.duplicate_lines();
        }
        NewOp::DeleteLines => {
            buf.delete_lines();
        }
        NewOp::MoveLinesUp => {
            buf.move_lines_up();
        }
        NewOp::MoveLinesDown => {
            buf.move_lines_down();
        }
        NewOp::JoinLines => {
            buf.join_lines();
        }
        NewOp::SortLines => {
            buf.sort_lines();
        }
        NewOp::CaseUpper => {
            buf.transform_selection_case(nib_core::CaseTransform::Upper);
        }
        NewOp::CaseLower => {
            buf.transform_selection_case(nib_core::CaseTransform::Lower);
        }
        NewOp::CaseTitle => {
            buf.transform_selection_case(nib_core::CaseTransform::Title);
        }
        NewOp::EditInsert(at) => {
            let at = at % (buf.len_bytes() + 1);
            buf.set_selection(at, at);
            buf.insert_str("z");
        }
        NewOp::DeleteBackward => {
            buf.delete_backward();
        }
        NewOp::Undo => {
            buf.undo();
        }
        NewOp::Redo => {
            buf.redo();
        }
    }
}

fn new_op_strategy() -> impl Strategy<Value = NewOp> {
    prop_oneof![
        Just(NewOp::AddAbove),
        Just(NewOp::AddBelow),
        (0..200usize, 0..200usize).prop_map(|(a, h)| NewOp::Column(a, h)),
        Just(NewOp::NextOccurrence),
        Just(NewOp::SkipOccurrence),
        Just(NewOp::AllOccurrences),
        Just(NewOp::Expand),
        Just(NewOp::Shrink),
        Just(NewOp::DuplicateLines),
        Just(NewOp::DeleteLines),
        Just(NewOp::MoveLinesUp),
        Just(NewOp::MoveLinesDown),
        Just(NewOp::JoinLines),
        Just(NewOp::SortLines),
        Just(NewOp::CaseUpper),
        Just(NewOp::CaseLower),
        Just(NewOp::CaseTitle),
        (0..200usize).prop_map(NewOp::EditInsert),
        Just(NewOp::DeleteBackward),
        Just(NewOp::Undo),
        Just(NewOp::Redo),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(96))]

    #[test]
    fn phase3a_ops_keep_invariants(
        initial in prop::collection::vec(
            prop_oneof![
                Just("foo"),
                Just("bar"),
                Just(" "),
                Just("\n"),
                Just("\n\n"),
                Just("baz_1"),
                Just("(x)"),
            ],
            0..20),
        ops in prop::collection::vec(new_op_strategy(), 0..120),
    ) {
        let initial: String = initial.concat();
        let mut buf = Buffer::from_text(&initial);
        check_invariants(&buf);
        for op in &ops {
            apply_new(&mut buf, op);
            check_invariants(&buf);
        }
    }
}

// Compare the tree's CR/LF/CRLF line index with a byte-level model after
// arbitrary UTF-8-safe edits, including edits that join or split CRLF.
fn mixed_line_starts(text: &str) -> Vec<usize> {
    let bytes = text.as_bytes();
    let mut starts = vec![0];
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\r' {
            i += 1;
            if bytes.get(i) == Some(&b'\n') {
                i += 1;
            }
            starts.push(i);
        } else if bytes[i] == b'\n' {
            i += 1;
            starts.push(i);
        } else {
            i += 1;
        }
    }
    starts
}

proptest! {
    #[test]
    fn mixed_unicode_line_index_matches_naive_edits(
        initial in prop::collection::vec(prop_oneof![Just("a"), Just("é"), Just("🙂"), Just("\r"), Just("\n"), Just("\r\n"), Just("\u{2028}")], 0..100),
        edits in prop::collection::vec((any::<usize>(), any::<usize>(),
            prop_oneof![Just(""), Just("x"), Just("\r"), Just("\n"), Just("\r\n"), Just("👩‍💻")]), 0..60),
    ) {
        let mut model = initial.concat();
        let mut b = Buffer::from_text(&model);
        for (lo, hi, replacement) in edits {
            let boundaries: Vec<_> = model.char_indices().map(|(i, _)| i).chain([model.len()]).collect();
            let a = boundaries[lo % boundaries.len()];
            let z = boundaries[hi % boundaries.len()];
            let (a, z) = (a.min(z), a.max(z));
            b.replace_range(a, z, replacement);
            model.replace_range(a..z, replacement);
            prop_assert_eq!(b.text(), model.as_str());
            let starts = mixed_line_starts(&model);
            prop_assert_eq!(b.len_lines(), starts.len());
            for (line, &start) in starts.iter().enumerate() {
                prop_assert_eq!(b.line_start(line), Some(start));
                prop_assert_eq!(b.line_range(line), Some((start, starts.get(line+1).copied().unwrap_or(model.len()))));
            }
            for offset in 0..=model.len() {
                let line = starts.partition_point(|&start| start <= offset) - 1;
                prop_assert_eq!(b.line_of_offset(offset), line);
            }
        }
    }
}
