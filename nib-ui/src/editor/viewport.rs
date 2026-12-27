use glyphon::Buffer;
use std::collections::HashMap;
use std::ops::Range;

const OVERSCAN: usize = 8;
const LONG_LINE_BYTES: usize = 32 * 1024;
const PAGE_CHARS: usize = 512;

/// Very long lines use a bounded, virtual monospaced horizontal coordinate.
/// Each shaped window contains several pages, so ordinary scroll/typing
/// stays within one window. Off-window positions use character coordinates;
/// actual hit-testing within the window still uses the shaped glyphs.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct LongLineWindow {
    pub start: usize,
    pub end: usize,
    pub x: f32,
    pub width: f32,
    pub cell: f32,
}

impl LongLineWindow {
    pub fn for_line(
        buffer: &nib_core::Buffer,
        start: usize,
        end: usize,
        scroll_x: f32,
        font_size: f32,
    ) -> Option<Self> {
        if end - start <= LONG_LINE_BYTES {
            return None;
        }
        let rope = buffer.rope();
        let first = rope.byte_to_char(start);
        let count = rope.byte_to_char(end) - first;
        let cell = (font_size * 0.6).max(1.0);
        let column = (scroll_x.max(0.0) / cell) as usize;
        let page = (column.min(count) / PAGE_CHARS).saturating_sub(1);
        let from = page * PAGE_CHARS;
        let to = (from + 4 * PAGE_CHARS).min(count);
        Some(Self {
            start: rope.char_to_byte(first + from),
            end: rope.char_to_byte(first + to),
            x: from as f32 * cell,
            width: count as f32 * cell,
            cell,
        })
    }

    pub fn same_span(self, other: Self) -> bool {
        self.start == other.start && self.end == other.end && self.cell == other.cell
    }

    /// Anchor the shaped glyph at the virtual scroll column exactly. This
    /// avoids caret/scroll drift for wide Unicode or tabs without rescanning
    /// a long prefix. A window is reused until its bounded span changes.
    pub fn align(
        mut self,
        document: &nib_core::Buffer,
        shaped: &Buffer,
        line_start: usize,
        line_end: usize,
        scroll_x: f32,
    ) -> Self {
        let anchor = self
            .byte_for_x(document, line_start, line_end, scroll_x)
            .clamp(self.start, self.end);
        let target = anchor - self.start;
        let mut actual = 0.0;
        'runs: for run in shaped.layout_runs() {
            for glyph in run.glyphs {
                if target <= glyph.start {
                    actual = glyph.x;
                    break 'runs;
                }
                if target < glyph.end {
                    actual = glyph.x
                        + (target - glyph.start) as f32 / (glyph.end - glyph.start) as f32
                            * glyph.w;
                    break 'runs;
                }
                actual = glyph.x + glyph.w;
            }
        }
        self.x = self.x_for_byte(document, line_start, anchor) - actual;
        self
    }

    pub fn x_for_byte(self, buffer: &nib_core::Buffer, line_start: usize, byte: usize) -> f32 {
        let rope = buffer.rope();
        rope.byte_to_char(byte.min(buffer.len_bytes()))
            .saturating_sub(rope.byte_to_char(line_start)) as f32
            * self.cell
    }

    pub fn byte_for_x(
        self,
        buffer: &nib_core::Buffer,
        line_start: usize,
        line_end: usize,
        x: f32,
    ) -> usize {
        let rope = buffer.rope();
        let start = rope.byte_to_char(line_start);
        let end = rope.byte_to_char(line_end);
        rope.char_to_byte(
            start
                .saturating_add((x.max(0.0) / self.cell).round() as usize)
                .min(end),
        )
    }
}

pub(super) fn line_at_y(scroll: f32, y: f32, line_height: f32) -> usize {
    ((f64::from(scroll) + f64::from(y)) / f64::from(line_height)).floor() as usize
}

pub(super) fn line_screen_y(top: f32, scroll: f32, line: usize, line_height: f32) -> f32 {
    (f64::from(top) + line as f64 * f64::from(line_height) - f64::from(scroll)) as f32
}

#[derive(Default)]
pub(super) struct LineCache {
    lines: HashMap<usize, Buffer>,
    windows: HashMap<usize, LongLineWindow>,
    retained: Range<usize>,
}

impl LineCache {
    pub fn retain_view(&mut self, visible: Range<usize>) {
        self.retained = visible.start.saturating_sub(OVERSCAN)..visible.end + OVERSCAN;
        self.lines.retain(|line, _| self.retained.contains(line));
        self.windows.retain(|line, _| self.retained.contains(line));
    }

    pub fn get(&self, line: usize) -> Option<&Buffer> {
        self.lines.get(&line)
    }

    pub fn window(&self, line: usize) -> Option<LongLineWindow> {
        self.windows.get(&line).copied()
    }

    pub fn matches_window(&self, line: usize, window: Option<LongLineWindow>) -> bool {
        self.lines.contains_key(&line)
            && match (self.window(line), window) {
                (None, None) => true,
                (Some(a), Some(b)) => a.same_span(b),
                _ => false,
            }
    }

