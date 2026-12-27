use super::*;
use std::ops::Range;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ToolbarControl {
    Menu(ToolbarMenu),
    Sidebar,
    QuickOpen,
    Find,
}

#[derive(Clone, Copy)]
enum WelcomeAction {
    Folder,
    File,
    Search,
}

const WELCOME_HEIGHT: f32 = 176.0;

const WELCOME_ACTIONS: [(WelcomeAction, &str, &str); 3] = [
    (WelcomeAction::Folder, "Open Folder…", "Shift+O"),
    (WelcomeAction::File, "Open File…", "O"),
    (WelcomeAction::Search, "Quick Open", "P"),
];

#[derive(Clone, Copy)]
pub(super) struct Bounds {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Bounds {
    pub fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        Self { x, y, w, h }
    }

    pub(super) fn right(self) -> f32 {
        self.x + self.w
    }

    pub(super) fn bottom(self) -> f32 {
        self.y + self.h
    }

    pub fn contains(self, x: f32, y: f32) -> bool {
        (self.x..self.right()).contains(&x) && (self.y..self.bottom()).contains(&y)
    }

    pub fn inset(self, x: f32, y: f32) -> Self {
        Self::new(self.x + x, self.y + y, self.w - 2.0 * x, self.h - 2.0 * y)
    }

    pub fn fill(self, rects: &mut Vec<Rect>, radius: f32, color: [f32; 4]) {
        rects.push(Rect::rounded(self.x, self.y, self.w, self.h, radius, color));
    }

    pub fn label(self, text: impl Into<String>, color: Color) -> Label {
        Label::new(text, self.x, self.y, self.right(), self.bottom(), color)
    }
}

#[derive(Clone, Copy)]
enum Icon {
    Sidebar,
    Search,
    Folder,
    File,
}

impl Icon {
    fn draw(self, rects: &mut Vec<Rect>, x: f32, y: f32, s: f32, ink: [f32; 4], paper: [f32; 4]) {
        let mut part = |dx, dy, w, h, radius: f32, color| {
            Bounds::new(x + dx * s, y + dy * s, w * s, h * s).fill(rects, radius * s, color);
        };
        match self {
            Self::Sidebar => {
                part(0.0, 1.0, 15.0, 12.0, 2.5, ink);
                part(1.5, 2.5, 3.0, 9.0, 1.0, paper);
                part(6.0, 2.5, 7.5, 9.0, 1.0, paper);
            }
            Self::Search => {
                part(0.0, 0.0, 11.0, 11.0, 5.5, ink);
                part(1.5, 1.5, 8.0, 8.0, 4.0, paper);
                for step in 0..5 {
                    let offset = step as f32 * 0.8;
                    part(8.5 + offset, 8.5 + offset, 2.1, 2.1, 1.05, ink);
                }
            }
            Self::Folder => {
                part(0.0, 2.0, 6.3, 5.0, 1.5, ink);
                part(0.0, 4.5, 15.0, 9.5, 2.0, ink);
                part(1.4, 6.0, 12.2, 6.5, 1.0, paper);
            }
            Self::File => {
                part(2.0, 0.0, 11.0, 15.0, 2.2, ink);
                part(3.3, 1.3, 8.4, 12.4, 1.0, paper);
                part(5.0, 5.0, 5.0, 1.2, 0.6, ink);
                part(5.0, 8.0, 3.5, 1.2, 0.6, ink);
            }
        }
    }
}

