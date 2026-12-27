//! Cursor state for compact text inputs. Text stays with its owner so search
//! generations, replacement previews and IME commits share one edit path.
use unicode_segmentation::UnicodeSegmentation;
use winit::keyboard::{Key, NamedKey};

#[derive(Default)]
pub(crate) struct InlineCursor {
    // None means the end of the current string (also safe after reseeding).
    head: Option<usize>,
    anchor: Option<usize>,
}

impl InlineCursor {
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    fn boundary(text: &str, requested: usize) -> usize {
        let requested = requested.min(text.len());
        if requested == text.len() {
            return requested;
        }
        text.grapheme_indices(true)
            .map(|(i, _)| i)
            .take_while(|&i| i <= requested)
            .last()
            .unwrap_or(0)
    }

    fn head(&self, text: &str) -> usize {
        Self::boundary(text, self.head.unwrap_or(text.len()))
    }

    pub fn selection(&self, text: &str, all: bool) -> std::ops::Range<usize> {
        if all {
            return 0..text.len();
        }
        let head = self.head(text);
        let anchor = Self::boundary(text, self.anchor.unwrap_or(head));
        head.min(anchor)..head.max(anchor)
    }

    pub fn insert(&mut self, text: &mut String, all: &mut bool, insert: &str) {
        let range = self.selection(text, std::mem::take(all));
        let head = range.start + insert.len();
        text.replace_range(range, insert);
        // A combining mark may join the text on either side; move to a valid
        // grapheme boundary before the next edit.
        self.head = Some(if head == text.len() {
            head
        } else {
            text.grapheme_indices(true)
                .map(|(i, _)| i)
                .find(|&i| i >= head)
                .unwrap_or(text.len())
        });
        self.anchor = None;
    }

    /// Returns Some(changed) for navigation/edit keys handled here.
    pub fn key(
        &mut self,
        text: &mut String,
        all: &mut bool,
        key: &Key,
        extend: bool,
    ) -> Option<bool> {
        let head = self.head(text);
        let range = self.selection(text, *all);
        let prev = || {
            text.grapheme_indices(true)
                .map(|(i, _)| i)
                .take_while(|&i| i < head)
                .last()
                .unwrap_or(0)
        };
        let next = || {
            text.grapheme_indices(true)
                .map(|(i, _)| i)
                .find(|&i| i > head)
                .unwrap_or(text.len())
        };
        let target = match key {
            Key::Named(NamedKey::ArrowLeft) => {
                if !extend && !range.is_empty() {
                    range.start
                } else {
                    prev()
                }
            }
            Key::Named(NamedKey::ArrowRight) => {
                if !extend && !range.is_empty() {
                    range.end
                } else {
                    next()
                }
            }
            Key::Named(NamedKey::Home) => 0,
            Key::Named(NamedKey::End) => text.len(),
            Key::Named(NamedKey::Backspace | NamedKey::Delete) => {
                let range = if !range.is_empty() {
                    range
                } else if *key == Key::Named(NamedKey::Backspace) {
                    prev()..head
                } else {
                    head..next()
                };
                let changed = !range.is_empty();
                self.head = Some(range.start);
                text.replace_range(range, "");
                self.anchor = None;
                *all = false;
                return Some(changed);
            }
            _ => return None,
        };
        self.anchor = if extend {
            Some(if *all {
                range.start
            } else {
                self.anchor.unwrap_or(head)
            })
        } else {
            None
        };
        *all = false;
        self.head = Some(target);
        Some(false)
    }

    /// A bounded view around the actual caret, never splitting a cluster.
    /// Preedit is only display text, never sent to a search worker.
    pub fn display(&self, text: &str, all: bool, preedit: &str, columns: usize) -> String {
        if all && preedit.is_empty() {
            return text.graphemes(true).take(columns).collect();
        }
        let range = self.selection(text, all);
        let head = if !preedit.is_empty() {
            range.start
        } else if all {
            0
        } else {
            self.head(text)
        };
        let suffix = if !preedit.is_empty() {
            &text[range.end..]
        } else if all {
            ""
        } else {
            &text[head..]
        };
        let left = &text[..head];
        let keep_left = columns.saturating_sub(1);
        let left_count = left.graphemes(true).count();
        let left: String = left
            .graphemes(true)
            .skip(left_count.saturating_sub(keep_left))
            .collect();
        let mut result = left;
        result.push_str(preedit);
        result.push('▏');
        result.push_str(suffix);
        result.graphemes(true).take(columns.max(1)).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mid_string_edits_selection_and_unicode_clusters() {
        let mut cursor = InlineCursor::default();
        let mut text = "a👩‍💻e\u{301}z".to_string();
        let mut all = false;
        cursor.key(&mut text, &mut all, &Key::Named(NamedKey::ArrowLeft), false);
        cursor.key(&mut text, &mut all, &Key::Named(NamedKey::Backspace), false);
        assert_eq!(text, "a👩‍💻z");
        cursor.key(&mut text, &mut all, &Key::Named(NamedKey::ArrowLeft), true);
        assert_eq!(&text[cursor.selection(&text, all)], "👩‍💻");
        cursor.insert(&mut text, &mut all, "ế");
        assert_eq!(text, "aếz");
        assert_eq!(cursor.display(&text, false, "ơ", 10), "aếơ▏z");
        cursor.key(&mut text, &mut all, &Key::Named(NamedKey::Delete), false);
        assert_eq!(text, "aế");
    }
}
