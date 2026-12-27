use super::chrome::Bounds;
use super::*;

const ROW_H: f32 = 36.0;
const BAR_PAD: f32 = 8.0;
const COMPACT_WIDTH: f32 = 430.0;
const STACKED_REPLACE_WIDTH: f32 = 240.0;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum FindControl {
    Query,
    Replacement,
    ToggleReplace,
    Case,
    Word,
    Regex,
    PreserveCase,
    Previous,
    Next,
    ReplaceOne,
    ReplaceAll,
    Close,
    Count,
}

impl FindControl {
    pub fn label(self) -> &'static str {
        match self {
            Self::Query => "Find in file",
            Self::Replacement => "Replace with",
            Self::ToggleReplace => "Toggle Replace",
            Self::Case => "Match Case",
            Self::Word => "Match Whole Word",
            Self::Regex => "Use Regular Expression",
            Self::PreserveCase => "Preserve Case",
            Self::Previous => "Previous Match",
            Self::Next => "Next Match",
            Self::ReplaceOne => "Replace Current Match",
            Self::ReplaceAll => "Replace All Matches",
            Self::Close => "Close Find",
            Self::Count => "Matches",
        }
    }
}

struct FindLayout {
    controls: Vec<(FindControl, Bounds)>,
}

impl FindLayout {
    fn new(left: f32, top: f32, width: f32, s: f32, replace: bool, writable: bool) -> Self {
        use FindControl::*;
        let compact = width / s < COMPACT_WIDTH;
        let mut controls = Vec::with_capacity(13);
        let mut item = |control, x, y, w| {
            controls.push((
                control,
                Bounds::new(left + x * s, top + (y + 4.0) * s, w * s, 28.0 * s),
            ));
        };
        let right = width / s - BAR_PAD;
        let query_left = if writable { 40.0 } else { BAR_PAD };
        if writable {
            item(ToggleReplace, BAR_PAD, 0.0, 27.0);
        }
        let query_right = right - if compact { 30.0 } else { 267.0 };
        item(Query, query_left, 0.0, query_right - query_left);
        let options_left = if compact { BAR_PAD } else { query_right + 6.0 };
        let options_y = if compact { ROW_H } else { 0.0 };
        for (index, control) in [Case, Word, Regex].into_iter().enumerate() {
            item(control, options_left + index as f32 * 31.0, options_y, 28.0);
        }
        item(
            Count,
            options_left + 97.0,
            options_y,
            if compact {
                (right - options_left - 97.0 - 54.0).max(1.0)
            } else {
                76.0
            },
        );
        if compact {
            item(Close, right - 25.0, 0.0, 25.0);
            item(Previous, right - 54.0, ROW_H, 25.0);
            item(Next, right - 27.0, ROW_H, 25.0);
        } else {
            for (index, control) in [Previous, Next, Close].into_iter().enumerate() {
                item(control, right - 81.0 + index as f32 * 27.0, 0.0, 25.0);
            }
        }
        if replace {
            let y = ROW_H * if compact { 2.0 } else { 1.0 };
            let stacked = width / s < STACKED_REPLACE_WIDTH;
            let field_right = if stacked { right } else { right - 140.0 };
            item(Replacement, BAR_PAD, y, field_right - BAR_PAD);
            let actions_y = y + if stacked { ROW_H } else { 0.0 };
            item(PreserveCase, right - 134.0, actions_y, 26.0);
            item(ReplaceOne, right - 104.0, actions_y, 62.0);
            item(ReplaceAll, right - 38.0, actions_y, 36.0);
        }
        Self { controls }
    }
}

impl Editor {
    fn search_bar_left(&self) -> f32 {
        // At narrow window sizes use the full width below the editor/tree.
        // A compact replace form otherwise consumes nearly the entire editor.
        if (self.renderer.width as f32 - self.tree_width()) / self.scale() < COMPACT_WIDTH {
            0.0
        } else {
            self.tree_width()
        }
    }

