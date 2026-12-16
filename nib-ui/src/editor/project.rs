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
}
