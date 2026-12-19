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

#[derive(Default)]
pub(super) struct GitState {
    generation: u64,
    hunks: Vec<(usize, usize, bool)>,
    version: Option<(u64, u64, u64)>,
    displayed: Option<(u64, u64, u64)>,
}

impl Editor {
    pub(super) fn refresh_git_gutter(&mut self) {
        self.git.generation = self.git.generation.wrapping_add(1);
        self.git.hunks.clear();
        self.git.displayed = None;
        let doc = &self.tabs.active;
        self.git.version = Some(git_version(doc));
        let Some(path) = doc
            .path
            .clone()
            .filter(|_| !doc.read_only && doc.buffer.len_bytes() <= definition::MAX_SOURCE_BYTES)
        else {
            return;
        };
        let generation = self.git.generation;
        let lines = doc.buffer.len_lines();
        let unsaved = doc.is_modified().then(|| doc.buffer.rope().clone());
        let proxy = self.event_proxy.clone();
        let id = self.window.id();
        std::thread::spawn(move || {
            let hunks = changed_lines(&path, lines, unsaved.as_ref());
            let _ = proxy.send_event(Wake::GitGutter(id, generation, hunks));
        });
    }

    pub(super) fn refresh_git_if_idle(&mut self, now: Instant) {
        let doc = &self.tabs.active;
        if doc.path.is_some()
            && self.git.version != Some(git_version(doc))
            && now.saturating_duration_since(doc.last_edit) >= Duration::from_millis(450)
        {
            self.refresh_git_gutter();
        }
    }

    pub(super) fn set_git_gutter(&mut self, generation: u64, hunks: Vec<(usize, usize, bool)>) {
        if self.git.generation == generation {
            self.git.hunks = hunks;
            self.git.displayed = self.git.version;
            self.window.request_redraw();
        }
    }

    pub(super) fn git_line(&self, line: usize) -> Option<bool> {
        if self.git.displayed != Some(git_version(&self.tabs.active)) {
            return None;
        }
        let index = self.git.hunks.partition_point(|hunk| hunk.0 <= line);
        self.git
            .hunks
            .get(index.checked_sub(1)?)
            .filter(|hunk| line < hunk.1)
            .map(|hunk| hunk.2)
    }

    pub(super) fn show_git_changes(&mut self) {
        let mut roots = self.workspace_roots();
        if roots.is_empty() {
            roots.extend(
                self.tabs
                    .active
                    .path
                    .as_deref()
                    .and_then(Path::parent)
                    .map(Path::to_owned),
            );
        }
        self.tabs.active.status_error = Some("Reading Git changes…".into());
        let proxy = self.event_proxy.clone();
        let id = self.window.id();
        std::thread::spawn(move || {
            let mut repos = std::collections::BTreeSet::new();
            let mut changes = Vec::new();
            for root in roots {
                let Some(repo) = git_root(&root) else {
                    continue;
                };
                if !repos.insert(repo.clone()) {
                    continue;
                }
                let Some(output) = git(&repo)
                    .args(["status", "--porcelain=v1", "-z", "--untracked-files=all"])
                    .output()
                    .ok()
                    .filter(|out| out.status.success())
                else {
                    continue;
                };
                changes.extend(
                    status_entries(&repo, &output.stdout)
                        .into_iter()
                        .take(1000 - changes.len()),
                );
                if changes.len() == 1000 {
                    break;
                }
            }
            let _ = proxy.send_event(Wake::GitChanges(id, changes));
        });
    }

    pub(super) fn display_git_changes(&mut self, changes: Vec<(PathBuf, String)>) {
        if changes.is_empty() {
            self.tabs.active.status_error = Some("No Git changes found in the workspace.".into());
        } else {
            self.tabs.active.status_error = None;
            self.show_items(
                changes
                    .into_iter()
                    .map(|(path, label)| {
                        use crate::definition::semantic::tools::{Item, Location};
                        let location = path.exists().then_some(Location {
                            path,
                            start: (0, 0),
                            end: (0, 0),
                        });
                        Item {
                            label,
                            location,
                            edit: None,
                        }
                    })
                    .collect(),
            );
        }
        self.window.request_redraw();
    }
}