    fn search_bar_width(&self) -> f32 {
        self.renderer.width as f32 - self.search_bar_left()
    }

    pub(super) fn search_bar_height(&self) -> f32 {
        let rows = if self.find_open {
            let width = self.search_bar_width() / self.scale();
            1 + u8::from(width < COMPACT_WIDTH)
                + u8::from(self.find.replace_mode) * (1 + u8::from(width < STACKED_REPLACE_WIDTH))
        } else {
            u8::from(self.goto.is_some())
        };
        f32::from(rows) * ROW_H * self.scale()
    }

    fn find_layout(&self) -> FindLayout {
        FindLayout::new(
            self.search_bar_left(),
            self.search_top(),
            self.search_bar_width(),
            self.scale(),
            self.find.replace_mode,
            !self.tabs.active.read_only,
        )
    }

    pub(super) fn click_find_bar(&mut self, x: f32, y: f32) {
        if let Some(control) = self.find_control_at(x, y) {
            self.use_find_control(control);
        }
    }

    fn find_control_enabled(&self, control: FindControl) -> bool {
        use FindControl::*;
        match control {
            Count => false,
            Previous | Next | ReplaceOne | ReplaceAll => {
                self.find.error.is_none() && (!self.find.done || self.find.total != 0)
            }
            _ => true,
        }
    }

    pub(super) fn find_control_at(&self, x: f32, y: f32) -> Option<FindControl> {
        self.find_open
            .then(|| {
                self.find_layout()
                    .controls
                    .into_iter()
                    .find_map(|(control, bounds)| {
                        (self.find_control_enabled(control) && bounds.contains(x, y))
                            .then_some(control)
                    })
            })
            .flatten()
    }

    pub(super) fn use_find_control(&mut self, control: FindControl) {
        use FindControl::*;
        match control {
            Query | Replacement => {
                self.terminal.focused = false;
                self.preedit.clear();
                self.find_focused = true;
                self.find.select_all = false;
                self.find.cursor.reset();
                self.find.focus = if control == Query {
                    Field::Query
                } else {
                    Field::Replace
                };
            }
            ToggleReplace if !self.tabs.active.read_only => {
                self.find.replace_mode = !self.find.replace_mode;
                if !self.find.replace_mode {
                    self.find.focus = Field::Query;
                    self.find.cursor.reset();
                    self.find.select_all = false;
                }
                self.ensure_cursor_visible();
            }
            PreserveCase => self.find.preserve_case = !self.find.preserve_case,
            Case | Word | Regex => {
                let caret = self.primary_head();
                self.find
                    .rescan_with(&self.tabs.active.buffer, caret, |find| match control {
                        Case => find.opts.case_sensitive = !find.opts.case_sensitive,
                        Word => find.opts.whole_word = !find.opts.whole_word,
                        Regex => find.opts.regex = !find.opts.regex,
                        _ => unreachable!(),
                    });
            }
            Previous => self.find_advance(false),
            Next => self.find_advance(true),
            ReplaceOne => self.do_replace_one(),
            ReplaceAll => self.do_replace_all(),
            Close => self.close_find(),
            ToggleReplace | Count => {}
        }
        self.window.request_redraw();
    }

