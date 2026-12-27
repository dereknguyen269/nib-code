use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Command {
    NewFile,
    ToggleComment,
    JumpBracket,
    Completion,
    Hover,
    Diagnostics,
    ShowProblems,
    FocusExplorer,
    Format,
    References,
    RenameSymbol,
    ResetWorkspaceTrust,
    SplitEditor,
    SwapSplit,
    GitChanges,

    OpenFile,
    OpenFolder,
    RecentFiles,
    OpenTabs,
    Save,
    CloseTab,
    CloseOtherTabs,
    MoveTabLeft,
    MoveTabRight,
    Find,
    FindInProject,
    GoToLine,
    Reload,
    GoToDefinition,
    SearchFunctions,
    ToggleSidebar,
    IncreaseTextSize,
    DecreaseTextSize,
    ResetTextSize,
    SetTheme(Theme),
    SwitchTheme,
    #[cfg(target_os = "macos")]
    ToggleMarkdownPreview,
    #[cfg(target_os = "macos")]
    ToggleRemoteMarkdownImages,
    ToggleTerminal,
    NewTerminal,
    OpenTerminal,
    NewWindow,
    OpenFolderInNewWindow,
    CloseWindow,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ToolbarMenu {
    File,
    View,
    Window,
}

impl ToolbarMenu {
    pub(super) fn commands() -> impl Iterator<Item = Command> {
        [Self::File, Self::View, Self::Window]
            .into_iter()
            .flat_map(|menu| menu.actions().iter().copied())
            .chain([
                Command::SwitchTheme,
                Command::ToggleComment,
                Command::JumpBracket,
                Command::Completion,
                Command::Hover,
                Command::Diagnostics,
                Command::ShowProblems,
                Command::FocusExplorer,
                Command::Format,
                Command::References,
                Command::RenameSymbol,
            ])
    }

    pub(super) fn actions(self) -> &'static [Command] {
        match self {
            Self::File => &[
                Command::NewFile,
                Command::OpenFile,
                Command::OpenFolder,
                Command::RecentFiles,
                Command::OpenTabs,
                Command::Save,
                Command::CloseTab,
                Command::CloseOtherTabs,
                Command::MoveTabLeft,
                Command::MoveTabRight,
                Command::Find,
                Command::FindInProject,
                Command::GoToLine,
                Command::Reload,
                Command::GoToDefinition,
                Command::SearchFunctions,
                Command::ResetWorkspaceTrust,
            ],
            Self::View => &[
                Command::ToggleSidebar,
                #[cfg(target_os = "macos")]
                Command::ToggleMarkdownPreview,
                #[cfg(target_os = "macos")]
                Command::ToggleRemoteMarkdownImages,
                Command::IncreaseTextSize,
                Command::DecreaseTextSize,
                Command::ResetTextSize,
                Command::SetTheme(Theme::Light),
                Command::SetTheme(Theme::Dark),
                Command::ToggleTerminal,
                Command::NewTerminal,
                Command::OpenTerminal,
                Command::SplitEditor,
                Command::SwapSplit,
                Command::GitChanges,
            ],
            Self::Window => &[
                Command::NewWindow,
                Command::OpenFolderInNewWindow,
                Command::CloseWindow,
            ],
        }
    }
}

