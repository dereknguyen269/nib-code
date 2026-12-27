use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

pub struct Row {
    pub path: PathBuf,
    pub depth: usize,
    pub directory: bool,
    pub expanded: bool,
}

pub struct Workspace {
    pub rows: Vec<Row>,
    pub scroll_rows: f32,
    /// Mtimes of the expanded directories as last read from disk. A directory's
    /// mtime changes when entries are added, removed, or renamed directly in
    /// it, so comparing against it detects external changes to the listing.
    expanded_stamp: Vec<(PathBuf, Option<SystemTime>)>,
}

impl Workspace {
    pub fn open(path: PathBuf) -> io::Result<Self> {
        let mut workspace = Self {
            rows: Vec::new(),
            scroll_rows: 0.0,
            expanded_stamp: Vec::new(),
        };
        workspace.add(path)?;
        Ok(workspace)
    }

    pub fn roots(&self) -> impl Iterator<Item = &Path> {
        self.rows
            .iter()
            .filter(|row| row.depth == 0)
            .map(|row| row.path.as_path())
    }

    pub fn root_for(&self, path: &Path) -> Option<&Path> {
        self.roots()
            .filter(|root| path.starts_with(root))
            .max_by_key(|root| root.as_os_str().len())
    }

    pub fn add(&mut self, path: PathBuf) -> io::Result<()> {
        let canonical = fs::canonicalize(&path)?;
        if self
            .roots()
            .any(|root| root == path || fs::canonicalize(root).is_ok_and(|root| root == canonical))
        {
            return Ok(());
        }
        let index = self.rows.len();
        self.rows.push(Row {
            path,
            depth: 0,
            directory: true,
            expanded: false,
        });
        if let Err(err) = self.toggle(index) {
            self.rows.pop();
            return Err(err);
        }
        Ok(())
    }

    pub fn reveal(&mut self, path: &Path, visible: usize) -> io::Result<bool> {
        let Some(root) = self.root_for(path).map(Path::to_path_buf) else {
            return Ok(false);
        };
        // Only open paths already inside a workspace. Expand ancestors in
        // order, without traversing unrelated branches or following symlinks.
        let mut ancestors: Vec<_> = path
            .ancestors()
            .skip(1)
            .take_while(|parent| parent.starts_with(&root))
            .collect();
        ancestors.reverse();
        for ancestor in ancestors {
            let Some(index) = self.rows.iter().position(|row| row.path == ancestor) else {
                return Ok(false);
            };
            if self.rows[index].directory && !self.rows[index].expanded {
                self.toggle(index)?;
            }
        }
        let Some(index) = self.rows.iter().position(|row| row.path == path) else {
            return Ok(false);
        };
        let first = self.first_row();
        if index < first {
            self.scroll_rows = index as f32;
        } else if index >= first + visible {
            self.scroll_rows = index.saturating_add(1).saturating_sub(visible) as f32;
        }
        self.scroll(0.0, visible);
        Ok(true)
    }

    pub fn remove(&mut self, path: &Path) {
        if let Some(index) = self
            .rows
            .iter()
            .position(|row| row.depth == 0 && row.path == path)
        {
            let end = self.subtree_end(index);
            self.rows.drain(index..end);
            self.capture_expanded_stamp();
        }
    }

    fn subtree_end(&self, index: usize) -> usize {
        let depth = self.rows[index].depth;
        index
            + 1
            + self.rows[index + 1..]
                .iter()
                .take_while(|row| row.depth > depth)
                .count()
    }