impl Editor {
    fn toolbar_controls(width: f32) -> [(ToolbarControl, Range<f32>); 6] {
        let project_end = (width * 0.19).min(192.0);
        let start = project_end + 173.0;
        let right = width - if width >= 680.0 { 164.0 } else { 60.0 };
        let search_width = (right - start).clamp(0.0, 420.0);
        let search_left = ((width - search_width) * 0.5).max(start);
        [
            (ToolbarControl::Sidebar, 10.0..project_end),
            (
                ToolbarControl::Menu(ToolbarMenu::File),
                project_end..project_end + 42.0,
            ),
            (
                ToolbarControl::Menu(ToolbarMenu::View),
                project_end + 42.0..project_end + 92.0,
            ),
            (
                ToolbarControl::Menu(ToolbarMenu::Window),
                project_end + 92.0..project_end + 161.0,
            ),
            (
                ToolbarControl::QuickOpen,
                search_left..search_left + search_width,
            ),
            (ToolbarControl::Find, right + 8.0..right + 40.0),
        ]
    }

    pub(super) fn toolbar_control_at(&self, x: f32) -> Option<ToolbarControl> {
        let x = x / self.scale();
        Self::toolbar_controls(self.renderer.width as f32 / self.scale())
            .into_iter()
            .find_map(|(control, bounds)| bounds.contains(&x).then_some(control))
    }

    pub(super) fn hovered(&self, bounds: Bounds) -> bool {
        self.cursor_pos
            .is_some_and(|pos| bounds.contains(pos.x as f32, pos.y as f32))
    }

    pub(super) fn menu_left(&self, menu_width: f32) -> f32 {
        let space = (self.renderer.width as f32 - menu_width).max(0.0);
        if self.quick_open.is_some() || self.recent_picker.is_some() {
            return space * 0.5;
        }
        let menu = self.toolbar_menu.unwrap_or(ToolbarMenu::File);
        Self::toolbar_controls(self.renderer.width as f32 / self.scale())
            .into_iter()
            .find(|(control, _)| *control == ToolbarControl::Menu(menu))
            .map_or(0.0, |(_, range)| (range.start * self.scale()).min(space))
    }

    fn draw_toolbar(&self, rects: &mut Vec<Rect>, labels: &mut Vec<Label>) {
        let s = self.scale();
        let w = self.renderer.width as f32;
        let p = self.palette;
        let top = TOP_H * s;
        rects.push(Rect::new(0.0, 0.0, w, top, p.header));
        rects.push(Rect::new(0.0, top - s, w, s, p.border));
        for (control, range) in Self::toolbar_controls(w / s) {
            let bounds = Bounds::new(
                range.start * s,
                10.0 * s,
                (range.end - range.start) * s,
                30.0 * s,
            );
            let hover = self.hovered(bounds);
            let pressed = match control {
                ToolbarControl::Menu(menu) => self.toolbar_menu == Some(menu),
                ToolbarControl::Sidebar => false,
                ToolbarControl::QuickOpen => self.quick_open.is_some(),
                ToolbarControl::Find => self.find_open,
            };
            let base = if hover { p.hover } else { p.header };
            let color = if pressed {
                p.accent_text
            } else if hover {
                p.text
            } else {
                p.muted
            };
            if hover || pressed {
                bounds.fill(rects, 6.0 * s, base);
            }
            match control {
                ToolbarControl::Sidebar => {
                    let name = self
                        .project_dir
                        .as_deref()
                        .and_then(Path::file_name)
                        .and_then(|name| name.to_str())
                        .unwrap_or("Nib");
                    let title = fit_monospace(name, ((bounds.w / s - 35.0) / 7.5) as usize);
                    labels.push(
                        Bounds::new(bounds.x + 6.0 * s, bounds.y, bounds.w - 35.0 * s, bounds.h)
                            .label(title, p.text)
                            .styled(LabelStyle::Strong),
                    );
                    Icon::Sidebar.draw(
                        rects,
                        bounds.right() - 23.0 * s,
                        bounds.y + 8.0 * s,
                        s,
                        if self.sidebar_open {
                            p.accent
                        } else {
                            p.scrollbar
                        },
                        base,
                    );
                }
                ToolbarControl::Menu(menu) => {
                    let title = match menu {
                        ToolbarMenu::File => "File",
                        ToolbarMenu::View => "View",
                        ToolbarMenu::Window => "Window",
                    };
                    labels.push(bounds.label(title, color).centered());
                }
                ToolbarControl::Find => Icon::Search.draw(
                    rects,
                    bounds.x + 9.0 * s,
                    bounds.y + 8.0 * s,
                    s,
                    p.accent,
                    base,
                ),
                ToolbarControl::QuickOpen => {
                    bounds.fill(rects, 6.0 * s, if pressed { p.accent } else { p.border });
                    bounds.inset(s, s).fill(rects, 5.0 * s, base);
                    let title = if bounds.w >= 272.0 * s {
                        "Search files and commands"
                    } else {
                        "Search"
                    };
                    let field = bounds.inset(13.0 * s, 0.0);
                    labels.push(field.label(title, color));
                    if bounds.w >= 145.0 * s {
                        labels.push(field.label(format!("{MOD_KEY}P"), color).right_aligned());
                    }
                }
            }
        }
        if let Some(branch) = self.branch.as_deref().filter(|_| w >= 680.0 * s) {
            labels.push(
                Bounds::new(w - 116.0 * s, 10.0 * s, 100.0 * s, 30.0 * s)
                    .label(fit_monospace(branch, 14), p.muted)
                    .right_aligned(),
            );
        }
    }