impl Command {
    pub fn label(self) -> &'static str {
        match self {
            Self::NewFile => "New File",
            Self::ToggleComment => "Toggle Line Comment",
            Self::JumpBracket => "Jump to Matching Bracket",
            Self::Completion => "Show Completions",
            Self::Hover => "Show Symbol Information",
            Self::Diagnostics => "Show Diagnostics",
            Self::ShowProblems => "Problems in Current File…",
            Self::FocusExplorer => "Focus Explorer",
            Self::Format => "Format Document",
            Self::References => "Find References",
            Self::RenameSymbol => "Rename Symbol…",
            Self::ResetWorkspaceTrust => "Reset Workspace Trust",
            Self::SplitEditor => "Toggle Split Editor",
            Self::SwapSplit => "Switch Split Pane",
            Self::GitChanges => "Show Git Changes",

            Self::OpenFile => "Open File…",
            Self::OpenFolder => "Open Folder…",
            Self::RecentFiles => "Recent Files…",
            Self::OpenTabs => "Open Tabs…",
            Self::Save => "Save",
            Self::CloseTab => "Close Tab",
            Self::CloseOtherTabs => "Close Other Tabs…",
            Self::MoveTabLeft => "Move Tab Left",
            Self::MoveTabRight => "Move Tab Right",
            Self::Find => "Find in File",
            Self::FindInProject => "Find in Project…",
            Self::GoToLine => "Go to Line…",
            Self::Reload => "Reload from Disk…",
            Self::GoToDefinition => "Go to Definition",
            Self::SearchFunctions => "Search Functions…",
            Self::ToggleSidebar => "Toggle Sidebar",
            Self::IncreaseTextSize => "Increase Editor Text Size",
            Self::DecreaseTextSize => "Decrease Editor Text Size",
            Self::ResetTextSize => "Reset Editor Text Size",
            Self::SetTheme(Theme::Light) => "Color Theme: Light",
            Self::SetTheme(Theme::Dark) => "Color Theme: Dark",
            Self::SwitchTheme => "Switch Color Theme",
            #[cfg(target_os = "macos")]
            Self::ToggleMarkdownPreview => "Toggle Markdown Preview",
            #[cfg(target_os = "macos")]
            Self::ToggleRemoteMarkdownImages => "Toggle Remote Markdown Images",
            Self::ToggleTerminal => "Toggle Terminal Panel",
            Self::NewTerminal => "New Terminal",
            Self::OpenTerminal => "Open in Terminal",
            Self::NewWindow => "New Window",
            Self::OpenFolderInNewWindow => "Open Folder in New Window…",
            Self::CloseWindow => "Close Window",
        }
    }

    pub(super) fn shortcut(self) -> &'static str {
        match self {
            Self::NewFile => "N",
            Self::ToggleComment => "/",
            Self::Completion => "Ctrl+Space",
            Self::OpenFile => "O",
            Self::OpenFolder => "Shift+O",
            Self::RecentFiles => "E",
            Self::Save => "S",
            Self::CloseTab => "W",
            Self::Find => "F",
            Self::FindInProject => "Shift+F",
            Self::GoToLine => "L",
            Self::GoToDefinition => "F12",
            Self::SearchFunctions => "T",
            Self::ToggleSidebar => "B",
            Self::ToggleTerminal => "Ctrl+`",
            Self::NewTerminal => "Ctrl+Shift+`",
            #[cfg(target_os = "macos")]
            Self::ToggleMarkdownPreview => "Shift+M",
            Self::IncreaseTextSize => "=",
            Self::DecreaseTextSize => "−",
            Self::ResetTextSize => "0",
            Self::NewWindow => "Shift+N",
            Self::CloseWindow => "Shift+W",
            _ => "",
        }
    }
}

impl Editor {
    pub(super) fn choose_toolbar_action(&mut self, index: usize) {
        let Some(menu) = self.toolbar_menu.take() else {
            return;
        };
        if let Some(&command) = menu.actions().get(index) {
            self.run_action(command);
        }
    }

    pub(super) fn action_enabled(&self, command: Command) -> bool {
        match command {
            Command::Save | Command::ToggleComment | Command::Format | Command::RenameSymbol => {
                !self.tabs.active.read_only
            }
            Command::Reload => self.tabs.active.path.is_some(),
            Command::CloseOtherTabs => self.tabs.len() > 1,
            Command::MoveTabLeft => self.tabs.index > 0,
            Command::MoveTabRight => self.tabs.index + 1 < self.tabs.len(),
            Command::IncreaseTextSize => self.settings.font_size < MAX_FONT_SIZE,
            Command::DecreaseTextSize => self.settings.font_size > MIN_FONT_SIZE,
            Command::ResetTextSize => self.settings.font_size != DEFAULT_FONT_SIZE,
            Command::OpenTerminal => self.project_dir.is_some(),
            #[cfg(target_os = "macos")]
            Command::ToggleMarkdownPreview => {
                self.markdown_preview.is_some() || self.markdown_path().is_some()
            }
            #[cfg(target_os = "macos")]
            Command::ToggleRemoteMarkdownImages => {
                self.markdown_preview.is_some() && self.markdown_path().is_some()
            }
            _ => true,
        }
    }