    pub(super) fn draw_search_bar(&self, rects: &mut Vec<Rect>, labels: &mut Vec<Label>) {
        use FindControl::*;
        if !self.find_open && self.goto.is_none() {
            return;
        }
        let s = self.scale();
        let p = self.palette;
        let y = self.search_top();
        let left = self.search_bar_left();
        let width = self.search_bar_width();
        Bounds::new(left, y, width, self.search_bar_height()).fill(rects, 0.0, p.header);
        Bounds::new(left, y, width, s).fill(rects, 0.0, p.border);
        if let Some(query) = self.goto.as_ref().filter(|_| !self.find_open) {
            let field = Bounds::new(
                left + 8.0 * s,
                y + 4.0 * s,
                (width - 16.0 * s).min(320.0 * s),
                28.0 * s,
            );
            field.fill(rects, 6.0 * s, p.accent);
            field.inset(s, s).fill(rects, 5.0 * s, p.input);
            labels.push(
                field
                    .inset(9.0 * s, 0.0)
                    .label(format!("Go to Line   {query}▏"), p.text),
            );
            return;
        }
        for (control, bounds) in self.find_layout().controls {
            if control == Count {
                let (text, color) = if self.find.error.is_some() {
                    ("Invalid regex".into(), p.warning)
                } else {
                    (self.find.label(), p.muted)
                };
                labels.push(bounds.label(text, color).centered());
                continue;
            }
            if matches!(control, Query | Replacement) {
                let query = control == Query;
                let (field, text, placeholder) = if query {
                    (Field::Query, &self.find.query, "Find in file")
                } else {
                    (Field::Replace, &self.find.replacement, "Replace with")
                };
                let focused = self.find_focused && field == self.find.focus;
                bounds.fill(rects, 6.0 * s, if focused { p.accent } else { p.border });
                bounds.inset(s, s).fill(rects, 5.0 * s, p.input);
                let selected =
                    focused && self.find.select_all && !text.is_empty() && self.preedit.is_empty();
                if selected {
                    bounds
                        .inset(4.0 * s, 3.0 * s)
                        .fill(rects, 3.0 * s, p.selection);
                }
                let chars = ((bounds.w / s - 20.0) / 6.6) as usize;
                let label = if focused && (!text.is_empty() || !self.preedit.is_empty()) {
                    self.find
                        .cursor
                        .display(text, self.find.select_all, &self.preedit, chars)
                } else if text.is_empty() {
                    if focused {
                        format!("▏ {placeholder}")
                    } else {
                        placeholder.into()
                    }
                } else {
                    fit_monospace(text, chars)
                };
                labels.push(
                    bounds
                        .inset(9.0 * s, 0.0)
                        .label(label, if text.is_empty() { p.muted } else { p.text }),
                );
                continue;
            }
            let (label, selected) = match control {
                ToggleReplace => (
                    if self.find.replace_mode { "▾" } else { "▸" },
                    self.find.replace_mode,
                ),
                Case => ("Aa", self.find.opts.case_sensitive),
                Word => ("W", self.find.opts.whole_word),
                Regex => (".*", self.find.opts.regex),
                PreserveCase => ("P", self.find.preserve_case),
                Previous => ("↑", false),
                Next => ("↓", false),
                ReplaceOne => ("Replace", false),
                ReplaceAll => ("All", false),
                Close => ("×", false),
                _ => unreachable!(),
            };
            if !self.find_control_enabled(control) {
                labels.push(bounds.label(label, p.line_number).centered());
                continue;
            }
            if selected || self.hovered(bounds) || matches!(control, ReplaceOne | ReplaceAll) {
                bounds.fill(rects, 5.0 * s, if selected { p.selection } else { p.hover });
            }
            labels.push(
                bounds
                    .label(label, if selected { p.accent_text } else { p.text })
                    .centered(),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn find_controls_fit_on_narrow_and_wide_editor_panes() {
        for width in [320.0, 429.0, 430.0, 480.0, 800.0] {
            for replace in [false, true] {
                let layout = FindLayout::new(0.0, 0.0, width, 1.0, replace, true);
                let query = layout
                    .controls
                    .iter()
                    .find(|(c, _)| *c == FindControl::Query)
                    .unwrap()
                    .1;
                assert!(query.w >= 110.0, "{width}: query width {}", query.w);
                for (index, (_, bounds)) in layout.controls.iter().enumerate() {
                    assert!(bounds.x >= 0.0 && bounds.w > 0.0 && bounds.x + bounds.w <= width);
                    for (_, other) in &layout.controls[..index] {
                        if bounds.y == other.y {
                            assert!(
                                bounds.x + bounds.w <= other.x || other.x + other.w <= bounds.x
                            );
                        }
                    }
                }
            }
        }
    }
}