    pub(super) fn draw_chrome(&self, rects: &mut Vec<Rect>, labels: &mut Vec<Label>, menu_h: f32) {
        let s = self.scale();
        let (w, h) = (self.renderer.width as f32, self.renderer.height as f32);
        let top = TOP_H * s;
        let tabs_bottom = self.tab_bottom();
        let tree = self.tree_width();
        let bottom = h - STATUS_H * s;
        let p = self.palette;
        self.draw_toolbar(rects, labels);
        rects.push(Rect::new(0.0, top, w, TAB_H * s, p.sidebar));
        rects.push(Rect::new(tree, tabs_bottom - s, w - tree, s, p.border));
        if tree > 0.0 {
            rects.push(Rect::new(0.0, top, tree, bottom - top, p.sidebar));
            let resizing = self.sidebar_drag.is_some()
                || (menu_h == 0.0
                    && self.tree_menu.is_none()
                    && self
                        .cursor_pos
                        .is_some_and(|pos| self.over_sidebar_divider(pos)));
            let border = if resizing { 2.0 * s } else { s };
            rects.push(Rect::new(
                tree - border,
                top,
                border,
                bottom - top,
                if resizing { p.accent } else { p.border },
            ));
            if menu_h == 0.0 {
                let action = Bounds::new(8.0 * s, top + 5.0 * s, tree - 17.0 * s, 28.0 * s);
                let over = self.hovered(action);
                if over {
                    action.fill(rects, 6.0 * s, p.hover);
                }
                let heading = if tree < 145.0 * s {
                    if self.workspace.is_some() {
                        "Files"
                    } else {
                        "Open…"
                    }
                } else if self.workspace.is_some() {
                    "Explorer"
                } else {
                    "Open Folder…"
                };
                labels.push(
                    Bounds::new(16.0 * s, top, tree - 52.0 * s, TAB_H * s)
                        .label(heading, p.text)
                        .styled(LabelStyle::Strong),
                );
                labels.push(
                    Bounds::new(tree - 35.0 * s, top, 24.0 * s, TAB_H * s)
                        .label("+", p.accent_text)
                        .centered(),
                );
            }
        }
        self.draw_tabs(rects, labels);
        self.draw_terminal(rects, labels);
        self.draw_status(rects, labels, menu_h);
        if menu_h == 0.0 {
            self.draw_welcome(rects, labels);
            self.draw_search_bar(rects, labels);
        }
    }

