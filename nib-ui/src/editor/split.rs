use super::*;

pub(super) struct Split {
    secondary: u64,
    fraction: f32,
    pub(super) dragging: bool,
    key: Option<(u64, u64, u64, usize, f32, f32, Theme)>,
    cache: LineCache,
}

impl Editor {
    pub(super) fn split_index(&self) -> Option<usize> {
        let split = self.split.as_ref()?;
        (0..self.tabs.len())
            .find(|&i| i != self.tabs.index && self.tabs.get(i).id == split.secondary)
    }

    pub(super) fn split_x(&self) -> Option<f32> {
        self.split_index()?;
        let tree = self.tree_width();
        let width = self.renderer.width as f32 - tree;
        let minimum = self.minimum_pane_width() * self.scale();
        if width < minimum * 2.0 {
            return None;
        }
        Some(tree + (width * self.split.as_ref()?.fraction).clamp(minimum, width - minimum))
    }

    pub(super) fn split_session(&self) -> Option<(PathBuf, f32)> {
        let index = self.split_index()?;
        Some((
            self.tabs.get(index).path.clone()?,
            self.split.as_ref()?.fraction,
        ))
    }

    pub(super) fn restore_split(&mut self, path: &Path, fraction: f32) {
        if let Some(index) = self
            .tab_for_path(path)
            .filter(|index| *index != self.tabs.index)
        {
            self.split = Some(Split {
                secondary: self.tabs.get(index).id,
                fraction,
                dragging: false,
                key: None,
                cache: LineCache::default(),
            });
        }
    }

    pub(super) fn toggle_split(&mut self) {
        if self.split.take().is_some() {
            self.clamp_scroll();
            return;
        }
        #[cfg(target_os = "macos")]
        if self.markdown_preview.is_some() {
            self.toggle_markdown_preview();
        }
        let primary = self.tabs.active.id;
        if self.tabs.len() == 1 {
            self.new_file();
            self.activate_tab(0);
        }
        let index = (self.tabs.index + self.tabs.len() - 1) % self.tabs.len();
        let secondary = self.tabs.get(index).id;
        debug_assert_ne!(primary, secondary);
        self.split = Some(Split {
            secondary,
            fraction: 0.5,
            dragging: false,
            key: None,
            cache: LineCache::default(),
        });
        self.ensure_cursor_visible();
    }

    pub(super) fn swap_split(&mut self) {
        if let Some(index) = self.split_index() {
            let primary = self.tabs.active.id;
            self.split.as_mut().unwrap().secondary = primary;
            self.activate_tab(index);
        }
    }

    pub(super) fn adjust_split_before_tab_change(&mut self, index: usize) {
        if self.split_index() == Some(index) {
            self.split.as_mut().unwrap().secondary = self.tabs.active.id;
        }
    }

    pub(super) fn drop_invalid_split(&mut self) {
        if self.split_index().is_none() {
            self.split = None;
        }
    }

    pub(super) fn close_split_for_tab(&mut self, index: usize) {
        if self
            .split
            .as_ref()
            .is_some_and(|split| split.secondary == self.tabs.get(index).id)
        {
            self.split = None;
        }
    }

    pub(super) fn over_split_divider(&self, pos: PhysicalPosition<f64>) -> bool {
        self.split_x()
            .is_some_and(|x| (pos.x as f32 - x).abs() <= 5.0 * self.scale())
            && (self.editor_top()..self.editor_bottom()).contains(&(pos.y as f32))
    }

    pub(super) fn resize_split(&mut self, x: f32) {
        let left = self.tree_width();
        let width = self.renderer.width as f32 - left;
        if let Some(split) = &mut self.split {
            split.fraction = ((x - left) / width.max(1.0)).clamp(0.0, 1.0);
        }
        self.ensure_cursor_visible();
        self.window.request_redraw();
    }

    pub(super) fn scroll_split(&mut self, dx: f32, dy: f32) -> bool {
        let Some(index) = self.split_index().filter(|_| self.split_x().is_some()) else {
            return false;
        };
        let height = (self.editor_bottom() - self.editor_top() - self.line_h_px()).max(0.0);
        let line_h = self.line_h_px();
        let doc = self.tabs.get_mut(index);
        let max = (doc.buffer.len_lines() as f32 * line_h - height).max(0.0);
        doc.scroll_px = (doc.scroll_px - dy).clamp(0.0, max);
        doc.scroll_x_px = (doc.scroll_x_px - dx).max(0.0);
        self.window.request_redraw();
        true
    }