    pub(super) fn run_action(&mut self, command: Command) {
        if !self.action_enabled(command) {
            self.window.request_redraw();
            return;
        }
        match command {
            Command::NewFile => self.new_file(),
            Command::ToggleComment => self.toggle_comment(),
            Command::JumpBracket => self.jump_to_bracket(),
            Command::Completion => {
                self.run_code_tool(crate::definition::semantic::tools::Action::Complete)
            }
            Command::Hover => self.run_code_tool(crate::definition::semantic::tools::Action::Hover),
            Command::ShowProblems => self.show_problems(),
            Command::FocusExplorer => self.focus_explorer(),
            Command::Diagnostics => {
                self.run_code_tool(crate::definition::semantic::tools::Action::Diagnose)
            }
            Command::Format => {
                self.run_code_tool(crate::definition::semantic::tools::Action::Format {
                    tab_size: self.tabs.active.indent.width,
                    spaces: self.tabs.active.indent.unit.starts_with(' '),
                })
            }
            Command::References => {
                self.run_code_tool(crate::definition::semantic::tools::Action::References)
            }
            Command::RenameSymbol => self.rename_prompt(),
            Command::ResetWorkspaceTrust => self.reset_workspace_trust(),
            Command::SplitEditor => self.toggle_split(),
            Command::SwapSplit => self.swap_split(),
            Command::GitChanges => self.show_git_changes(),

            Command::OpenFile => self.do_open(),
            Command::OpenFolder => self.pick_folder(false),
            Command::RecentFiles => self.toggle_recent_picker(),
            Command::OpenTabs => self.show_open_tabs(),
            Command::Save => self.do_save(),
            Command::CloseTab => self.close_tab(self.tabs.index),
            Command::CloseOtherTabs => self.close_other_tabs(),
            Command::MoveTabLeft => self.move_active_tab(false),
            Command::MoveTabRight => self.move_active_tab(true),
            Command::Find => self.open_find(false),
            Command::FindInProject => self.toggle_quick_open(SearchMode::Text),
            Command::GoToLine => self.open_goto(),
            Command::Reload => self.reload_from_disk(),
            Command::GoToDefinition => self.go_to_definition(),
            Command::SearchFunctions => self.toggle_quick_open(SearchMode::Functions),
            Command::ToggleSidebar => self.toggle_sidebar(),
            Command::IncreaseTextSize => self.set_editor_font_size(self.settings.font_size + 1.0),
            Command::DecreaseTextSize => self.set_editor_font_size(self.settings.font_size - 1.0),
            Command::ResetTextSize => self.set_editor_font_size(DEFAULT_FONT_SIZE),
            Command::SwitchTheme => self.run_action(Command::SetTheme(match self.settings.theme {
                Theme::Dark => Theme::Light,
                Theme::Light => Theme::Dark,
            })),
            Command::SetTheme(theme) => {
                let _ = self
                    .event_proxy
                    .send_event(Wake::SetTheme(self.window.id(), theme));
            }
            #[cfg(target_os = "macos")]
            Command::ToggleMarkdownPreview => {
                let _ = self
                    .event_proxy
                    .send_event(Wake::ToggleMarkdownPreview(self.window.id()));
            }
            #[cfg(target_os = "macos")]
            Command::ToggleRemoteMarkdownImages => self.toggle_remote_markdown_images(),
            Command::ToggleTerminal => self.toggle_terminal(),
            Command::NewTerminal => self.new_terminal(),
            Command::OpenTerminal => self.launch_terminal(),
            Command::NewWindow => self.new_window(None),
            Command::OpenFolderInNewWindow => self.pick_folder(true),
            Command::CloseWindow => self.close_window(),
        }
        self.window.request_redraw();
    }
}
