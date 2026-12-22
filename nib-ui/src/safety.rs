use nib_core::Buffer;
use std::cell::RefCell;
use std::collections::HashSet;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};

pub fn support_dir() -> PathBuf {
    if cfg!(target_os = "macos") {
        std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."))
            .join("Library/Application Support/Nib")
    } else {
        std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                std::env::var_os("HOME")
                    .map(PathBuf::from)
                    .unwrap_or_else(|| PathBuf::from("."))
                    .join(".config")
            })
            .join("nib")
    }
}

pub fn recovery_path(path: &Path) -> PathBuf {
    let mut hash = 0xcbf29ce484222325u64;
    for byte in path.to_string_lossy().bytes() {
        hash = (hash ^ u64::from(byte)).wrapping_mul(0x100000001b3);
    }
    support_dir()
        .join("recovery")
        .join(format!("{hash:016x}.txt"))
}

thread_local! {
    static LIVE_RECOVERY: RefCell<HashSet<PathBuf>> = RefCell::default();
}

// Two editor windows can open the same file, but only one owns its named snapshot.
pub struct NamedRecovery(PathBuf);

impl NamedRecovery {
    pub fn claim(path: PathBuf) -> Option<Self> {
        let claimed = LIVE_RECOVERY.with(|live| live.borrow_mut().insert(path.clone()));
        if claimed {
            Some(Self(path))
        } else {
            None
        }
    }

    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for NamedRecovery {
    fn drop(&mut self) {
        LIVE_RECOVERY.with(|live| live.borrow_mut().remove(&self.0));
    }
}

pub fn atomic_save(buffer: &Buffer, path: &Path) -> io::Result<()> {
    let target;
    let path = match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_symlink() => {
            target = fs::canonicalize(path)?;
            target.as_path()
        }
        Ok(_) => path,
        Err(err) if err.kind() == io::ErrorKind::NotFound => path,
        Err(err) => return Err(err),
    };
    atomic_write(path, |file| buffer.write_to(file))
}

pub fn atomic_write(
    path: &Path,
    write: impl FnOnce(&mut File) -> io::Result<()>,
) -> io::Result<()> {
    atomic_write_with_mode(path, false, write)
}

/// App-owned state must remain private, including when replacing an older
/// snapshot written with more permissive permissions.
pub fn atomic_write_private(
    path: &Path,
    write: impl FnOnce(&mut File) -> io::Result<()>,
) -> io::Result<()> {
    atomic_write_with_mode(path, true, write)
}

fn private_dir(path: &Path) -> io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    builder.mode(0o700);
    builder.create(path)?;
    if !fs::symlink_metadata(path)?.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Private storage must be a real directory",
        ));
    }
    #[cfg(unix)]
    fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    Ok(())
}

/// Also protect pre-existing snapshots that were created by earlier versions.
pub fn protect_private_storage() -> io::Result<()> {
    let root = support_dir();
    private_dir(&root)?;
    for name in ["drafts", "recovery"] {
        let dir = root.join(name);
        if dir.exists() {
            private_dir(&dir)?;
        }
    }
    Ok(())
}