    pub fn refresh(&mut self, moved: Option<(&Path, &Path)>, visible: usize) -> io::Result<()> {
        let mut error = None;
        let mut index = 0;
        while index < self.rows.len() {
            let end = self.subtree_end(index);
            let rebase = |path: &Path| {
                moved
                    .and_then(|(old, new)| relocated_path(path, old, new))
                    .unwrap_or_else(|| path.to_path_buf())
            };
            let root = rebase(&self.rows[index].path);
            let mut expanded: std::collections::HashSet<_> = self.rows[index..end]
                .iter()
                .filter(|row| row.expanded)
                .map(|row| rebase(&row.path))
                .collect();
            if let Some((_, new)) = moved {
                expanded.extend(
                    new.ancestors()
                        .skip(1)
                        .take_while(|path| path.starts_with(&root))
                        .map(Path::to_path_buf),
                );
            }
            let mut refreshed = match Self::open(root) {
                Ok(tree) => tree,
                Err(err) => {
                    error.get_or_insert(err);
                    index = end;
                    continue;
                }
            };
            if !expanded.contains(&refreshed.rows[0].path) {
                refreshed.toggle_inner(0)?;
            }
            let mut child = 1;
            while child < refreshed.rows.len() {
                let row = &refreshed.rows[child];
                if row.directory && expanded.contains(&row.path) {
                    if let Err(err) = refreshed.toggle_inner(child) {
                        error.get_or_insert(err);
                    }
                }
                child += 1;
            }
            let len = refreshed.rows.len();
            self.rows.splice(index..end, refreshed.rows);
            index += len;
        }
        self.scroll(0.0, visible);
        self.capture_expanded_stamp();
        error.map_or(Ok(()), Err)
    }

    /// Refresh only expanded subtrees whose directory listing changed. A
    /// dirty ancestor subsumes its dirty descendants; untouched siblings
    /// retain their rows and expansion state.
    pub fn refresh_changed(&mut self, visible: usize) -> io::Result<bool> {
        let stamps: std::collections::HashMap<_, _> = self
            .expanded_stamp
            .iter()
            .map(|(path, stamp)| (path.clone(), *stamp))
            .collect();
        let mut index = 0;
        let mut changed = false;
        let mut error = None;
        while index < self.rows.len() {
            let row = &self.rows[index];
            if !row.expanded
                || !row.directory
                || stamps
                    .get(&row.path)
                    .is_some_and(|stamp| *stamp == dir_stamp(&row.path))
            {
                index += 1;
                continue;
            }
            let end = self.subtree_end(index);
            let depth = row.depth;
            let expanded: std::collections::HashSet<_> = self.rows[index..end]
                .iter()
                .filter(|row| row.expanded)
                .map(|row| row.path.clone())
                .collect();
            let mut refreshed = match Self::open(row.path.clone()) {
                Ok(tree) => tree,
                Err(err) => {
                    error.get_or_insert(err);
                    index = end;
                    continue;
                }
            };
            let mut child = 1;
            while child < refreshed.rows.len() {
                let row = &refreshed.rows[child];
                if row.directory && expanded.contains(&row.path) {
                    if let Err(err) = refreshed.toggle_inner(child) {
                        error.get_or_insert(err);
                    }
                }
                child += 1;
            }
            let len = refreshed.rows.len();
            for row in &mut refreshed.rows {
                row.depth += depth;
            }
            self.rows.splice(index..end, refreshed.rows);
            changed = true;
            index += len;
        }
        if changed {
            self.scroll(0.0, visible);
        }
        // Capture fresh stamps once, not once for every expanded descendant.
        if changed || error.is_some() {
            self.capture_expanded_stamp();
        }
        error.map_or(Ok(changed), Err)
    }

    /// True when an expanded directory gained, lost, or renamed an entry on
    /// disk since the listing was last read. Collapsed directories are not
    /// listed, and expanding one re-reads it, so they need no check.
    #[cfg(test)]
    pub fn expanded_stale(&self) -> bool {
        let mut stamped = self.expanded_stamp.iter();
        let changed = self
            .rows
            .iter()
            .filter(|row| row.expanded && row.directory)
            .any(|row| {
                stamped
                    .next()
                    .is_none_or(|(path, stamp)| path != &row.path || *stamp != dir_stamp(&row.path))
            });
        changed || stamped.next().is_some()
    }

    fn capture_expanded_stamp(&mut self) {
        self.expanded_stamp = expanded_stamp(&self.rows);
    }

    pub fn first_row(&self) -> usize {
        self.scroll_rows as usize
    }

