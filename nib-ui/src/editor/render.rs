//! Shape and draw the editor and its controls for the current viewport.

use super::viewport::line_screen_y;
use super::*;
use std::collections::HashSet;

impl Editor {
    pub(super) fn draw(&mut self) {
        let frame_start = Instant::now();
        self.consume_dirty();
        self.prepare_terminal();
        self.prepare_split();
        #[cfg(target_os = "macos")]
        self.layout_markdown_preview();
        let s = self.scale();
        let (w, h) = (self.renderer.width as f32, self.renderer.height as f32);
        let top_h = self.editor_top();
        let toolbar_h = TOP_H * s;
        let (menu_w, menu_h) = self.menu_size();
        let tree_w = self.tree_width();
        let tree_top = self.tree_top();
        let tree_row_h = self.tree_row_h();
        let menu_row_h = self.menu_row_height(self.menu_dimensions().1);
        let tree_font_size = self.sidebar.font_size;
        let tree_visible = self.tree_visible_rows();
        let gutter = tree_w + self.gutter_width();
        let editor_x = gutter + TEXT_PAD * s;
        let source_right = self.editor_right();
        let editor_right = source_right - (SCROLLBAR_W + TEXT_PAD) * s;
        let search_top = self.search_top();
        let line_h = self.line_h_px();

        // Advance the find scan within this frame's budget.
        let find_step_ms = if self.find_open && !self.find.done {
            let t = Instant::now();
            self.find.step(&self.tabs.active.buffer, FIND_STEP_BUDGET);
            let elapsed = t.elapsed().as_secs_f64() * 1000.0;
            self.run_ready_find_action();
            Some(elapsed)
        } else {
            None
        };
        let content_bottom = self.editor_bottom();
        let scroll = self.tabs.active.scroll_px;
        let line_y = |line| line_screen_y(top_h, scroll, line, line_h);
        let (active_line, _) = self
            .tabs
            .active
            .buffer
            .offset_to_line_col(self.primary_head());
        let preedit = if self.terminal_active()
            || self.find_focused
            || self.quick_open.is_some()
            || self.tree_rename.is_some()
        {
            String::new()
        } else {
            self.preedit.clone()
        };
        let tree_rows = self
            .workspace
            .as_ref()
            .filter(|_| tree_w > 0.0)
            .map_or(0..0, |tree| {
                let start = tree.first_row();
                start..(start + tree_visible).min(tree.rows.len())
            });
        self.tree_cache.retain(|index, _| tree_rows.contains(index));
        self.layout_visible_tabs();
        // Bar/preedit text buffers (rebuilt only when their string changes).
        let editor_font_size = self.settings.font_size * s;
        let toolbar_start = self.toolbar_page_start();
        let toolbar_count = self.toolbar_page_size();
        if let Some(fs) = self.renderer.font_system.as_mut() {
            if let Some(tree) = &self.workspace {
                let max_indent = (tree_w / s - 80.0).max(0.0);
                for index in tree_rows.clone() {
                    if self
                        .tree_rename
                        .as_ref()
                        .is_some_and(|rename| rename.path == tree.rows[index].path)
                    {
                        continue;
                    }
                    self.tree_cache.entry(index).or_insert_with(|| {
                        let row = &tree.rows[index];
                        let name = row
                            .path
                            .file_name()
                            .unwrap_or_else(|| row.path.as_os_str())
                            .to_string_lossy();
                        let indent = (row.depth as f32 * 14.0).min(max_indent);
                        let columns =
                            ((tree_w / s - 40.0 - indent) / (tree_font_size * 0.56)) as usize;
                        Self::make_label_buffer(
                            fs,
                            &fit_monospace(&name, columns),
                            tree_font_size,
                            s,
                            if row.depth == 0 {
                                Weight::SEMIBOLD
                            } else {
                                Weight::NORMAL
                            },
                        )
                    });
                }
            }
            if let Some(rename) = &self.tree_rename {
                let stale =
                    self.tree_rename_buffer
                        .as_ref()
                        .is_none_or(|(text, size, scale, _)| {
                            text != &rename.text || *size != tree_font_size || *scale != s
                        });
                if stale {
                    self.tree_rename_buffer = Some((
                        rename.text.clone(),
                        tree_font_size,
                        s,
                        Self::make_label_buffer(
                            fs,
                            &rename.text,
                            tree_font_size,
                            s,
                            Weight::NORMAL,
                        ),
                    ));
                }
            }
            if menu_h > 0.0 && self.menu_cache.is_empty() {
                let labels = if let Some(picker) = &self.quick_open {
                    let mut labels = vec![if picker.mode == SearchMode::Text
                        && picker.replacement_input.is_some()
                    {
                        let value = picker.replacement_input.as_deref().unwrap_or_default();
                        if picker.previewing {
                            format!("Preview: {:?} → {:?}", picker.query, value)
                        } else {
                            format!(
                                "Replace {:?} with: {}",
                                picker.query,
                                picker.replace_cursor.display(
                                    value,
                                    picker.replace_select_all,
                                    &self.preedit,
                                    54
                                )
                            )
                        }
                    } else if picker.mode == SearchMode::Text && !picker.query.is_empty() {
                        format!(
                            "{}{}",
                            if picker.regex {
                                "[Regex] "
                            } else if picker.case_sensitive {
                                "[Case] "
                            } else {
                                ""
                            },
                            picker.cursor.display(
                                &picker.query,
                                picker.select_all,
                                &self.preedit,
                                70
                            )
                        )
                    } else if picker.searching_commands() && picker.query == ">" {
                        "> Search commands… ▏".into()
                    } else if picker.query.is_empty() && self.preedit.is_empty() {
                        match picker.mode {
                            SearchMode::Files => "Search files or type > for commands…  ▏".into(),
                            SearchMode::Functions => "Search functions…  ▏".into(),
                            SearchMode::Commands => "Search commands…  ▏".into(),
                            SearchMode::Text => "Search text across project…  ▏".into(),
                            SearchMode::Items => "Filter results…  ▏".into(),
                        }
                    } else {
                        picker
                            .cursor
                            .display(&picker.query, picker.select_all, &self.preedit, 70)
                    }];
                    if picker.results.is_empty() {
                        labels.push(picker.empty_label().into());
                    } else {
                        labels.extend(picker.visible_results().iter().map(|result| {
                            if result.text_match.is_some() || result.item.is_some() {
                                return result.label.clone();
                            }
                            let path = Path::new(&result.label);
                            match (result.function.as_ref(), path.file_name(), path.parent()) {
                                (None, Some(name), Some(parent))
                                    if !parent.as_os_str().is_empty() =>
                                {
                                    format!("{}   ·   {}", name.to_string_lossy(), parent.display())
                                }
                                _ => result.label.clone(),
                            }
                        }));
                    }
                    labels
                } else if let Some(picker) = &self.recent_picker {
                    if picker.paths.is_empty() {
                        vec!["No other recent files".to_string()]
                    } else {
                        picker
                            .paths
                            .iter()
                            .map(|path| {
                                let name = path.file_name().unwrap_or_default().to_string_lossy();
                                let parent = path.parent().unwrap_or(Path::new("")).display();
                                format!("{name}   ·   {parent}")
                            })
                            .collect()
                    }
                } else if let Some(menu) = self.toolbar_menu {
                    menu.actions()
                        .iter()
                        .skip(toolbar_start)
                        .take(toolbar_count)
                        .map(|command| {
                            let name = command.label();
                            let key = command.shortcut();
                            if *command == commands::Command::SetTheme(self.settings.theme) {
                                format!("{name} (current)")
                            } else if key.is_empty() {
                                name.to_owned()
                            } else if key == "F12" || key.starts_with("Ctrl+") {
                                format!("{name}    {key}")
                            } else {
                                format!("{name}    {MOD_KEY}{key}")
                            }
                        })
                        .collect()
                } else {
                    Vec::new()
                };
                let columns = ((menu_w / s - 24.0) / (UI_FONT * 0.55)).max(0.0) as usize;
                self.menu_cache = labels
                    .into_iter()
                    .map(|text| {
                        let text = fit_monospace(&text, columns);
                        Self::make_ui_buffer(fs, &text, s)
                    })
                    .collect();
            }
            if !preedit.is_empty() {
                Self::ensure_bar(
                    &mut self.preedit_cache,
                    preedit,
                    fs,
                    editor_font_size,
                    line_h,
                );
            } else {
                self.preedit_cache = None;
            }
        }

        let first = self.first_line();
        let count = self.visible_count();
        let last = (first + count).min(self.tabs.active.buffer.len_lines());
        self.cache.retain_view(first..last);
        for line in first..last {
            self.ensure_shaped(line);
        }

        let brackets = self.bracket_highlight();
        let mut rects: Vec<Rect> = Vec::with_capacity(64 + (last - first) * 4);
        let mut labels = Vec::new();
        rects.push(Rect::full(w, h, self.palette.canvas));
        let sels = self.tabs.active.buffer.selections();
        for line in first..last {
            let y = line_y(line);
            if y >= top_h && y + line_h <= content_bottom {
                if let Some(deletion) = self.git_line(line) {
                    let color = if deletion {
                        self.palette.git_delete
                    } else {
                        self.palette.git_change
                    };
                    rects.push(Rect::new(tree_w + 2.0 * s, y, 2.0 * s, line_h, color));
                }
                if self.has_diagnostic(line) {
                    rects.push(Rect::new(
                        editor_x - 5.0 * s,
                        y + line_h * 0.2,
                        2.0 * s,
                        line_h * 0.6,
                        self.palette.git_delete,
                    ));
                }
            }
        }
        let mut paint_code = |x: f32, y: f32, width: f32, height: f32, color| {
            let left = x.max(editor_x);
            let right = (x + width).min(editor_right);
            let top = y.max(top_h);
            let bottom = (y + height).min(content_bottom);
            if left < right && top < bottom {
                rects.push(Rect::new(left, top, right - left, bottom - top, color));
            }
        };
        for line in first..last {
            let y = line_y(line);
            if y >= top_h && y + line_h <= content_bottom {
                labels.push(
                    Label::new(
                        (line + 1).to_string(),
                        tree_w,
                        y,
                        editor_x - 1.2 * editor_font_size,
                        y + line_h,
                        self.palette.line_number,
                    )
                    .styled(LabelStyle::LineNumber)
                    .right_aligned(),
                );
            }
            if line == active_line {
                paint_code(
                    editor_x,
                    y,
                    editor_right - editor_x,
                    line_h,
                    self.palette.active_line,
                );
            }
            if let Some((open, close)) = brackets {
                for offset in [open, close] {
                    if self.tabs.active.buffer.line_of_offset(offset) == line {
                        let x = editor_x + self.x_for_offset(line, offset)
                            - self.tabs.active.scroll_x_px;
                        let end = editor_x + self.x_for_offset(line, offset + 1)
                            - self.tabs.active.scroll_x_px;
                        paint_code(
                            x,
                            y + line_h - 2.0 * s,
                            (end - x).max(s),
                            2.0 * s,
                            self.palette.accent,
                        );
                    }
                }
            }
            let (ls, le) = self
                .tabs
                .active
                .buffer
                .line_content_range(line)
                .unwrap_or((0, 0));
            for sel in sels {
                let (a, b) = (sel.start().max(ls), sel.end().min(le));
                if a < b {
                    let x1 = editor_x + self.x_for_offset(line, a) - self.tabs.active.scroll_x_px;
                    let x2 = editor_x + self.x_for_offset(line, b) - self.tabs.active.scroll_x_px;
                    paint_code(x1, y, x2 - x1, line_h, self.palette.selection);
                }
            }
        }
        // Find matches intersecting the visible lines (current one brighter).
        if self.find_open {
            let cur = self.find.current();
            for line in first..last {
                let Some((ls, le)) = self.tabs.active.buffer.line_content_range(line) else {
                    continue;
                };
                let (start, end) = self
                    .cache
                    .window(line)
                    .map_or((ls, le), |w| (w.start, w.end));
                for m in self.find.visible_matches(start, end) {
                    let (a, b) = (m.start.max(start), m.end.min(end));
                    if a >= b {
                        continue;
                    }
                    let y = line_y(line);
                    let x1 = editor_x + self.x_for_offset(line, a) - self.tabs.active.scroll_x_px;
                    let x2 = editor_x + self.x_for_offset(line, b) - self.tabs.active.scroll_x_px;
                    let color = if cur == Some(*m) {
                        self.palette.match_current
                    } else {
                        self.palette.match_other
                    };
                    paint_code(x1, y, (x2 - x1).max(2.0 * s), line_h, color);
                }
            }
        }
        // Carets (+ IME preedit width/underline for the primary selection).
        let preedit_w = self
            .preedit_cache
            .as_ref()
            .map(|(_, b)| Self::buffer_width(b))
            .unwrap_or(0.0);
        for (i, sel) in sels.iter().enumerate() {
            let (line, _) = self.tabs.active.buffer.offset_to_line_col(sel.head);
            if line < first || line >= last {
                continue;
            }
            let y = line_y(line);
            let mut x = editor_x + self.x_for_offset(line, sel.head) - self.tabs.active.scroll_x_px;
            if i == 0
                && !self.preedit.is_empty()
                && !self.terminal_active()
                && !self.find_focused
                && self.quick_open.is_none()
                && self.tree_rename.is_none()
            {
                paint_code(
                    x,
                    y + line_h - 3.0 * s,
                    preedit_w,
                    2.0 * s,
                    self.palette.accent,
                );
                x += preedit_w;
            }
            if (self.blink_on || !self.preedit.is_empty())
                && menu_h == 0.0
                && !self.find_focused
                && self.goto.is_none()
                && !self.terminal_active()
            {
                paint_code(
                    x,
                    y + 2.0 * s,
                    2.0 * s,
                    line_h - 4.0 * s,
                    self.palette.caret,
                );
            }
        }
        #[cfg(target_os = "macos")]
        self.draw_markdown_preview(&mut rects, &mut labels);
        if menu_h == 0.0 {
            self.draw_split(&mut rects, &mut labels);
        }
        self.draw_chrome(&mut rects, &mut labels, menu_h);
        if let Some((thumb_y, thumb_h)) = self.scrollbar() {
            Bounds::new(source_right - 8.0 * s, thumb_y, 4.0 * s, thumb_h).fill(
                &mut rects,
                2.0 * s,
                self.palette.scrollbar,
            );
        }
        if let Some(tree) = self.workspace.as_ref().filter(|_| tree_w > 0.0) {
            let hovered = self.cursor_pos.and_then(|pos| self.tree_row_at(pos));
            if tree.rows.len() > tree_visible {
                let track = (self.search_top() - tree_top).max(1.0);
                let thumb = (track * tree_visible as f32 / tree.rows.len() as f32)
                    .max(16.0 * s)
                    .min(track);
                let max_scroll = tree.rows.len().saturating_sub(tree_visible).max(1) as f32;
                let y =
                    tree_top + (track - thumb) * (tree.scroll_rows / max_scroll).clamp(0.0, 1.0);
                Bounds::new(tree_w - 5.0 * s, y, 3.0 * s, thumb).fill(
                    &mut rects,
                    1.5 * s,
                    self.palette.scrollbar,
                );
            }
            for (slot, index) in tree_rows.clone().enumerate() {
                let y = tree_top + slot as f32 * tree_row_h;
                let row = &tree.rows[index];
                let active = self.tabs.active.path.as_ref() == Some(&row.path);
                let focused = self.tree_focus.as_ref() == Some(&row.path);
                let context = self
                    .tree_menu
                    .as_ref()
                    .is_some_and(|menu| menu.path == row.path);
                let base = if active || context {
                    self.palette.selected
                } else if self.tree_menu.is_none() && menu_h == 0.0 && hovered == Some(index) {
                    self.palette.hover
                } else {
                    self.palette.sidebar
                };
                let icon_x = self.tree_icon_x(row.depth);
                if focused {
                    Bounds::new(
                        icon_x,
                        y + s,
                        (tree_w - icon_x - 12.0 * s).max(0.0),
                        tree_row_h - 2.0 * s,
                    )
                    .fill(&mut rects, 4.0 * s, self.palette.accent);
                    Bounds::new(
                        icon_x + s,
                        y + 2.0 * s,
                        (tree_w - icon_x - 14.0 * s).max(0.0),
                        tree_row_h - 4.0 * s,
                    )
                    .fill(&mut rects, 3.0 * s, self.palette.sidebar);
                } else if base != self.palette.sidebar {
                    Bounds::new(
                        icon_x,
                        y + s,
                        tree_w - icon_x - 12.0 * s,
                        tree_row_h - 2.0 * s,
                    )
                    .fill(&mut rects, 4.0 * s, base);
                }
                if row.directory {
                    labels.push(
                        Bounds::new(icon_x, y, 14.0 * s, tree_row_h)
                            .label(if row.expanded { "▾" } else { "▸" }, self.palette.muted)
                            .centered(),
                    );
                }
                if let Some(rename) = self
                    .tree_rename
                    .as_ref()
                    .filter(|rename| rename.path == row.path)
                {
                    let text_left = self.tree_rename_text_left(row.depth, row.directory);
                    let field_x = (text_left - 3.0 * s).max(icon_x);
                    let field_w = (tree_w - field_x - 10.0 * s).max(10.0 * s);
                    Bounds::new(
                        field_x - s,
                        y + 2.0 * s,
                        field_w + 2.0 * s,
                        tree_row_h - 4.0 * s,
                    )
                    .fill(&mut rects, 4.0 * s, self.palette.accent);
                    Bounds::new(field_x, y + 3.0 * s, field_w, tree_row_h - 6.0 * s).fill(
                        &mut rects,
                        3.0 * s,
                        self.palette.panel,
                    );
                    if !self.preedit.is_empty() {
                        let (start, end) = rename.selection();
                        let composing = format!(
                            "{}{}▏{}",
                            &rename.text[..start],
                            self.preedit,
                            &rename.text[end..]
                        );
                        labels.push(
                            Bounds::new(text_left, y, field_w, tree_row_h)
                                .label(composing, self.palette.text),
                        );
                    } else if let Some(buffer) =
                        self.tree_rename_buffer.as_ref().map(|entry| &entry.3)
                    {
                        let line_h = buffer.metrics().line_height;
                        let text_top = y + (tree_row_h - line_h) * 0.5;
                        let (sel_start, sel_end) = rename.selection();
                        if sel_start != sel_end {
                            for run in buffer.layout_runs() {
                                for glyph in run.glyphs {
                                    if glyph.start < sel_end && glyph.end > sel_start {
                                        rects.push(Rect::new(
                                            text_left + glyph.x,
                                            text_top,
                                            glyph.w,
                                            line_h,
                                            self.palette.selection,
                                        ));
                                    }
                                }
                            }
                        } else if self.blink_on {
                            let mut caret_x = text_left;
                            for run in buffer.layout_runs() {
                                for glyph in run.glyphs {
                                    if glyph.end <= rename.head {
                                        caret_x = text_left + glyph.x + glyph.w;
                                    } else if glyph.start < rename.head {
                                        caret_x = text_left + glyph.x + glyph.w * 0.5;
                                    }
                                }
                            }
                            rects.push(Rect::new(
                                caret_x,
                                text_top,
                                1.5 * s,
                                line_h,
                                self.palette.caret,
                            ));
                        }
                    }
                }
            }
        }
        self.draw_dropdown(&mut rects, menu_w, menu_h);
        let (tree_menu_bounds, tree_menu_labels) = self.draw_tree_menu(&mut rects);
        if let Some(fs) = self.renderer.font_system.as_mut() {
            let all_labels = labels.iter().chain(&tree_menu_labels);
            let used: HashSet<_> = all_labels
                .clone()
                .map(|label| label.text.as_str())
                .collect();
            for cache in self.chrome_cache.values_mut() {
                cache.retain(|text, _| used.contains(text.as_str()));
            }
            for label in all_labels {
                let (size, weight) = match label.style {
                    LabelStyle::Normal => (UI_FONT, Weight::NORMAL),
                    LabelStyle::Strong => (UI_FONT, Weight::BOLD),
                    LabelStyle::Status => (12.0, Weight::NORMAL),
                    LabelStyle::LineNumber => (self.settings.font_size, Weight::NORMAL),
                    LabelStyle::Heading => (25.0, Weight::SEMIBOLD),
                };
                self.chrome_cache
                    .entry(label.style)
                    .or_default()
                    .entry(label.text.clone())
                    .or_insert_with(|| match label.style {
                        LabelStyle::LineNumber => Self::shape_line(
                            fs,
                            &label.text,
                            size * s,
                            size * 1.8 * s,
                            None,
                            self.settings.theme,
                        ),
                        _ => Self::make_label_buffer(fs, &label.text, size, s, weight),
                    });
            }
        }
        let mut right = w - 16.0 * s;
        for (index, label) in labels
            .iter_mut()
            .filter(|l| l.style == LabelStyle::Status)
            .enumerate()
        {
            label.bounds.right = right.round() as i32;
            if index < 3 {
                let buffer = &self.chrome_cache[&LabelStyle::Status][&label.text];
                let left = right - Self::buffer_width(buffer);
                label.bounds.left = left.floor() as i32;
                if index == 2 {
                    self.status_position = left - 5.0 * s..right + 5.0 * s;
                }
                right = left - 20.0 * s;
            }
        }
        // Text areas (built last: they borrow the cache).
        let mut areas: Vec<TextArea<'_>> = Vec::with_capacity((last - first) + 4);
        let text_bounds = TextBounds {
            left: editor_x.ceil() as i32,
            top: top_h as i32,
            right: editor_right as i32,
            bottom: content_bottom as i32,
        };
        for line in first..last {
            if let Some(entry) = self.cache.get(line) {
                let top = line_y(line);
                areas.push(TextArea {
                    buffer: entry,
                    left: editor_x - self.tabs.active.scroll_x_px
                        + self.cache.window(line).map_or(0.0, |w| w.x),
                    top,
                    scale: 1.0,
                    bounds: text_bounds,
                    default_color: self.palette.text,
                    custom_glyphs: &[],
                });
            }
        }
        if menu_h == 0.0 {
            if let Some((x, index)) = self.split_x().zip(self.split_index()) {
                let bounds = TextBounds {
                    left: (x + TEXT_PAD * s) as i32,
                    top: (top_h + line_h) as i32,
                    right: w as i32,
                    bottom: content_bottom as i32,
                };
                areas.extend(self.split.as_ref().unwrap().areas(
                    self.tabs.get(index),
                    line_h,
                    self.visible_count(),
                    bounds,
                    self.palette.text,
                ));
            }
        }
        if let Some(body) = self.terminal_body() {
            areas.extend(self.terminal.areas(body, s));
        }
        areas.extend(
            labels
                .iter()
                .filter_map(|label| Self::label_area(&self.chrome_cache, label)),
        );
        if let Some(tree) = &self.workspace {
            for (slot, index) in tree_rows.enumerate() {
                let top = tree_top + slot as f32 * tree_row_h;
                let renaming = self
                    .tree_rename
                    .as_ref()
                    .is_some_and(|rename| rename.path == tree.rows[index].path);
                let buffer = if renaming && !self.preedit.is_empty() {
                    None
                } else if renaming {
                    self.tree_rename_buffer.as_ref().map(|entry| &entry.3)
                } else {
                    self.tree_cache.get(&index)
                };
                if let Some(buffer) = buffer {
                    areas.push(TextArea {
                        buffer,
                        left: self.tree_rename_text_left(
                            tree.rows[index].depth,
                            tree.rows[index].directory,
                        ),
                        top: top + (tree_row_h - LINE_H.max(tree_font_size) * s) * 0.5,
                        scale: 1.0,
                        bounds: TextBounds {
                            left: 0,
                            top: tree_top as i32,
                            right: (tree_w - 8.0 * s) as i32,
                            bottom: search_top as i32,
                        },
                        default_color: if renaming {
                            self.palette.text
                        } else if self.tabs.active.path.as_ref() == Some(&tree.rows[index].path) {
                            self.palette.selected_text
                        } else {
                            self.palette.muted
                        },
                        custom_glyphs: &[],
                    });
                }
            }
        }
        if menu_h > 0.0 {
            let left = self.menu_left(menu_w);
            let bounds = TextBounds {
                left: left.ceil() as i32,
                top: toolbar_h as i32,
                right: (left + menu_w).floor() as i32,
                bottom: (toolbar_h + menu_h) as i32,
            };
            areas = areas
                .into_iter()
                .flat_map(|area| file_tree::clip_menu(area, bounds))
                .collect();
            for (i, b) in self.menu_cache.iter().enumerate() {
                let command = self.quick_open.as_ref().and_then(|picker| {
                    picker
                        .results
                        .get(picker.visible_start() + i.checked_sub(1)?)?
                        .command
                });
                let disabled = command
                    .or_else(|| self.toolbar_menu?.actions().get(toolbar_start + i).copied())
                    .is_some_and(|command| !self.action_enabled(command));
                areas.push(TextArea {
                    buffer: b,
                    left: left
                        + if i == 0 && self.quick_open.is_some() {
                            33.0 * s
                        } else {
                            12.0 * s
                        },
                    top: toolbar_h + i as f32 * menu_row_h + (menu_row_h - LINE_H * s) * 0.5,
                    scale: 1.0,
                    bounds,
                    default_color: if disabled {
                        self.palette.line_number
                    } else {
                        self.palette.text
                    },
                    custom_glyphs: &[],
                });
            }
        }
        if !self.preedit.is_empty()
            && menu_h == 0.0
            && !self.terminal_active()
            && !self.find_focused
            && self.tree_rename.is_none()
        {
            if let (Some(sel), Some((_, b))) = (sels.first(), &self.preedit_cache) {
                let (line, _) = self.tabs.active.buffer.offset_to_line_col(sel.head);
                let y = line_y(line);
                let x = editor_x + self.x_for_offset(line, sel.head) - self.tabs.active.scroll_x_px;
                areas.push(TextArea {
                    buffer: b,
                    left: x,
                    top: y,
                    scale: 1.0,
                    bounds: text_bounds,
                    default_color: self.palette.text,
                    custom_glyphs: &[],
                });
            }
        }

        if let Some(bounds) = tree_menu_bounds {
            areas = areas
                .into_iter()
                .flat_map(|area| file_tree::clip_menu(area, bounds))
                .collect();
            areas.extend(
                tree_menu_labels
                    .iter()
                    .filter_map(|label| Self::label_area(&self.chrome_cache, label)),
            );
        }
        match self.renderer.render_frame(&rects, &areas) {
            Ok(()) => {
                let now = Instant::now();
                if self.text_ready_ms.is_none() {
                    self.text_ready_ms = Some(elapsed_ms());
                    mark("nib:text_presented");
                }
                if let Some(prev) = self.prev_present.filter(|_| self.bench_target.is_some()) {
                    self.frame_times_ms
                        .push(now.duration_since(prev).as_secs_f64() * 1000.0);
                }
                self.prev_present = Some(now);
                self.presented_frames += 1;
                if perf_enabled() {
                    if let Some(t) = self.pending_input_start.take() {
                        eprintln!(
                            "[perf] input_to_present {:.3} ms (frame work {:.3} ms)",
                            t.elapsed().as_secs_f64() * 1000.0,
                            frame_start.elapsed().as_secs_f64() * 1000.0
                        );
                    } else if let Some(step_ms) = find_step_ms {
                        // Frames driven by the incremental scan (no input):
                        // this is the scan cost a keystroke would also pay.
                        eprintln!(
                            "[perf] find_step {step_ms:.3} ms (scanned to line {})",
                            self.find.scanned_line()
                        );
                    }
                }
                if let Some(target) = self.bench_target {
                    if self.presented_frames >= target {
                        let interactive = self
                            .focused_ms
                            .unwrap_or(0.0)
                            .max(self.text_ready_ms.unwrap_or(f64::NAN));
                        let find_json = if self.find_open {
                            format!(
                                ",\"find_total\":{},\"find_done\":{}",
                                self.find.total, self.find.done
                            )
                        } else {
                            String::new()
                        };
                        println!(
                            "{{\"renderer\":\"nib-wgpu\",\"frames\":{},\"first_frame_ms\":{:.3},\"text_ready_ms\":{:.3},\"interactive_ms\":{:.3}{find_json},\"frame_times_ms\":{:?}}}",
                            self.presented_frames,
                            self.first_frame_ms.unwrap_or(f64::NAN),
                            self.text_ready_ms.unwrap_or(f64::NAN),
                            interactive,
                            self.frame_times_ms.iter().map(|v| (v * 1000.0).round() / 1000.0).collect::<Vec<_>>()
                        );
                        self.should_exit = true;
                    } else {
                        self.window.request_redraw();
                    }
                }
            }
            Err(e) => eprintln!("render failed: {e}"),
        }
    }

    fn ensure_bar(
        cache: &mut Option<(String, CbBuffer)>,
        text: String,
        fs: &mut FontSystem,
        font_size: f32,
        line_height: f32,
    ) {
        let stale = match cache {
            Some((t, _)) => *t != text,
            None => true,
        };
        if stale {
            let b = Self::shape_line(fs, &text, font_size, line_height, None, Theme::Dark);
            *cache = Some((text, b));
        }
    }
}