fn git(directory: &Path) -> Command {
    let mut command = Command::new("git");
    command
        .current_dir(directory)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_LITERAL_PATHSPECS", "1");
    command
}

fn git_root(directory: &Path) -> Option<PathBuf> {
    let output = git(directory)
        .args(["rev-parse", "--show-toplevel"])
        .output()
        .ok()?;
    let bytes = output.stdout.strip_suffix(b"\n").unwrap_or(&output.stdout);
    output
        .status
        .success()
        .then(|| PathBuf::from(path_component(bytes)))
}

fn path_component(bytes: &[u8]) -> std::ffi::OsString {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        std::ffi::OsStr::from_bytes(bytes).to_owned()
    }
    #[cfg(not(unix))]
    String::from_utf8_lossy(bytes).into_owned().into()
}

fn status_entries(repo: &Path, bytes: &[u8]) -> Vec<(PathBuf, String)> {
    let mut entries = Vec::new();
    let mut fields = bytes.split(|byte| *byte == 0);
    while let Some(entry) = fields.next().filter(|entry| entry.len() > 3) {
        let status = &entry[..2];
        let relative = path_component(&entry[3..]);
        let old = status
            .iter()
            .any(|&byte| matches!(byte, b'R' | b'C'))
            .then(|| fields.next().map(path_component))
            .flatten();
        let name = relative.to_string_lossy();
        let label = match old {
            Some(old) => format!(
                "{}  {} → {name}",
                String::from_utf8_lossy(status),
                old.to_string_lossy()
            ),
            None => format!("{}  {name}", String::from_utf8_lossy(status)),
        };
        entries.push((repo.join(relative), label));
        if entries.len() == 1000 {
            break;
        }
    }
    entries
}

fn git_version(doc: &Document) -> (u64, u64, u64) {
    (doc.id, doc.generation, doc.buffer.version())
}

fn changed_lines(
    path: &Path,
    lines: usize,
    unsaved: Option<&nib_core::Rope>,
) -> Vec<(usize, usize, bool)> {
    let Some(repo) = path.parent().and_then(git_root) else {
        return Vec::new();
    };
    let Ok(relative) = path.strip_prefix(&repo) else {
        return Vec::new();
    };
    let has_head = git(&repo)
        .args(["rev-parse", "--verify", "--quiet", "HEAD"])
        .output()
        .is_ok_and(|out| out.status.success());
    let tracked = git(&repo)
        .args(["ls-files", "--"])
        .arg(relative)
        .output()
        .is_ok_and(|out| out.status.success() && !out.stdout.is_empty());
    if !tracked {
        let untracked = git(&repo)
            .args(["status", "--porcelain", "--"])
            .arg(relative)
            .output()
            .is_ok_and(|out| out.status.success() && out.stdout.starts_with(b"??"));
        return if untracked {
            vec![(0, lines, false)]
        } else {
            Vec::new()
        };
    }
    if !has_head {
        return vec![(0, lines, false)];
    }
    if let Some(unsaved) = unsaved {
        return unsaved_hunks(&repo, relative, lines, unsaved).unwrap_or_default();
    }
    let Ok(output) = git(&repo)
        .args([
            "diff",
            "--no-color",
            "--no-ext-diff",
            "--no-textconv",
            "--unified=0",
            "HEAD",
            "--",
        ])
        .arg(relative)
        .output()
    else {
        return Vec::new();
    };
    if !output.status.success() {
        return Vec::new();
    }
    diff_hunks(&output.stdout, lines)
}