    pub fn scroll(&mut self, rows: f32, visible: usize) {
        self.scroll_rows =
            (self.scroll_rows + rows).clamp(0.0, self.rows.len().saturating_sub(visible) as f32);
    }

    pub fn toggle(&mut self, index: usize) -> io::Result<()> {
        self.toggle_inner(index)?;
        self.capture_expanded_stamp();
        Ok(())
    }

    fn toggle_inner(&mut self, index: usize) -> io::Result<()> {
        let row = &self.rows[index];
        if row.expanded {
            let end = self.subtree_end(index);
            self.rows.drain(index + 1..end);
            self.rows[index].expanded = false;
            return Ok(());
        }
        let mut children = Vec::new();
        for entry in fs::read_dir(&row.path)? {
            let entry = entry?;
            let kind = entry.file_type()?;
            if kind.is_dir() || kind.is_file() || (kind.is_symlink() && entry.path().is_file()) {
                children.push(Row {
                    path: entry.path(),
                    depth: row.depth + 1,
                    directory: kind.is_dir(),
                    expanded: false,
                });
            }
        }
        children.sort_unstable_by(|a, b| {
            b.directory
                .cmp(&a.directory)
                .then_with(|| a.path.file_name().cmp(&b.path.file_name()))
        });
        self.rows.splice(index + 1..index + 1, children);
        self.rows[index].expanded = true;
        Ok(())
    }
}

fn expanded_stamp(rows: &[Row]) -> Vec<(PathBuf, Option<SystemTime>)> {
    rows.iter()
        .filter(|row| row.expanded && row.directory)
        .map(|row| (row.path.clone(), dir_stamp(&row.path)))
        .collect()
}

fn dir_stamp(path: &Path) -> Option<SystemTime> {
    fs::metadata(path).and_then(|meta| meta.modified()).ok()
}

fn ignored_directory(name: &str) -> bool {
    matches!(
        name,
        ".git"
            | ".svn"
            | ".hg"
            | "node_modules"
            | "bower_components"
            | "target"
            | ".venv"
            | "venv"
            | "__pycache__"
            | ".mypy_cache"
            | ".pytest_cache"
            | ".ruff_cache"
            | ".tox"
            | "tmp"
            | "temp"
            | "log"
            | "logs"
            | "vendor"
            | "dist"
            | "build"
            | "out"
            | "coverage"
            | ".nyc_output"
            | ".cache"
            | ".next"
            | ".nuxt"
            | ".svelte-kit"
            | ".angular"
            | ".parcel-cache"
            | ".turbo"
            | ".gradle"
            | ".idea"
            | ".vscode"
            | ".bundle"
            | ".ruby-lsp"
            | ".terraform"
            | "Pods"
            | "DerivedData"
            | "storage"
    )
}

pub fn scan_files(root: &Path) -> (Vec<PathBuf>, bool) {
    scan_folders(&[root.to_path_buf()])
}

pub fn scan_folders(roots: &[PathBuf]) -> (Vec<PathBuf>, bool) {
    const ENTRY_LIMIT: usize = 20_000;
    let Some((first, others)) = roots.split_first() else {
        return (Vec::new(), false);
    };
    let mut walker = ignore::WalkBuilder::new(first);
    for root in others {
        walker.add(root);
    }
    walker
        .hidden(false)
        .follow_links(false)
        .require_git(false)
        .git_global(false)
        .add_custom_ignore_filename(".nibignore")
        .filter_entry(|entry| {
            entry.depth() == 0
                || !entry.file_type().is_some_and(|kind| kind.is_dir())
                || !entry.file_name().to_str().is_some_and(ignored_directory)
        });
    let mut files = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut visited = 0;
    for entry in walker.build().flatten() {
        let path = entry.path().to_path_buf();
        if entry.depth() == 0 || !seen.insert(path.clone()) {
            continue;
        }
        if visited == ENTRY_LIMIT {
            return (files, true);
        }
        visited += 1;
        if entry.file_type().is_some_and(|kind| kind.is_file()) {
            files.push(path);
        }
    }
    (files, false)
}