    // Measure only the visible names. Reuse both the shaped text and the
    // resulting bounds for drawing and clicking, including on Retina screens.
    pub(super) fn layout_visible_tabs(&mut self) {
        let s = self.scale();
        let mut x = self.tree_width();
        let (count, max_width, _) = self.tab_layout();
        self.visible_tabs.clear();
        let Some(fs) = self.renderer.font_system.as_mut() else {
            return;
        };
        let cache = self.chrome_cache.entry(LabelStyle::Normal).or_default();
        for slot in 0..count {
            let tab = self.tabs.get(self.first_tab + slot);
            let basename = tab.name();
            let duplicate = (0..self.tabs.len()).any(|index| {
                index != self.first_tab + slot && self.tabs.get(index).name() == basename
            });
            let display = if duplicate {
                if let Some(parent) = tab
                    .path
                    .as_deref()
                    .and_then(Path::parent)
                    .and_then(Path::file_name)
                {
                    format!("{basename} · {}", parent.to_string_lossy())
                } else {
                    format!("{basename} · {}", self.first_tab + slot + 1)
                }
            } else {
                basename.into_owned()
            };
            let name = fit_monospace(&display, ((max_width / s - 36.0) / 7.0) as usize);
            let buffer = cache
                .entry(name.clone())
                .or_insert_with(|| Self::make_ui_buffer(fs, &name, s));
            let width = (Self::buffer_width(buffer).ceil() + 36.0 * s).min(max_width);
            self.visible_tabs
                .push((name, Bounds::new(x, TOP_H * s, width, TAB_H * s)));
            x += width;
        }
    }

    fn draw_tabs(&self, rects: &mut Vec<Rect>, labels: &mut Vec<Label>) {
        let s = self.scale();
        let p = self.palette;
        let top = TOP_H * s;
        let w = self.renderer.width as f32;
        let (_, _, overflow) = self.tab_layout();
        for (slot, (name, bounds)) in self.visible_tabs.iter().enumerate() {
            let index = self.first_tab + slot;
            let tab = self.tabs.get(index);
            let active = index == self.tabs.index;
            let hovered = self.hovered(*bounds);
            if hovered {
                bounds.inset(0.0, s).fill(rects, 0.0, p.hover);
            }
            if active {
                Bounds::new(bounds.x, bounds.bottom() - 3.0 * s, bounds.w, 2.0 * s)
                    .fill(rects, 0.0, p.accent);
            }
            let close = Bounds::new(bounds.right() - 18.0 * s, top, 18.0 * s, TAB_H * s);
            labels.push(
                bounds
                    .inset(18.0 * s, 0.0)
                    .label(name.as_str(), if active { p.text } else { p.muted }),
            );
            if tab.is_modified() && !self.hovered(close) {
                labels.push(close.label("●", p.dirty).centered());
            } else if hovered || active {
                labels.push(
                    close
                        .label(
                            "×",
                            if self.hovered(close) {
                                p.link_hover
                            } else {
                                p.muted
                            },
                        )
                        .centered(),
                );
            }
        }
        for (index, symbol) in ["+", "›", "‹"]
            .into_iter()
            .take(if overflow { 3 } else { 1 })
            .enumerate()
        {
            let bounds = Bounds::new(
                w - (index + 1) as f32 * TAB_BUTTON_W * s,
                top,
                TAB_BUTTON_W * s,
                TAB_H * s,
            );
            if self.hovered(bounds) {
                bounds.inset(3.0 * s, 5.0 * s).fill(rects, 5.0 * s, p.hover);
            }
            labels.push(bounds.label(symbol, p.text).centered());
        }
    }