fn unsaved_hunks(
    repo: &Path,
    relative: &Path,
    lines: usize,
    unsaved: &nib_core::Rope,
) -> Option<Vec<(usize, usize, bool)>> {
    use std::io::Write;
    let mut object = std::ffi::OsString::from("HEAD:");
    object.push(relative);
    let size = git(repo)
        .args(["cat-file", "-s"])
        .arg(&object)
        .output()
        .ok()?;
    if !size.status.success() {
        return Some(vec![(0, lines, false)]);
    }
    let size: usize = std::str::from_utf8(&size.stdout)
        .ok()?
        .trim()
        .parse()
        .ok()?;
    if size > definition::MAX_SOURCE_BYTES {
        return None;
    }
    let original = git(repo)
        .args(["cat-file", "blob"])
        .arg(object)
        .output()
        .ok()?;
    if !original.status.success() {
        return None;
    }
    let mut before = tempfile::NamedTempFile::new().ok()?;
    before.write_all(&original.stdout).ok()?;
    let mut after = tempfile::NamedTempFile::new().ok()?;
    for chunk in unsaved.chunks() {
        after.write_all(chunk.as_bytes()).ok()?;
    }
    let diff = git(repo)
        .args([
            "diff",
            "--no-index",
            "--no-ext-diff",
            "--no-textconv",
            "--no-color",
            "--unified=0",
            "--",
        ])
        .arg(before.path())
        .arg(after.path())
        .output()
        .ok()?;
    matches!(diff.status.code(), Some(0 | 1)).then(|| diff_hunks(&diff.stdout, lines))
}

fn diff_hunks(output: &[u8], lines: usize) -> Vec<(usize, usize, bool)> {
    let mut hunks: Vec<_> = String::from_utf8_lossy(output)
        .lines()
        .filter_map(|line| parse_hunk(line, lines))
        .collect();
    hunks.sort_unstable();
    hunks
}

fn parse_hunk(line: &str, lines: usize) -> Option<(usize, usize, bool)> {
    let mut parts = line.strip_prefix("@@ ")?.split_whitespace();
    parts.next()?.strip_prefix('-')?;
    let new = parts.next()?.strip_prefix('+')?;
    let (start, count) = new.split_once(',').unwrap_or((new, "1"));
    let start: usize = start.parse().ok()?;
    let count: usize = count.parse().ok()?;
    let line = if count == 0 {
        start.min(lines.saturating_sub(1))
    } else {
        start.saturating_sub(1)
    };
    Some((
        line,
        line.saturating_add(count.max(1)).min(lines),
        count == 0,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gutter_reports_unsaved_changes_without_writing_the_worktree() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().canonicalize().unwrap();
        let path = root.join("example.rs");
        let saved = "fn one() {}\nfn two() {}\n";
        fs::write(&path, saved).unwrap();
        for args in [
            &["init", "--quiet"][..],
            &["add", "--", "example.rs"],
            &[
                "-c",
                "user.name=Nib Test",
                "-c",
                "user.email=nib@example.test",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "--quiet",
                "-m",
                "Initial",
            ],
        ] {
            assert!(git(&root).args(args).output().unwrap().status.success());
        }
        assert!(changed_lines(&path, 3, None).is_empty());
        let buffer = Buffer::from_text("fn one() {}\nfn changed() {}\n");
        assert_eq!(
            changed_lines(&path, 3, Some(buffer.rope())),
            vec![(1, 2, false)]
        );
        assert_eq!(fs::read_to_string(path).unwrap(), saved);
    }

    #[test]
    fn parses_git_rename_and_deletion_markers() {
        let root = Path::new("/project");
        let entries = status_entries(root, b"R  new name.rs\0old name.rs\0?? scratch.rs\0");
        assert_eq!(
            entries[0],
            (
                root.join("new name.rs"),
                "R   old name.rs → new name.rs".to_owned()
            )
        );
        assert_eq!(entries[1].0, root.join("scratch.rs"));
        assert_eq!(parse_hunk("@@ -2,4 +2,0 @@ text", 3), Some((2, 3, true)));
        assert_eq!(parse_hunk("@@ -10 +10,3 @@ text", 20), Some((9, 12, false)));
    }
}