    pub fn align_window(
        &mut self,
        line: usize,
        window: Option<LongLineWindow>,
        document: &nib_core::Buffer,
        start: usize,
        end: usize,
        scroll_x: f32,
    ) {
        if let (Some(window), Some(shaped)) = (window, self.lines.get(&line)) {
            self.windows
                .insert(line, window.align(document, shaped, start, end, scroll_x));
        }
    }

    pub fn insert_window(&mut self, line: usize, buffer: Buffer, window: Option<LongLineWindow>) {
        // Navigation and hit testing can shape a line before the next frame.
        // Outside the viewport keep space for only the most recent request.
        if !self.retained.contains(&line) {
            self.lines.retain(|key, _| self.retained.contains(key));
            self.windows.retain(|key, _| self.retained.contains(key));
        }
        self.lines.insert(line, buffer);
        if let Some(window) = window {
            self.windows.insert(line, window);
        } else {
            self.windows.remove(&line);
        }
    }

    #[cfg(test)]
    pub fn insert(&mut self, line: usize, buffer: Buffer) {
        self.insert_window(line, buffer, None);
    }

    pub fn invalidate_from(&mut self, line: usize) {
        self.lines.retain(|&key, _| key < line);
        self.windows.retain(|&key, _| key < line);
    }

    pub fn clear(&mut self) {
        self.lines.clear();
        self.windows.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use glyphon::{FontSystem, Metrics};

    #[test]
    fn click_hits_the_drawn_line_at_fractional_scroll_offsets() {
        for scale in [1.0, 1.5, 2.0] {
            let height = 1.8_f32 * 14.0 * scale;
            let mut scroll = 0.0;
            for step in 1..=100 {
                scroll += 3.0 * height;
                let line = step * 3;
                let top = 104.0 * scale;
                let y = line_screen_y(top, scroll, line, height) + height / 2.0;
                assert_eq!(line_at_y(scroll, y - top, height), line);
            }
            assert_eq!(line_at_y(4.25 * height, height, height), 5);
        }
    }

    #[test]
    fn long_unicode_line_windows_are_bounded_and_keep_byte_coordinates() {
        let b = nib_core::Buffer::from_text(&"é🙂".repeat(30_000));
        let end = b.len_bytes();
        let win = LongLineWindow::for_line(&b, 0, end, 80_000.0, 14.0).unwrap();
        assert!(b.is_char_boundary(win.start));
        assert!(b.is_char_boundary(win.end));
        assert!(win.end - win.start <= 4 * PAGE_CHARS * 4);
        assert!(win.start > 0);
        assert_eq!(win.byte_for_x(&b, 0, end, win.x), win.start);
        assert_eq!(win.x_for_byte(&b, 0, win.start), win.x);
    }

    #[test]
    fn long_line_alignment_keeps_virtual_anchor_at_visible_glyph() {
        use glyphon::{Attrs, Family, Shaping, Wrap};
        let b = nib_core::Buffer::from_text(&"a\té".repeat(20_000));
        let (start, end) = b.line_content_range(0).unwrap();
        let scroll_x = 97_200.0;
        let font_size = 14.0;
        let window = LongLineWindow::for_line(&b, start, end, scroll_x, font_size).unwrap();
        let mut fonts = super::super::Renderer::embedded_fonts();
        let mut shaped = Buffer::new(&mut fonts, Metrics::new(font_size, 24.0));
        shaped.set_wrap(&mut fonts, Wrap::None);
        shaped.set_text(
            &mut fonts,
            &b.slice(window.start, window.end),
            &Attrs::new().family(Family::Monospace),
            Shaping::Advanced,
            None,
        );
        shaped.shape_until_scroll(&mut fonts, false);
        let anchor = window.byte_for_x(&b, start, end, scroll_x);
        let aligned = window.align(&b, &shaped, start, end, scroll_x);
        let glyph = shaped
            .layout_runs()
            .flat_map(|run| run.glyphs.iter())
            .find(|glyph| glyph.start == anchor - window.start)
            .unwrap();
        assert!((aligned.x + glyph.x - window.x_for_byte(&b, start, anchor)).abs() < 0.1);
        assert!(aligned.same_span(window));
    }

    #[test]
    fn scrolling_retains_only_nearby_lines_and_one_offscreen_request() {
        let mut cache = LineCache::default();
        let mut fonts = FontSystem::new_with_fonts([]);
        for first in (0..10_000).step_by(20) {
            cache.retain_view(first..first + 20);
            for line in first..first + 20 {
                cache.insert(line, Buffer::new(&mut fonts, Metrics::new(14.0, 25.2)));
            }
            for jump in [20_000, 30_000] {
                cache.insert(jump, Buffer::new(&mut fonts, Metrics::new(14.0, 25.2)));
            }
            assert!(cache.lines.len() <= 29);
            assert!(cache.get(20_000).is_none());
            assert!(cache.get(first).is_some());
        }
        cache.invalidate_from(9_990);
        assert!(cache.get(9_989).is_some());
        assert!(cache.get(9_990).is_none());
    }
}