    fn draw_status(&self, rects: &mut Vec<Rect>, labels: &mut Vec<Label>, menu_h: f32) {
        let s = self.scale();
        let (w, h) = (self.renderer.width as f32, self.renderer.height as f32);
        let y = h - STATUS_H * s;
        let p = self.palette;
        rects.push(Rect::new(0.0, y, w, STATUS_H * s, p.header));
        rects.push(Rect::new(0.0, y, w, s, p.border));
        let (line, col) = self
            .tabs
            .active
            .buffer
            .offset_to_text_column(self.primary_head());
        let language = self
            .tabs
            .active
            .path
            .as_deref()
            .map_or("Plain Text", syntax::language_name);
        let encoding = if self.tabs.active.read_only {
            "Read only"
        } else {
            match self.tabs.active.buffer.new_line_terminator() {
                "\r\n" => "UTF-8 · CRLF",
                "\r" => "UTF-8 · CR",
                _ => "UTF-8 · LF",
            }
        };
        // Place these right-to-left once the proportional text has been shaped.
        let row = Bounds::new(16.0 * s, y, w - 32.0 * s, STATUS_H * s);
        if let Some(message) = &self.tabs.active.status_error {
            let notice = Bounds::new(8.0 * s, y + 2.0 * s, w - 42.0 * s, (STATUS_H - 4.0) * s);
            notice.fill(rects, 4.0 * s, p.panel);
            labels.push(
                notice
                    .inset(6.0 * s, 0.0)
                    .label(format!("Details ›  {message}"), p.warning),
            );
            let close = Bounds::new(w - 30.0 * s, y, 30.0 * s, STATUS_H * s);
            labels.push(close.label("×", p.warning).centered());
            return;
        }
        labels.push(row.label(language, p.muted).styled(LabelStyle::Status));
        labels.push(row.label(encoding, p.muted).styled(LabelStyle::Status));
        let hover = menu_h == 0.0
            && self.cursor_pos.is_some_and(|pos| {
                pos.y as f32 >= y && self.status_position.contains(&(pos.x as f32))
            });
        labels.push(
            row.label(
                format!("Ln {}, Col {}", line + 1, col + 1),
                if hover { p.link_hover } else { p.muted },
            )
            .styled(LabelStyle::Status),
        );
        let details =
            if let Some(details) = self.code_status(line) {
                details
            } else if let Some(request) = &self.definition_pending {
                format!("Finding definition {}…", request.name)
            } else if let Some(hint) = self.find.pending_hint().filter(|_| self.find_open) {
                hint.into()
            } else if self
                .quick_open
                .as_ref()
                .is_some_and(QuickOpen::searching_commands)
            {
                "↑ ↓ Select    Enter Run    Esc Close".into()
            } else if self.quick_open.as_ref().is_some_and(QuickOpen::limited) {
                "More matches; narrow the query · PgUp/PgDn".into()
            } else if self.quick_open.as_ref().is_some_and(|picker| {
                matches!(picker.mode, SearchMode::Functions | SearchMode::Text)
            }) {
                "↑ ↓ Select     Enter Jump     Esc Close".into()
            } else if let Some(picker) = &self.quick_open {
                format!(
                    "{} of {}  ·  PgUp/PgDn  ·  Enter Open",
                    if picker.results.is_empty() {
                        0
                    } else {
                        picker.selected + 1
                    },
                    picker.results.len()
                )
            } else if self.recent_picker.is_some() {
                "↑ ↓ Select     Enter Open     Esc Close".into()
            } else if self.find_open {
                if let Some(error) = &self.find.error {
                    error
                        .lines()
                        .last()
                        .unwrap_or("Invalid regular expression")
                        .into()
                } else if let Some(control) = self
                    .cursor_pos
                    .and_then(|pos| self.find_control_at(pos.x as f32, pos.y as f32))
                {
                    control.label().into()
                } else {
                    self.find.hint().to_owned()
                }
            } else if self.goto.is_some() {
                "Enter Jump     Esc Close".into()
            } else if self.split.is_some() && self.split_x().is_none() {
                "Split paused · Widen window to restore".into()
            } else if self.preview_requested() && self.editor_right() == w {
                "Preview paused · Widen window to restore".into()
            } else if self.terminal_open && self.terminal_height() == 0.0 {
                "Terminal paused · Enlarge window to restore".into()
            } else if self.toolbar_menu.is_some() {
                "↑ ↓ / PgUp PgDn  ·  Enter Run".into()
            } else if self.tabs.active.buffer.selections().len() > 1 {
                format!("{} selections", self.tabs.active.buffer.selections().len())
            } else if let Some((index, _)) = self
                .visible_tabs
                .iter()
                .enumerate()
                .find(|(_, (_, bounds))| self.hovered(*bounds))
            {
                self.tabs
                    .get(self.first_tab + index)
                    .path
                    .as_deref()
                    .map(|p| p.display().to_string())
                    .unwrap_or_default()
            } else {
                String::new()
            };
        labels.push(row.label(details, p.muted).styled(LabelStyle::Status));
    }

