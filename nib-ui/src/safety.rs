use nib_core::Buffer;
use std::cell::RefCell;
use std::collections::HashSet;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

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
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    fs::create_dir_all(parent)?;
    let mut n = 0u32;
    let (tmp, mut file) = loop {
        let candidate = parent.join(format!(".{name}.nib-{}-{n}.tmp", std::process::id()));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(f) => break (candidate, f),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => n += 1,
            Err(e) => return Err(e),
        }
    };
    let result = (|| {
        write(&mut file)?;
        file.flush()?;
        file.sync_all()?;
        if let Ok(meta) = fs::metadata(path) {
            fs::set_permissions(&tmp, meta.permissions())?;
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

pub type FileStamp = (u64, Option<SystemTime>);

pub fn file_stamp(path: &Path) -> io::Result<FileStamp> {
    let m = fs::metadata(path)?;
    Ok((m.len(), m.modified().ok()))
}

pub fn is_newer(a: FileStamp, b: FileStamp) -> bool {
    matches!((a.1, b.1), (Some(a), Some(b)) if a > b)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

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
