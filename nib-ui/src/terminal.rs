//! PTY ownership and terminal emulation, independent of the editor and GPU.
//! Output is parsed off the UI thread; only a bounded screen is copied for drawing.
use portable_pty::{native_pty_system, Child, CommandBuilder, MasterPty, PtySize};
use std::io::{Read, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};

const SCROLLBACK: usize = 5_000;
const MAX_INPUT: usize = 1024 * 1024;

#[derive(Default)]
struct Replies(Vec<u8>);

impl vt100::Callbacks for Replies {
    fn unhandled_csi(
        &mut self,
        screen: &mut vt100::Screen,
        first: Option<u8>,
        _: Option<u8>,
        params: &[&[u16]],
        command: char,
    ) {
        if first.is_some() {
            return;
        }
        match (command, params.first().and_then(|p| p.first()).copied()) {
            ('n', Some(5)) => self.0.extend_from_slice(b"\x1b[0n"),
            ('n', Some(6)) => {
                let (row, col) = screen.cursor_position();
                self.0
                    .extend_from_slice(format!("\x1b[{};{}R", row + 1, col + 1).as_bytes());
            }
            ('c', None | Some(0)) => self.0.extend_from_slice(b"\x1b[?1;2c"),
            _ => {}
        }
    }
}

struct State {
    parser: vt100::Parser<Replies>,
    status: Option<String>,
}

pub(crate) struct Terminal {
    master: Box<dyn MasterPty + Send>,
    child: Arc<Mutex<Box<dyn Child + Send + Sync>>>,
    input: mpsc::SyncSender<Vec<u8>>,
    state: Arc<Mutex<State>>,
    pending: Arc<AtomicBool>,
    size: (u16, u16),
    pub directory: std::path::PathBuf,
}

pub(crate) struct Snapshot {
    pub cells: Vec<Vec<vt100::Cell>>,
    pub cursor: Option<(u16, u16)>,
    pub application_cursor: bool,
    pub bracketed_paste: bool,
    pub scrolled: bool,
    pub status: Option<String>,
    pub contents: String,
}

impl Terminal {
    pub fn spawn(
        directory: &Path,
        rows: u16,
        cols: u16,
        ready: impl Fn() + Send + Sync + 'static,
    ) -> Result<Self, String> {
        // Resolve the account's login shell even when a Dock launch has no SHELL.
        let mut command = CommandBuilder::new_default_prog();
        command.cwd(directory);
        command.env("TERM", "xterm-256color");
        command.env("COLORTERM", "truecolor");
        command.env("TERM_PROGRAM", "Nib");
        // A GUI launch must not inherit stale dimensions from its parent terminal.
        command.env_remove("COLUMNS");
        command.env_remove("LINES");
        Self::spawn_command(directory, rows, cols, command, Arc::new(ready))
    }