    fn show_welcome(&self) -> bool {
        self.tabs.active.is_blank()
            && !self.find_open
            && self.goto.is_none()
            && self.workspace.is_none()
    }

    pub(super) fn minimum_editor_height(&self) -> f32 {
        if self.show_welcome() {
            WELCOME_HEIGHT + 14.0
        } else {
            108.0
        }
    }

    fn welcome_bounds(&self) -> Option<Bounds> {
        if !self.show_welcome() {
            return None;
        }
        let s = self.scale();
        let available = self.editor_right() - self.tree_width();
        let width = (available - 32.0 * s).min(290.0 * s);
        let height = WELCOME_HEIGHT * s;
        let y = self.editor_top() + ((self.text_h_px() - height) * 0.38).max(14.0 * s);
        Some(Bounds::new(
            self.tree_width() + (available - width) * 0.5,
            y,
            width,
            height,
        ))
    }

    fn welcome_row(bounds: Bounds, index: usize, s: f32) -> Bounds {
        Bounds::new(
            bounds.x,
            bounds.y + (65.0 + 37.0 * index as f32) * s,
            bounds.w,
            32.0 * s,
        )
    }

    pub(super) fn click_welcome(&mut self, x: f32, y: f32) -> bool {
        let Some(bounds) = self.welcome_bounds() else {
            return false;
        };
        let Some((action, _, _)) =
            WELCOME_ACTIONS
                .into_iter()
                .enumerate()
                .find_map(|(index, action)| {
                    Self::welcome_row(bounds, index, self.scale())
                        .contains(x, y)
                        .then_some(action)
                })
        else {
            return false;
        };
        match action {
            WelcomeAction::Folder => self.pick_folder(false),
            WelcomeAction::File => self.do_open(),
            WelcomeAction::Search => self.toggle_quick_open(SearchMode::Files),
        }
        true
    }

    fn draw_welcome(&self, rects: &mut Vec<Rect>, labels: &mut Vec<Label>) {
        let Some(bounds) = self.welcome_bounds() else {
            return;
        };
        let s = self.scale();
        let p = self.palette;
        labels.push(
            Bounds::new(bounds.x, bounds.y, bounds.w, 34.0 * s)
                .label("Start editing", p.text)
                .styled(LabelStyle::Heading),
        );
        labels.push(
            Bounds::new(bounds.x, bounds.y + 34.0 * s, bounds.w, 22.0 * s)
                .label("Type here or open a project.", p.muted),
        );
        for (index, (action, title, key)) in WELCOME_ACTIONS.into_iter().enumerate() {
            let row = Self::welcome_row(bounds, index, s);
            let base = if self.hovered(row) {
                p.selection
            } else {
                p.panel
            };
            row.fill(rects, 6.0 * s, base);
            let icon = match action {
                WelcomeAction::Folder => Icon::Folder,
                WelcomeAction::File => Icon::File,
                WelcomeAction::Search => Icon::Search,
            };
            icon.draw(rects, row.x + 10.0 * s, row.y + 9.0 * s, s, p.accent, base);
            labels.push(
                Bounds::new(row.x + 32.0 * s, row.y, row.w - 114.0 * s, row.h).label(
                    title,
                    if self.hovered(row) {
                        p.link_hover
                    } else {
                        p.accent_text
                    },
                ),
            );
            labels.push(
                Bounds::new(row.right() - 77.0 * s, row.y, 67.0 * s, row.h)
                    .label(format!("{MOD_KEY}{key}"), p.muted)
                    .right_aligned(),
            );
        }
    }