pub fn relocated_path(path: &Path, old: &Path, new: &Path) -> Option<PathBuf> {
    let suffix = path.strip_prefix(old).ok()?;
    if suffix.as_os_str().is_empty() {
        Some(new.to_path_buf())
    } else {
        Some(new.join(suffix))
    }
}

pub fn rename_target(path: &Path, name: &str) -> io::Result<PathBuf> {
    use std::path::Component;
    let mut components = Path::new(name).components();
    if !name.trim().is_empty()
        && !name.chars().any(char::is_control)
        && matches!(components.next(), Some(Component::Normal(part)) if part == name)
        && components.next().is_none()
    {
        return Ok(path.with_file_name(name));
    }
    Err(io::Error::new(
        io::ErrorKind::InvalidInput,
        "Enter a single file or folder name.",
    ))
}

pub fn move_entry(from: &Path, to: &Path) -> io::Result<()> {
    if from == to {
        return Ok(());
    }
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    {
        use rustix::fs::{renameat_with, RenameFlags, CWD};
        renameat_with(CWD, from, CWD, to, RenameFlags::NOREPLACE).map_err(Into::into)
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Storage::FileSystem::MoveFileW;
        let to_wide = |path: &Path| {
            path.as_os_str()
                .encode_wide()
                .chain(Some(0))
                .collect::<Vec<_>>()
        };
        // Both buffers are NUL-terminated and live for the duration of the call.
        if unsafe { MoveFileW(to_wide(from).as_ptr(), to_wide(to).as_ptr()) } != 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
    {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "Moving files is unavailable on this platform.",
        ))
    }
}

