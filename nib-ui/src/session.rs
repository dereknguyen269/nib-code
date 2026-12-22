use crate::safety;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

const HEADER: &[u8] = b"nib-session-v3\0";
const V2_HEADER: &[u8] = b"nib-session-v2\0";
const RECENT_LIMIT: usize = 8;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Position {
    pub caret: usize,
    pub x: f32,
    pub y: f32,
}

#[derive(Default)]
pub struct Session {
    pub active: Option<PathBuf>,
    pub roots: Vec<PathBuf>,
    pub recent: Vec<(PathBuf, Position)>,
}

impl Session {
    pub fn read() -> Self {
        let dir = safety::support_dir();
        let bytes = fs::read(dir.join("session.txt")).unwrap_or_default();
        let mut session = Self::decode(&bytes);
        if !bytes.starts_with(HEADER) {
            session.roots.extend(
                fs::read(dir.join("workspace.txt"))
                    .ok()
                    .and_then(|bytes| decode_path(&bytes)),
            );
        }
        session
    }

    pub fn write(&self) -> io::Result<()> {
        let bytes = self.encode();
        safety::atomic_write_private(&safety::support_dir().join("session.txt"), |file| {
            file.write_all(&bytes)
        })
    }

    pub fn remember(&mut self, path: PathBuf, position: Position) {
        self.recent.retain(|(recent, _)| *recent != path);
        self.recent.insert(0, (path, position));
        self.recent.truncate(RECENT_LIMIT);
    }

    fn encode(&self) -> Vec<u8> {
        let mut bytes = HEADER.to_vec();
        if let Some(path) = &self.active {
            bytes.extend_from_slice(path.as_os_str().as_encoded_bytes());
        }
        bytes.push(0);
        bytes.extend_from_slice(self.roots.len().to_string().as_bytes());
        bytes.push(0);
        for root in &self.roots {
            bytes.extend_from_slice(root.as_os_str().as_encoded_bytes());
            bytes.push(0);
        }
        for (path, position) in &self.recent {
            bytes.extend_from_slice(
                format!("{}\t{}\t{}\t", position.caret, position.x, position.y).as_bytes(),
            );
            bytes.extend_from_slice(path.as_os_str().as_encoded_bytes());
            bytes.push(0);
        }
        bytes
    }

    fn decode(bytes: &[u8]) -> Self {
        let v3 = bytes.strip_prefix(HEADER);
        let Some(body) = v3.or_else(|| bytes.strip_prefix(V2_HEADER)) else {
            // The original session stored a single path, caret, and vertical scroll.
            let mut session = Self::default();
            if let Ok(text) = std::str::from_utf8(bytes) {
                let mut lines = text.lines();
                if let Some(path) = lines.next().filter(|p| !p.is_empty() && *p != "@untitled") {
                    session.active = Some(PathBuf::from(path));
                    session.remember(
                        std::path::absolute(path).unwrap_or_else(|_| PathBuf::from(path)),
                        Position {
                            caret: lines.next().and_then(|s| s.parse().ok()).unwrap_or(0),
                            x: 0.0,
                            y: scroll(lines.next().unwrap_or_default()),
                        },
                    );
                }
            }
            return session;
        };

        let mut records = body.split(|&byte| byte == 0);
        let active = records.next().and_then(decode_path);
        let roots = if v3.is_some() {
            let count = records
                .next()
                .and_then(|field| std::str::from_utf8(field).ok())
                .and_then(|field| field.parse().ok())
                .unwrap_or(0);
            records
                .by_ref()
                .take(count)
                .filter_map(decode_path)
                .collect()
        } else {
            Vec::new()
        };
        let recent = records
            .filter_map(|record| {
                let mut fields = record.splitn(4, |&byte| byte == b'\t');
                let caret = std::str::from_utf8(fields.next()?).ok()?.parse().ok()?;
                let x = scroll(std::str::from_utf8(fields.next()?).ok()?);
                let y = scroll(std::str::from_utf8(fields.next()?).ok()?);
                Some((decode_path(fields.next()?)?, Position { caret, x, y }))
            })
            .take(RECENT_LIMIT)
            .collect();
        Self {
            active,
            roots,
            recent,
        }
    }
}

pub(crate) fn decode_path(bytes: &[u8]) -> Option<PathBuf> {
    if bytes.is_empty() {
        return None;
    }
    #[cfg(unix)]
    let path = {
        use std::os::unix::ffi::OsStrExt;
        Path::new(std::ffi::OsStr::from_bytes(bytes))
    };
    #[cfg(not(unix))]
    let path = Path::new(std::str::from_utf8(bytes).ok()?);
    Some(path.to_path_buf())
}

fn scroll(value: &str) -> f32 {
    value
        .parse::<f32>()
        .ok()
        .filter(|n| n.is_finite() && *n >= 0.0)
        .unwrap_or(0.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remembers_latest_position_and_bounds_history() {
        let mut session = Session::default();
        for i in 0..12 {
            session.remember(PathBuf::from(format!("file-{i}")), Position::default());
        }
        let path = PathBuf::from("with\tspaces\nand a line break");
        let position = Position {
            caret: 42,
            x: 8.0,
            y: 84.0,
        };
        session.remember(path.clone(), Position::default());
        session.remember(path.clone(), position);
        session.active = Some(path.clone());
        session.roots = ["/first", "/second\nfolder"].map(PathBuf::from).to_vec();

        let reopened = Session::decode(&session.encode());
        assert_eq!(reopened.active, Some(path.clone()));
        assert_eq!(reopened.recent.len(), RECENT_LIMIT);
        assert_eq!(reopened.recent[0], (path, position));
        assert_eq!(reopened.recent, session.recent);
        assert_eq!(reopened.roots, session.roots);
    }

    #[test]
    fn reads_legacy_sessions_and_ignores_invalid_scroll() {
        let session = Session::decode(b"/project/main.rs\n24\nNaN\n");
        assert_eq!(
            session.active.as_deref(),
            Some(Path::new("/project/main.rs"))
        );
        assert_eq!(
            session.recent[0].1,
            Position {
                caret: 24,
                x: 0.0,
                y: 0.0
            }
        );
        assert!(Session::decode(b"@untitled\n0\n0\n").active.is_none());
        let v2 = Session::decode(b"nib-session-v2\0/project/main.rs\0");
        assert_eq!(v2.active.as_deref(), Some(Path::new("/project/main.rs")));
        assert!(v2.roots.is_empty());
    }
}