    pub(super) fn draw_dropdown(&self, rects: &mut Vec<Rect>, menu_w: f32, menu_h: f32) {
        if menu_h == 0.0 {
            return;
        }
        let s = self.scale();
        let p = self.palette;
        let top = TOP_H * s;
        let left = self.menu_left(menu_w);
        let row_height = self.menu_row_height(self.menu_dimensions().1);
        let panel = Bounds::new(left, top, menu_w, menu_h);
        Bounds::new(left + 2.0 * s, top + 6.0 * s, menu_w, menu_h).fill(rects, 9.0 * s, p.shadow);
        panel.fill(rects, 8.0 * s, p.border);
        panel.inset(s, s).fill(rects, 7.0 * s, p.panel);
        if self.quick_open.is_some() {
            Bounds::new(
                left + 4.0 * s,
                top + 4.0 * s,
                menu_w - 8.0 * s,
                row_height - 8.0 * s,
            )
            .fill(rects, 5.0 * s, p.input);
            Icon::Search.draw(
                rects,
                left + 11.0 * s,
                top + (row_height - 14.0 * s) / 2.0,
                s,
                p.accent,
                p.input,
            );
        }
        let selected = self
            .quick_open
            .as_ref()
            .filter(|picker| !picker.results.is_empty())
            .map(|picker| picker.selected - picker.visible_start() + 1)
            .or_else(|| {
                self.recent_picker
                    .as_ref()
                    .filter(|picker| !picker.paths.is_empty())
                    .map(|picker| picker.selected)
            })
            .or_else(|| {
                self.toolbar_menu
                    .map(|_| self.toolbar_menu_row - self.toolbar_page_start())
            });
        let first_result = usize::from(self.quick_open.is_some());
        for row in first_result..self.menu_dimensions().1 {
            let bounds = Bounds::new(left, top + row as f32 * row_height, menu_w, row_height);
            if self.hovered(bounds) && Some(row) != selected {
                bounds.inset(4.0 * s, 3.0 * s).fill(rects, 5.0 * s, p.hover);
            }
        }
        if let Some(row) = selected {
            Bounds::new(
                left + 4.0 * s,
                top + row as f32 * row_height + 3.0 * s,
                menu_w - 8.0 * s,
                row_height - 6.0 * s,
            )
            .fill(rects, 5.0 * s, p.selection);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_field_shrinks_without_losing_its_padding() {
        for width in [480.0, 679.0, 680.0, 800.0, 1280.0, 1920.0] {
            let (_, field) = Editor::toolbar_controls(width)
                .into_iter()
                .find(|(control, _)| *control == ToolbarControl::QuickOpen)
                .unwrap();
            let size = field.end - field.start;
            assert!((100.0..=420.0).contains(&size));
            if width >= 1280.0 {
                assert_eq!(size, 420.0);
                assert_eq!(field.start + field.end, width);
            }
        }
    }

    #[test]
    fn toolbar_buttons_fit_without_overlapping_at_supported_widths() {
        for width in [480.0, 520.0, 700.0, 1000.0, 1920.0] {
            let controls = Editor::toolbar_controls(width);
            for (_, bounds) in &controls {
                assert!(bounds.start >= 0.0 && bounds.start < bounds.end && bounds.end <= width);
            }
            for pair in controls.windows(2) {
                assert!(pair[0].1.end <= pair[1].1.start, "width: {width}");
            }
        }
    }
}