    pub(crate) fn spawn_command(
        directory: &Path,
        rows: u16,
        cols: u16,
        command: CommandBuilder,
        ready: Arc<dyn Fn() + Send + Sync>,
    ) -> Result<Self, String> {
        let (rows, cols) = (rows.max(1), cols.max(1));
        let pair = native_pty_system()
            .openpty(pty_size(rows, cols))
            .map_err(|e| e.to_string())?;
        let mut reader = pair.master.try_clone_reader().map_err(|e| e.to_string())?;
        let mut writer = pair.master.take_writer().map_err(|e| e.to_string())?;
        let child = pair
            .slave
            .spawn_command(command)
            .map_err(|e| e.to_string())?;
        drop(pair.slave);
        let child = Arc::new(Mutex::new(child));
        let state = Arc::new(Mutex::new(State {
            parser: vt100::Parser::new_with_callbacks(rows, cols, SCROLLBACK, Replies::default()),
            status: None,
        }));
        let pending = Arc::new(AtomicBool::new(false));
        // At most 8 MiB of queued paste/input. Never block the editor on a busy child.
        let (input, receiver) = mpsc::sync_channel::<Vec<u8>>(8);
        let writer_state = state.clone();
        let writer_pending = pending.clone();
        let writer_ready = ready.clone();
        std::thread::spawn(move || {
            for bytes in receiver {
                if let Err(error) = writer.write_all(&bytes).and_then(|_| writer.flush()) {
                    writer_state.lock().unwrap().status = Some(format!("Terminal input: {error}"));
                    wake(&writer_pending, &writer_ready);
                    break;
                }
            }
        });
        let read_state = state.clone();
        let read_pending = pending.clone();
        let read_ready = ready.clone();
        let replies = input.clone();
        std::thread::spawn(move || {
            let mut bytes = [0; 8192];
            loop {
                match reader.read(&mut bytes) {
                    Ok(0) => break,
                    Ok(count) => {
                        let mut state = read_state.lock().unwrap();
                        state.parser.process(&bytes[..count]);
                        let response = std::mem::take(&mut state.parser.callbacks_mut().0);
                        drop(state);
                        if !response.is_empty() {
                            let _ = replies.try_send(response);
                        }
                        wake(&read_pending, &read_ready);
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    // Unix PTYs can report EIO when the slave closes, including normal exit.
                    Err(_) => break,
                }
            }
            wake(&read_pending, &read_ready);
        });
        let wait_state = state.clone();
        let wait_pending = pending.clone();
        let wait_child = child.clone();
        std::thread::spawn(move || {
            // Drop and the reaper share this lock, so a reaped PID can never be
            // signalled after the OS may have assigned it to another process.
            let status = loop {
                let result = wait_child.lock().unwrap().try_wait();
                match result {
                    Ok(Some(status)) => {
                        break format!("Shell exited ({status}). Use Restart to start a new shell.")
                    }
                    Err(error) => {
                        break format!("Shell stopped: {error}. Use Restart to try again.")
                    }
                    Ok(None) => std::thread::sleep(std::time::Duration::from_millis(50)),
                }
            };
            wait_state.lock().unwrap().status = Some(status);
            wake(&wait_pending, &ready);
        });
        Ok(Self {
            master: pair.master,
            child,
            input,
            state,
            pending,
            size: (rows, cols),
            directory: directory.to_path_buf(),
        })
    }

    pub fn snapshot(&self) -> Snapshot {
        self.pending.store(false, Ordering::Release);
        let state = self.state.lock().unwrap();
        let screen = state.parser.screen();
        let (rows, cols) = screen.size();
        Snapshot {
            cells: (0..rows)
                .map(|row| {
                    (0..cols)
                        .filter_map(|col| screen.cell(row, col).cloned())
                        .collect()
                })
                .collect(),
            cursor: (!screen.hide_cursor() && screen.scrollback() == 0 && state.status.is_none())
                .then(|| screen.cursor_position()),
            application_cursor: screen.application_cursor(),
            bracketed_paste: screen.bracketed_paste(),
            scrolled: screen.scrollback() > 0,
            status: state.status.clone(),
            contents: screen.contents(),
        }
    }

    pub fn resize(&mut self, rows: u16, cols: u16) -> Result<(), String> {
        let size = (rows.max(1), cols.max(1));
        if size != self.size {
            self.master
                .resize(pty_size(size.0, size.1))
                .map_err(|e| e.to_string())?;
            self.state
                .lock()
                .unwrap()
                .parser
                .screen_mut()
                .set_size(size.0, size.1);
            self.size = size;
        }
        Ok(())
    }

    pub fn write(&self, bytes: Vec<u8>) -> Result<(), String> {
        if bytes.len() > MAX_INPUT {
            return Err("Paste exceeds the terminal's 1 MiB input limit.".into());
        }
        self.input.try_send(bytes).map_err(|e| -> String {
            match e {
                mpsc::TrySendError::Full(_) => {
                    "Terminal is busy; try again when it has consumed its input.".into()
                }
                mpsc::TrySendError::Disconnected(_) => {
                    "Terminal input is closed. Use Restart to start a new shell.".into()
                }
            }
        })?;
        self.state
            .lock()
            .unwrap()
            .parser
            .screen_mut()
            .set_scrollback(0);
        Ok(())
    }

    pub fn scroll(&self, lines: i32) {
        let mut state = self.state.lock().unwrap();
        let screen = state.parser.screen_mut();
        let offset = screen.scrollback().saturating_add_signed(lines as isize);
        screen.set_scrollback(offset);
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        let mut child = self.child.lock().unwrap();
        if matches!(child.try_wait(), Ok(None)) {
            let _ = child.kill();
        }
    }
}

fn pty_size(rows: u16, cols: u16) -> PtySize {
    PtySize {
        rows,
        cols,
        pixel_width: 0,
        pixel_height: 0,
    }
}

fn wake(pending: &AtomicBool, ready: &Arc<dyn Fn() + Send + Sync>) {
    if !pending.swap(true, Ordering::AcqRel) {
        ready();
    }
}

/// Encode keyboard input using the terminal's current cursor-key mode.
pub(crate) fn key_bytes(
    key: &winit::keyboard::Key,
    text: Option<&str>,
    control: bool,
    alt: bool,
    shift: bool,
    application_cursor: bool,
) -> Option<Vec<u8>> {
    use winit::keyboard::{Key, NamedKey};
    let modifier = 1 + u8::from(shift) + 2 * u8::from(alt) + 4 * u8::from(control);
    let cursor_key = match key {
        Key::Named(NamedKey::ArrowUp) => Some('A'),
        Key::Named(NamedKey::ArrowDown) => Some('B'),
        Key::Named(NamedKey::ArrowRight) => Some('C'),
        Key::Named(NamedKey::ArrowLeft) => Some('D'),
        Key::Named(NamedKey::Home) => Some('H'),
        Key::Named(NamedKey::End) => Some('F'),
        _ => None,
    };
    if let Some(letter) = cursor_key.filter(|_| modifier > 1) {
        return Some(format!("\x1b[1;{modifier}{letter}").into_bytes());
    }
    let sequence = match key {
        Key::Named(NamedKey::Enter) => "\r",
        Key::Named(NamedKey::Backspace) => "\x7f",
        Key::Named(NamedKey::Tab) if shift => "\x1b[Z",
        Key::Named(NamedKey::Tab) => "\t",
        Key::Named(NamedKey::Escape) => "\x1b",
        Key::Named(NamedKey::ArrowUp) => {
            if application_cursor {
                "\x1bOA"
            } else {
                "\x1b[A"
            }
        }
        Key::Named(NamedKey::ArrowDown) => {
            if application_cursor {
                "\x1bOB"
            } else {
                "\x1b[B"
            }
        }
        Key::Named(NamedKey::ArrowRight) => {
            if application_cursor {
                "\x1bOC"
            } else {
                "\x1b[C"
            }
        }
        Key::Named(NamedKey::ArrowLeft) => {
            if application_cursor {
                "\x1bOD"
            } else {
                "\x1b[D"
            }
        }
        Key::Named(NamedKey::Home) => {
            if application_cursor {
                "\x1bOH"
            } else {
                "\x1b[H"
            }
        }
        Key::Named(NamedKey::End) => {
            if application_cursor {
                "\x1bOF"
            } else {
                "\x1b[F"
            }
        }
        Key::Named(NamedKey::Insert) => "\x1b[2~",
        Key::Named(NamedKey::Delete) => "\x1b[3~",
        Key::Named(NamedKey::PageUp) => "\x1b[5~",
        Key::Named(NamedKey::PageDown) => "\x1b[6~",
        Key::Named(NamedKey::F1) => "\x1bOP",
        Key::Named(NamedKey::F2) => "\x1bOQ",
        Key::Named(NamedKey::F3) => "\x1bOR",
        Key::Named(NamedKey::F4) => "\x1bOS",
        Key::Named(NamedKey::F5) => "\x1b[15~",
        Key::Named(NamedKey::F6) => "\x1b[17~",
        Key::Named(NamedKey::F7) => "\x1b[18~",
        Key::Named(NamedKey::F8) => "\x1b[19~",
        Key::Named(NamedKey::F9) => "\x1b[20~",
        Key::Named(NamedKey::F10) => "\x1b[21~",
        Key::Named(NamedKey::F11) => "\x1b[23~",
        Key::Named(NamedKey::F12) => "\x1b[24~",
        Key::Named(NamedKey::Space) if control => "\0",
        Key::Character(s) if control => {
            if s == " " || s == "2" {
                return Some(vec![0]);
            }
            if s == "?" {
                return Some(vec![127]);
            }
            let c = s.to_ascii_uppercase();
            let byte = *c.as_bytes().first()?;
            return (c.len() == 1 && (b'@'..=b'_').contains(&byte)).then(|| vec![byte & 0x1f]);
        }
        Key::Character(s) => text.unwrap_or(s.as_str()),
        Key::Named(NamedKey::Space) => " ",
        _ => return None,
    };
    let mut bytes = Vec::with_capacity(sequence.len() + usize::from(alt));
    if alt {
        bytes.push(0x1b);
    }
    bytes.extend_from_slice(sequence.as_bytes());
    Some(bytes)
}

pub(crate) fn paste_bytes(text: &str, bracketed: bool) -> Vec<u8> {
    // Pasted escapes must not terminate bracketed paste or inject terminal controls.
    let text = text
        .replace('\x1b', "")
        .replace("\r\n", "\n")
        .replace('\n', "\r");
    if bracketed {
        format!("\x1b[200~{text}\x1b[201~").into_bytes()
    } else {
        text.into_bytes()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use winit::keyboard::{Key, NamedKey};

    #[test]
    fn shell_control_keys_and_application_arrows_are_encoded() {
        assert_eq!(
            key_bytes(
                &Key::Named(NamedKey::ArrowLeft),
                None,
                true,
                false,
                false,
                false
            ),
            Some(b"\x1b[1;5D".to_vec())
        );
        assert_eq!(
            key_bytes(&Key::Character(" ".into()), None, true, false, false, false),
            Some(vec![0])
        );
        assert_eq!(
            key_bytes(
                &Key::Character("c".into()),
                Some("c"),
                true,
                false,
                false,
                false
            ),
            Some(vec![3])
        );
        assert_eq!(
            key_bytes(&Key::Character("d".into()), None, true, false, false, false),
            Some(vec![4])
        );
        assert_eq!(
            key_bytes(
                &Key::Named(NamedKey::ArrowUp),
                None,
                false,
                false,
                false,
                true
            ),
            Some(b"\x1bOA".to_vec())
        );
        assert_eq!(
            key_bytes(
                &Key::Character("é".into()),
                Some("é"),
                false,
                false,
                false,
                false
            ),
            Some("é".as_bytes().to_vec())
        );
        assert_eq!(
            key_bytes(
                &Key::Named(NamedKey::Enter),
                None,
                false,
                false,
                false,
                false
            ),
            Some(vec![13])
        );
    }

    #[test]
    fn paste_normalizes_newlines_and_cannot_escape_bracketed_mode() {
        assert_eq!(
            paste_bytes("a\r\nb\n\x1b[201~", true),
            b"\x1b[200~a\rb\r[201~\x1b[201~"
        );
    }

    #[test]
    fn terminal_answers_cursor_queries_and_preserves_ansi_and_unicode() {
        let mut parser = vt100::Parser::new_with_callbacks(4, 40, 20, Replies::default());
        parser.process("\x1b[31mtiếng việt\x1b[0m\r\n\x1b[6n".as_bytes());
        assert!(parser.screen().contents().contains("tiếng việt"));
        assert_eq!(
            parser.screen().cell(0, 0).unwrap().fgcolor(),
            vt100::Color::Idx(1)
        );
        assert_eq!(parser.callbacks().0, b"\x1b[2;1R");
        parser.process(b"\x1b[?1049hhello\x1b[?1049l");
        assert!(parser.screen().contents().contains("tiếng việt"));
    }

    #[cfg(unix)]
    #[test]
    fn real_pty_runs_in_project_directory_resizes_and_exits() {
        use std::time::{Duration, Instant};
        let directory = tempfile::tempdir().unwrap();
        let mut command = CommandBuilder::new("/bin/sh");
        command.cwd(directory.path());
        command.args(["-c", "stty -echo; printf '\\033[31mREADY\\033[0m\\n'; read line; pwd; stty size; printf 'REPLY:%s\\n' \"$line\""]);
        let (send, receive) = mpsc::channel();
        let mut terminal = Terminal::spawn_command(
            directory.path(),
            6,
            80,
            command,
            Arc::new(move || {
                let _ = send.send(());
            }),
        )
        .unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let screen = terminal.snapshot();
            if screen.contents.contains("READY") {
                break;
            }
            assert!(Instant::now() < deadline, "shell did not start");
            let _ = receive.recv_timeout(Duration::from_millis(50));
        }
        terminal.resize(10, 100).unwrap();
        terminal.write(b"hello\r".to_vec()).unwrap();
        loop {
            let screen = terminal.snapshot();
            let status = screen.status;
            let contents = screen.contents;
            if contents.contains("REPLY:hello") && status.is_some() {
                assert!(contents.contains(&directory.path().to_string_lossy().to_string()));
                assert!(contents.contains("10 100"));
                break;
            }
            assert!(
                Instant::now() < deadline,
                "shell did not complete: {contents}, {status:?}"
            );
            let _ = receive.recv_timeout(Duration::from_millis(50));
        }
    }

    #[cfg(unix)]
    #[test]
    fn dropping_a_terminal_ends_and_reaps_a_shell_that_ignores_hangup() {
        use std::time::{Duration, Instant};
        let directory = tempfile::tempdir().unwrap();
        let mut command = CommandBuilder::new("/bin/sh");
        command.args(["-c", "trap '' HUP; printf READY; read line"]);
        let terminal =
            Terminal::spawn_command(directory.path(), 3, 40, command, Arc::new(|| {})).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while !terminal.snapshot().contents.contains("READY") {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(10));
        }
        let child = terminal.child.clone();
        drop(terminal);
        loop {
            if child.lock().unwrap().try_wait().unwrap().is_some() {
                break;
            }
            assert!(Instant::now() < deadline, "terminal left its shell running");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[cfg(unix)]
    #[test]
    fn scrollback_is_bounded_and_input_returns_to_the_live_screen() {
        use std::time::{Duration, Instant};
        let directory = tempfile::tempdir().unwrap();
        let mut command = CommandBuilder::new("/bin/sh");
        command.args(["-c", "i=0; while [ \"$i\" -lt 5200 ]; do printf '%s\\n' \"$i\"; i=$((i+1)); done; printf DONE; read line"]);
        let terminal =
            Terminal::spawn_command(directory.path(), 3, 40, command, Arc::new(|| {})).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while !terminal.snapshot().contents.contains("DONE") {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(10));
        }
        terminal.scroll(i32::MAX);
        let snapshot = terminal.snapshot();
        assert!(snapshot.scrolled);
        assert!(snapshot.cursor.is_none());
        assert_eq!(snapshot.cells.len(), 3);
        assert_eq!(snapshot.cells[0].len(), 40);
        assert_eq!(
            terminal.state.lock().unwrap().parser.screen().scrollback(),
            SCROLLBACK
        );
        terminal.write(b"hello\r".to_vec()).unwrap();
        assert!(!terminal.snapshot().scrolled);
        assert!(terminal.write(vec![b'a'; MAX_INPUT + 1]).is_err());
    }
}