fn atomic_write_with_mode(
    path: &Path,
    private: bool,
    write: impl FnOnce(&mut File) -> io::Result<()>,
) -> io::Result<()> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    if private {
        private_dir(parent)?;
    } else {
        fs::create_dir_all(parent)?;
    }
    let mut n = 0u32;
    let (tmp, mut file) = loop {
        let candidate = parent.join(format!(".{name}.nib-{}-{n}.tmp", std::process::id()));
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        // Never expose data while the temp file is being written, even when
        // the final destination is an existing world-readable document.
        #[cfg(unix)]
        options.mode(0o600);
        match options.open(&candidate) {
            Ok(f) => break (candidate, f),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => n += 1,
            Err(e) => return Err(e),
        }
    };
    // A hard-linked file must keep its inode, or the other names silently
    // stop seeing edits when the temp file is renamed over it.
    #[cfg(unix)]
    let hard_linked = !private && fs::metadata(path).is_ok_and(|meta| meta.nlink() > 1);
    #[cfg(not(unix))]
    let hard_linked = false;
    let result = (|| {
        write(&mut file)?;
        file.flush()?;
        file.sync_all()?;
        if !private {
            if let Ok(meta) = fs::metadata(path) {
                fs::set_permissions(&tmp, meta.permissions())?;
            }
        }
        if hard_linked {
            // The temp file is fully written and synced first, so a failed
            // write never truncates the original; only then copy it back
            // into the existing inode (preserving links and metadata).
            drop(file);
            let mut source = File::open(&tmp)?;
            let mut dest = OpenOptions::new().write(true).open(path)?;
            dest.seek(SeekFrom::Start(0))?;
            let copied = io::copy(&mut source, &mut dest)?;
            dest.set_len(copied)?;
            dest.flush()?;
            dest.sync_all()?;
            fs::remove_file(&tmp)?;
            return Ok(());
        }
        if !private {
            copy_xattrs_and_acl(path, &tmp);
        }
        fs::rename(&tmp, path)?;
        if let Ok(dir) = File::open(parent) {
            let _ = dir.sync_all();
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(tmp);
    }
    result
}

/// Best-effort copy of Finder tags and other extended attributes plus the
/// ACL from the file being replaced onto its replacement. Without this the
/// rename in `atomic_write` would silently drop them on every save.
/// Failures (e.g. an attribute `copyfile` refuses) must not fail a save
/// whose data is already safely written to the temp file.
#[cfg(target_os = "macos")]
fn copy_xattrs_and_acl(from: &Path, to: &Path) {
    use std::ffi::{c_char, c_int, c_void, CString};
    use std::os::unix::ffi::OsStrExt;
    use std::ptr::null_mut;

    // COPYFILE_ACL | COPYFILE_XATTR; deliberately excludes COPYFILE_DATA
    // and COPYFILE_STAT so the temp file's contents and permissions stand.
    const COPYFILE_ACL: u32 = 1 << 0;
    const COPYFILE_XATTR: u32 = 1 << 2;
    extern "C" {
        fn copyfile(
            from: *const c_char,
            to: *const c_char,
            state: *mut c_void,
            flags: u32,
        ) -> c_int;
    }
    let (Ok(from), Ok(to)) = (
        CString::new(from.as_os_str().as_bytes()),
        CString::new(to.as_os_str().as_bytes()),
    ) else {
        return;
    };
    // SAFETY: both paths are NUL-terminated strings that outlive the call,
    // a NULL state is documented, and the flags only copy metadata.
    unsafe {
        copyfile(
            from.as_ptr(),
            to.as_ptr(),
            null_mut(),
            COPYFILE_ACL | COPYFILE_XATTR,
        );
    }
}

#[cfg(not(target_os = "macos"))]
fn copy_xattrs_and_acl(_from: &Path, _to: &Path) {}

pub type FileStamp = (u64, Option<SystemTime>);

pub fn file_stamp(path: &Path) -> io::Result<FileStamp> {
    let m = fs::metadata(path)?;
    Ok((m.len(), m.modified().ok()))
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    #[test]
    fn temp_permissions_are_private_before_writing_and_existing_mode_is_preserved() -> io::Result<()>
    {
        let folder = tempfile::tempdir()?;
        let path = folder.path().join("document.txt");
        fs::write(&path, "old")?;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o640))?;
        atomic_write(&path, |file| {
            assert_eq!(file.metadata()?.permissions().mode() & 0o777, 0o600);
            file.write_all(b"new")
        })?;
        assert_eq!(fs::metadata(&path)?.permissions().mode() & 0o777, 0o640);
        assert_eq!(fs::read_to_string(&path)?, "new");
        Ok(())
    }

    #[test]
    fn private_snapshot_replaces_old_permissive_permissions() -> io::Result<()> {
        let folder = tempfile::tempdir()?;
        let parent = folder.path().join("recovery");
        fs::create_dir(&parent)?;
        fs::set_permissions(&parent, fs::Permissions::from_mode(0o755))?;
        let path = parent.join("secret.txt");
        fs::write(&path, "old secret")?;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644))?;
        atomic_write_private(&path, |file| {
            assert_eq!(file.metadata()?.permissions().mode() & 0o777, 0o600);
            file.write_all(b"new secret")
        })?;
        assert_eq!(fs::metadata(&parent)?.permissions().mode() & 0o777, 0o700);
        assert_eq!(fs::metadata(&path)?.permissions().mode() & 0o777, 0o600);
        assert_eq!(fs::read_to_string(&path)?, "new secret");
        Ok(())
    }

    #[test]
    fn private_snapshot_does_not_follow_a_symlink() -> io::Result<()> {
        let folder = tempfile::tempdir()?;
        let target = folder.path().join("original.txt");
        let link = folder.path().join("snapshot.txt");
        fs::write(&target, "original")?;
        symlink(&target, &link)?;
        atomic_write_private(&link, |file| file.write_all(b"snapshot"))?;
        assert_eq!(fs::read_to_string(&target)?, "original");
        assert!(!fs::symlink_metadata(&link)?.is_symlink());
        assert_eq!(fs::read_to_string(&link)?, "snapshot");
        Ok(())
    }

    #[test]
    fn atomic_save_updates_the_target_and_keeps_the_link() -> io::Result<()> {
        let folder = tempfile::tempdir()?;
        let target = folder.path().join("main.rs");
        let link = folder.path().join("alias.rs");
        fs::write(&target, "old contents")?;
        symlink("main.rs", &link)?;

        atomic_save(&Buffer::from_text("updated contents"), &link)?;
        assert_eq!(fs::read_link(&link)?, Path::new("main.rs"));
        assert_eq!(fs::read_to_string(&target)?, "updated contents");
        Ok(())
    }

    #[test]
    fn atomic_save_keeps_hard_links_pointing_at_the_saved_file() -> io::Result<()> {
        let folder = tempfile::tempdir()?;
        let target = folder.path().join("main.rs");
        let alias = folder.path().join("alias.rs");
        fs::write(&target, "old contents that are longer")?;
        fs::hard_link(&target, &alias)?;
        let inode = fs::metadata(&target)?.ino();

        // Shorter contents also prove the in-place write truncates.
        atomic_save(&Buffer::from_text("new"), &target)?;

        assert_eq!(fs::metadata(&target)?.ino(), inode);
        assert_eq!(fs::metadata(&alias)?.ino(), inode);
        assert_eq!(fs::metadata(&target)?.nlink(), 2);
        assert_eq!(fs::read_to_string(&target)?, "new");
        assert_eq!(fs::read_to_string(&alias)?, "new");
        Ok(())
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn atomic_save_preserves_extended_attributes() -> io::Result<()> {
        use std::process::Command;
        let folder = tempfile::tempdir()?;
        let target = folder.path().join("tagged.rs");
        fs::write(&target, "old contents")?;
        assert!(Command::new("xattr")
            .args(["-w", "user.nibtest", "kept", target.to_str().unwrap()])
            .status()?
            .success());

        atomic_save(&Buffer::from_text("updated contents"), &target)?;

        assert_eq!(fs::read_to_string(&target)?, "updated contents");
        let out = Command::new("xattr")
            .args(["-p", "user.nibtest", target.to_str().unwrap()])
            .output()?;
        assert!(out.status.success());
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "kept");
        Ok(())
    }

    #[test]
    fn atomic_save_keeps_a_dangling_link_when_saving_fails() -> io::Result<()> {
        let folder = tempfile::tempdir()?;
        let link = folder.path().join("alias.rs");
        symlink("missing.rs", &link)?;

        assert_eq!(
            atomic_save(&Buffer::new(), &link).unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
        assert_eq!(fs::read_link(&link)?, Path::new("missing.rs"));
        Ok(())
    }
}