    pub(super) fn prepare_split(&mut self) {
        let Some(index) = self.split_index().filter(|_| self.split_x().is_some()) else {
            return;
        };
        let scale = self.scale();
        let font_size = self.settings.font_size * scale;
        let line_h = self.line_h_px();
        let count = self.visible_count();
        let doc = self.tabs.get(index);
        let first = line_at_y(doc.scroll_px, 0.0, line_h);
        let visible = first..(first + count).min(doc.buffer.len_lines());
        let key = (
            doc.id,
            doc.generation,
            doc.buffer.version(),
            doc.indent.tab_width,
            font_size,
            scale,
            self.settings.theme,
        );
        let syntax = doc.path.as_deref().and_then(syntax::Language::for_path);
        let split = self.split.as_mut().unwrap();
        if split.key != Some(key) {
            split.cache.clear();
            split.key = Some(key);
        }
        split.cache.retain_view(visible.clone());
        let Some(fonts) = self.renderer.font_system.as_mut() else {
            return;
        };
        for line in visible {
            let (start, end) = doc.buffer.line_content_range(line).unwrap();
            let window =
                LongLineWindow::for_line(&doc.buffer, start, end, doc.scroll_x_px, font_size);
            if split.cache.matches_window(line, window) {
                split
                    .cache
                    .align_window(line, window, &doc.buffer, start, end, doc.scroll_x_px);
            } else {
                let (from, to) = window.map_or((start, end), |w| (w.start, w.end));
                let text = doc.buffer.slice(from, to);
                let shaped = Self::shape_source_line(
                    fonts,
                    &text,
                    font_size,
                    line_h,
                    syntax.filter(|_| window.is_none()),
                    self.settings.theme,
                    doc.indent.tab_width as u16,
                );
                let window =
                    window.map(|w| w.align(&doc.buffer, &shaped, start, end, doc.scroll_x_px));
                split.cache.insert_window(line, shaped, window);
            }
        }
    }

    pub(super) fn draw_split(&self, rects: &mut Vec<Rect>, labels: &mut Vec<Label>) {
        let Some(x) = self.split_x() else { return };
        let width = self.renderer.width as f32 - x;
        let top = self.editor_top();
        let height = (self.editor_bottom() - top).max(0.0);
        let scale = self.scale();
        let doc = self.tabs.get(self.split_index().unwrap());
        rects.push(Rect::new(x, top, width, height, self.palette.canvas));
        let divider = self.split.as_ref().is_some_and(|split| split.dragging)
            || self
                .cursor_pos
                .is_some_and(|pos| self.over_split_divider(pos));
        rects.push(Rect::new(
            x,
            top,
            if divider { 2.0 * scale } else { scale },
            height,
            if divider {
                self.palette.accent
            } else {
                self.palette.border
            },
        ));
        let header = Bounds::new(x + scale, top, width - scale, self.line_h_px());
        header.fill(rects, 0.0, self.palette.header);
        labels.push(
            Bounds::new(
                x + 12.0 * scale,
                top,
                width - 24.0 * scale,
                self.line_h_px(),
            )
            .label(
                format!(
                    "{}{}  ·  Click to swap panes",
                    doc.name(),
                    if doc.is_modified() { " •" } else { "" }
                ),
                self.palette.muted,
            ),
        );
    }
}

impl Split {
    #[cfg(target_os = "macos")]
    pub(super) fn invalidate_font(&mut self) {
        self.key = None;
        self.cache.clear();
    }

    pub(super) fn areas(
        &self,
        doc: &Document,
        line_height: f32,
        visible_count: usize,
        bounds: TextBounds,
        color: Color,
    ) -> impl Iterator<Item = TextArea<'_>> {
        let first = line_at_y(doc.scroll_px, 0.0, line_height);
        let visible = first..(first + visible_count).min(doc.buffer.len_lines());
        let scroll = doc.scroll_px;
        let left = bounds.left as f32 - doc.scroll_x_px;
        visible.filter_map(move |line| {
            Some(TextArea {
                buffer: self.cache.get(line)?,
                left: left + self.cache.window(line).map_or(0.0, |w| w.x),
                top: viewport::line_screen_y(bounds.top as f32, scroll, line, line_height),
                scale: 1.0,
                bounds,
                default_color: color,
                custom_glyphs: &[],
            })
        })
    }
}
