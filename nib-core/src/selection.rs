//! Cursor/selection model. Offsets are byte offsets into the buffer, always
//! on UTF-8 char boundaries (grapheme alignment is enforced by buffer
//! operations that move by grapheme, see `Buffer::next_grapheme_boundary`).

/// One selection: `anchor` is where it started, `head` is the moving end
/// (where the cursor is drawn). A caret has `anchor == head`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Selection {
    pub anchor: usize,
    pub head: usize,
}

impl Selection {
    pub fn caret(at: usize) -> Self {
        Self {
            anchor: at,
            head: at,
        }
    }
    pub fn range(start: usize, end: usize) -> Self {
        debug_assert!(start <= end);
        Self {
            anchor: start,
            head: end,
        }
    }
    pub fn start(&self) -> usize {
        self.anchor.min(self.head)
    }
    pub fn end(&self) -> usize {
        self.anchor.max(self.head)
    }
    pub fn is_caret(&self) -> bool {
        self.anchor == self.head
    }
    pub fn len(&self) -> usize {
        self.end() - self.start()
    }
    pub fn is_empty(&self) -> bool {
        self.is_caret()
    }
}

/// Sort by range start, merge overlapping (and duplicate-caret) selections,
/// and drop carets that fall inside a non-empty selection.
/// Invariant maintained for `Buffer::selections`: sorted, non-overlapping.
pub fn normalize(mut sels: Vec<Selection>) -> Vec<Selection> {
    if sels.is_empty() {
        return vec![Selection::caret(0)];
    }
    sels.sort_by_key(|s| (s.start(), s.end()));
    let mut out: Vec<Selection> = Vec::with_capacity(sels.len());
    for s in sels {
        if let Some(last) = out.last_mut() {
            let (ls, le) = (last.start(), last.end());
            let (s2, e2) = (s.start(), s.end());
            if s2 < le || (s2 == e2 && s2 == ls && ls == le) {
                // Overlap or duplicate caret at same spot: extend the union.
                let merged = (ls.min(s2), le.max(e2));
                *last = Selection::range(merged.0, merged.1);
                continue;
            }
            if s2 == e2 && ls < s2 && s2 < le {
                continue; // caret inside a range: absorbed by the range
            }
        }
        out.push(s);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_sorts_and_dedupes() {
        let v = normalize(vec![
            Selection::caret(10),
            Selection::caret(3),
            Selection::caret(10),
            Selection::range(5, 8),
            Selection::range(7, 9),
        ]);
        assert_eq!(
            v,
            vec![
                Selection::caret(3),
                Selection::range(5, 9),
                Selection::caret(10)
            ]
        );
    }

    #[test]
    fn normalize_empty_is_caret_zero() {
        assert_eq!(normalize(vec![]), vec![Selection::caret(0)]);
    }
}
