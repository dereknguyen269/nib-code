use glyphon::Buffer;
use std::collections::HashMap;
use std::ops::Range;

const OVERSCAN: usize = 8;

pub(super) fn line_at_y(scroll: f32, y: f32, line_height: f32) -> usize {
    ((f64::from(scroll) + f64::from(y)) / f64::from(line_height)).floor() as usize
}

pub(super) fn line_screen_y(top: f32, scroll: f32, line: usize, line_height: f32) -> f32 {
    (f64::from(top) + line as f64 * f64::from(line_height) - f64::from(scroll)) as f32
}

#[derive(Default)]
pub(super) struct LineCache {
    lines: HashMap<usize, Buffer>,
    retained: Range<usize>,
}

impl LineCache {
    pub fn retain_view(&mut self, visible: Range<usize>) {
        self.retained = visible.start.saturating_sub(OVERSCAN)..visible.end + OVERSCAN;
        self.lines.retain(|line, _| self.retained.contains(line));
    }

    pub fn get(&self, line: usize) -> Option<&Buffer> {
        self.lines.get(&line)
    }

    pub fn insert(&mut self, line: usize, buffer: Buffer) {
        // Navigation and hit testing can shape a line before the next frame.
        // Outside the viewport keep space for only the most recent request.
        if !self.retained.contains(&line) {
            self.lines.retain(|key, _| self.retained.contains(key));
        }
        self.lines.insert(line, buffer);
    }

    pub fn invalidate_from(&mut self, line: usize) {
        self.lines.retain(|&key, _| key < line);
    }

    pub fn clear(&mut self) {
        self.lines.clear();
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