pub fn delete_entry(path: &Path) -> io::Result<()> {
    let is_directory = fs::symlink_metadata(path)?.is_dir();
    #[cfg(target_os = "macos")]
    {
        use objc2_foundation::{NSFileManager, NSURL};
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;
        use std::ptr::NonNull;
        let path = CString::new(path.as_os_str().as_bytes())?;
        // The C string remains valid while Foundation creates the URL.
        let url = unsafe {
            NSURL::fileURLWithFileSystemRepresentation_isDirectory_relativeToURL(
                NonNull::new(path.as_ptr().cast_mut()).unwrap(),
                is_directory,
                None,
            )
        };
        NSFileManager::defaultManager()
            .trashItemAtURL_resultingItemURL_error(&url, None)
            .map_err(|err| io::Error::other(err.to_string()))
    }
    #[cfg(not(target_os = "macos"))]
    {
        if is_directory {
            fs::remove_dir_all(path)
        } else {
            fs::remove_file(path)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reveal_expands_only_ancestors_and_scrolls_to_file() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("root");
        let deep = root.join("a/b");
        fs::create_dir_all(&deep).unwrap();
        fs::create_dir_all(root.join("other")).unwrap();
        let file = deep.join("main.rs");
        fs::write(&file, "").unwrap();
        let mut tree = Workspace::open(root.clone()).unwrap();
        assert!(tree.reveal(&file, 2).unwrap());
        let index = tree.rows.iter().position(|row| row.path == file).unwrap();
        assert!((tree.first_row()..tree.first_row() + 2).contains(&index));
        assert!(
            !tree
                .rows
                .iter()
                .find(|r| r.path == root.join("other"))
                .unwrap()
                .expanded
        );
        assert!(!tree.reveal(&temp.path().join("outside"), 2).unwrap());
    }

    #[test]
    fn workspace_scan_skips_generated_directories_but_keeps_source() -> io::Result<()> {
        let root = tempfile::tempdir()?;
        fs::create_dir_all(root.path().join("src"))?;
        fs::write(root.path().join("src/main.rs"), "fn main() {}")?;
        for dir in ["tmp/cache", "log", "vendor/gem", "node_modules/pkg", "dist"] {
            fs::create_dir_all(root.path().join(dir))?;
            fs::write(root.path().join(dir).join("generated.txt"), "generated")?;
        }
        let (files, limited) = scan_folders(&[root.path().to_path_buf()]);
        assert!(!limited);
        assert_eq!(files, vec![root.path().join("src/main.rs")]);
        Ok(())
    }

    #[test]
    fn workspace_scan_honors_gitignore_nested_rules_and_nibignore() -> io::Result<()> {
        let root = tempfile::tempdir()?;
        let dir = root.path();
        fs::create_dir_all(dir.join("src"))?;
        fs::write(dir.join(".gitignore"), "*.secret\n!keep.secret\n")?;
        fs::write(dir.join(".nibignore"), "local-only.txt\n")?;
        fs::write(dir.join("src/.gitignore"), "nested.txt\n")?;
        for path in [
            "a.secret",
            "keep.secret",
            "local-only.txt",
            "src/nested.txt",
            "src/main.rs",
            ".editorconfig",
        ] {
            fs::write(dir.join(path), "text")?;
        }
        let (files, limited) = scan_folders(&[dir.to_path_buf()]);
        assert!(!limited);
        for excluded in ["a.secret", "local-only.txt", "src/nested.txt"] {
            assert!(
                !files.contains(&dir.join(excluded)),
                "{excluded} was not excluded"
            );
        }
        for included in ["keep.secret", "src/main.rs", ".editorconfig"] {
            assert!(
                files.contains(&dir.join(included)),
                "{included} was excluded"
            );
        }
        Ok(())
    }

    #[test]
    fn folders_expand_on_demand_and_collapse_their_descendants() -> io::Result<()> {
        let root = tempfile::tempdir()?;
        fs::create_dir_all(root.path().join("src/nested"))?;
        fs::write(root.path().join("src/nested/index.rs"), "")?;
        fs::write(root.path().join("README.md"), "")?;
        let mut tree = Workspace::open(root.path().to_path_buf())?;
        assert_eq!(tree.rows.len(), 3);
        assert!(tree.rows[1].path.ends_with("src"));
        assert!(tree.rows[2].path.ends_with("README.md"));
        tree.toggle(1)?;
        tree.toggle(2)?;
        assert!(tree.rows[3].path.ends_with("index.rs"));
        assert_eq!(tree.rows[3].depth, 3);
        tree.toggle(1)?;
        assert_eq!(tree.rows.len(), 3);
        Ok(())
    }

    #[test]
    fn project_roots_survive_refresh_and_can_be_removed_independently() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let first = temp.path().join("first");
        let second = temp.path().join("second");
        fs::create_dir(&first)?;
        fs::create_dir(&second)?;
        fs::write(first.join("a.rs"), "")?;
        fs::write(second.join("b.rs"), "")?;
        let mut tree = Workspace::open(first.clone())?;
        assert!(tree.add(temp.path().join("missing")).is_err());
        tree.add(second.clone())?;
        tree.add(second.clone())?;
        tree.toggle(0)?;
        tree.refresh(None, 10)?;
        assert_eq!(
            tree.roots().collect::<Vec<_>>(),
            [first.as_path(), second.as_path()]
        );
        assert!(!tree.rows[0].expanded);
        assert_eq!(tree.root_for(&second.join("b.rs")), Some(second.as_path()));
        tree.remove(&second);
        assert_eq!(tree.rows.len(), 1);
        assert_eq!(tree.rows[0].path, first);
        Ok(())
    }

    #[test]
    fn refresh_keeps_moved_subtrees_expanded_and_shows_their_new_parent() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        let from = root.join("src");
        let to = root.join("dest/src");
        fs::create_dir_all(from.join("nested"))?;
        fs::create_dir(root.join("dest"))?;
        fs::write(from.join("nested/file.rs"), "")?;
        let mut tree = Workspace::open(root.to_path_buf())?;
        tree.toggle(2)?;
        tree.toggle(3)?;
        move_entry(&from, &to)?;
        tree.refresh(Some((&from, &to)), 10)?;
        assert!(tree
            .rows
            .iter()
            .any(|row| row.path == to.join("nested/file.rs")));
        assert!(!tree.rows.iter().any(|row| row.path.starts_with(&from)));
        Ok(())
    }

    #[test]
    fn incremental_refresh_preserves_sibling_subtrees_and_depth() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path().to_path_buf();
        for name in ["a", "b"] {
            fs::create_dir(root.join(name))?;
            fs::write(root.join(name).join("old.rs"), "")?;
        }
        let mut tree = Workspace::open(root.clone())?;
        tree.toggle(1)?;
        let sibling = tree
            .rows
            .iter()
            .position(|r| r.path == root.join("b"))
            .unwrap();
        tree.toggle(sibling)?;
        fs::write(root.join("a/new.rs"), "")?;
        assert!(tree.refresh_changed(10)?);
        assert!(tree
            .rows
            .iter()
            .any(|r| r.path == root.join("a/new.rs") && r.depth == 2));
        assert!(tree
            .rows
            .iter()
            .any(|r| r.path == root.join("b/old.rs") && r.depth == 2));
        assert!(!tree.refresh_changed(10)?);
        Ok(())
    }

    #[test]
    fn external_changes_to_expanded_folders_are_detected_and_refreshed() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path().to_path_buf();
        fs::create_dir(root.join("src"))?;
        fs::write(root.join("src/main.rs"), "")?;
        let mut tree = Workspace::open(root.clone())?;
        tree.toggle(1)?;
        assert!(!tree.expanded_stale());

        // Additions and removals in expanded folders need no manual refresh.
        fs::write(root.join("new.rs"), "")?;
        fs::create_dir(root.join("pkg"))?;
        assert!(tree.expanded_stale());
        tree.refresh(None, 10)?;
        assert!(!tree.expanded_stale());
        assert!(tree.rows.iter().any(|row| row.path == root.join("new.rs")));
        assert!(tree.rows.iter().any(|row| row.path == root.join("pkg")));

        fs::write(root.join("src/lib.rs"), "")?;
        assert!(tree.expanded_stale());
        tree.refresh(None, 10)?;
        assert!(tree
            .rows
            .iter()
            .any(|row| row.path == root.join("src/lib.rs")));

        fs::remove_file(root.join("new.rs"))?;
        fs::remove_dir_all(root.join("pkg"))?;
        assert!(tree.expanded_stale());
        tree.refresh(None, 10)?;
        assert!(!tree.expanded_stale());
        assert!(!tree.rows.iter().any(|row| row.path == root.join("new.rs")));
        assert!(!tree.rows.iter().any(|row| row.path == root.join("pkg")));
        Ok(())
    }

    #[test]
    fn changes_inside_collapsed_folders_wait_for_expansion() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path().to_path_buf();
        fs::create_dir(root.join("src"))?;
        let mut tree = Workspace::open(root.clone())?;
        assert!(!tree.expanded_stale());

        fs::write(root.join("src/main.rs"), "")?;
        assert!(!tree.expanded_stale());
        tree.toggle(1)?;
        assert!(tree
            .rows
            .iter()
            .any(|row| row.path == root.join("src/main.rs")));
        assert!(!tree.expanded_stale());
        Ok(())
    }

    #[test]
    fn moves_reject_name_conflicts_without_changing_either_item() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let from = temp.path().join("original");
        let to = temp.path().join("existing");
        fs::write(&from, "source")?;
        fs::write(&to, "destination")?;
        assert_eq!(
            move_entry(&from, &to).unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        assert_eq!(fs::read_to_string(&from)?, "source");
        assert_eq!(fs::read_to_string(&to)?, "destination");
        assert!(rename_target(&from, "../escape").is_err());
        assert!(rename_target(&from, "name/").is_err());
        assert_eq!(
            rename_target(&from, "file with spaces")?,
            temp.path().join("file with spaces")
        );
        Ok(())
    }

    #[test]
    fn renames_can_change_only_the_case_of_a_name() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let from = temp.path().join("lowercase");
        let to = temp.path().join("Lowercase");
        fs::write(&from, "source")?;
        move_entry(&from, &to)?;
        assert_eq!(
            fs::read_dir(temp.path())?.next().unwrap()?.file_name(),
            "Lowercase"
        );
        assert_eq!(fs::read_to_string(to)?, "source");
        Ok(())
    }
}
