use super::*;
use std::process::Command;

impl Editor {
    pub(super) fn refresh_branch(&self) {
        let Some(dir) = self.project_dir.clone() else {
            return;
        };
        let proxy = self.event_proxy.clone();
        let id = self.window.id();
        std::thread::spawn(move || {
            // Let Git handle parent repositories, worktrees and unborn branches.
            let branch = Command::new("git")
                .current_dir(&dir)
                .args(["symbolic-ref", "--quiet", "--short", "HEAD"])
                .output()
                .ok()
                .filter(|output| output.status.success())
                .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_owned());
            let _ = proxy.send_event(Wake::Branch(id, dir, branch));
        });
    }

    pub(super) fn toggle_terminal(&mut self) {
        self.terminal_open = !self.terminal_open;
        self.ensure_cursor_visible();
        self.window.request_redraw();
    }

    pub(super) fn launch_terminal(&mut self) {
        let Some(dir) = self.project_dir.as_deref() else {
            return;
        };
        let mut command = if cfg!(target_os = "macos") {
            let mut open = Command::new("open");
            open.args(["-a", "Terminal"]).arg(dir);
            open
        } else if cfg!(windows) {
            let mut terminal = Command::new("wt.exe");
            terminal.arg("-d").arg(dir);
            terminal
        } else {
            Command::new("x-terminal-emulator")
        };
        match command.current_dir(dir).spawn() {
            Ok(mut child) => {
                std::thread::spawn(move || {
                    let _ = child.wait();
                });
            }
            Err(err) => {
                self.tabs.active.status_error = Some(format!("Could not open terminal: {err}"));
                self.window.request_redraw();
            }
        }
    }

    pub(super) fn terminal_buttons(&self) -> Option<(Bounds, Bounds)> {
        let s = self.scale();
        let height = self.terminal_height();
        if height == 0.0 {
            return None;
        }
        let right = self.editor_right() - 16.0 * s;
        let y = self.search_top() - height + (height - 28.0 * s) / 2.0;
        Some((
            Bounds::new(right - 146.0 * s, y, 116.0 * s, 28.0 * s),
            Bounds::new(right - 20.0 * s, y, 20.0 * s, 28.0 * s),
        ))
    }

    pub(super) fn draw_terminal(&self, rects: &mut Vec<Rect>, labels: &mut Vec<Label>) {
        let Some((open, close)) = self.terminal_buttons() else {
            return;
        };
        let p = self.palette;
        let s = self.scale();
        let x = self.tree_width();
        let width = self.editor_right() - x;
        let y = self.search_top() - self.terminal_height();
        Bounds::new(x, y, width, s).fill(rects, 0.0, p.border);
        let row = Bounds::new(x + 16.0 * s, open.y, open.x - x - 28.0 * s, open.h);
        let directory = self.project_dir.as_deref().map_or_else(
            || "Open a file or folder first".into(),
            |path| fit_monospace(&path.to_string_lossy(), (row.w / (7.0 * s)) as usize),
        );
        labels.push(row.label(directory, p.muted));
        let link = if self.project_dir.is_none() {
            p.line_number
        } else if self.hovered(open) {
            p.link_hover
        } else {
            p.accent_text
        };
        labels.push(open.label("Open in Terminal", link).right_aligned());
        if self.hovered(close) {
            close.fill(rects, 4.0 * s, p.hover);
        }
        labels.push(close.label("×", p.muted).centered());
    }
}
