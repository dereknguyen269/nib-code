//! PTY ownership and terminal emulation, independent of the editor and GPU.
//! Output is parsed off the UI thread; only a bounded screen is copied for drawing.
use portable_pty::{native_pty_system, Child, CommandBuilder, MasterPty, PtySize};
use std::io::{Read, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};

const SCROLLBACK: usize = 5_000;
const MAX_INPUT: usize = 1024 * 1024;

struct Replies {
    bytes: Vec<u8>,
    /// DECSET 1007 "alternate scroll": wheel in the alternate screen is sent
    /// to the app as arrow keys. vt100 does not track it, and xterm's default
    /// is on, so apps opt out explicitly (Codex sends `?1007l`).
    alternate_scroll: bool,
}

impl Default for Replies {
    fn default() -> Self {
        Self {
            bytes: Vec::new(),
            alternate_scroll: true,
        }
    }
}

impl vt100::Callbacks for Replies {
    fn unhandled_csi(
        &mut self,
        screen: &mut vt100::Screen,
        first: Option<u8>,
        _: Option<u8>,
        params: &[&[u16]],
        command: char,
    ) {
        // vt100 calls this once per unhandled mode with the full param list,
        // and a DECSET/DECRST can carry several modes at once. Restrict to
        // h/l so other private sequences mentioning 1007 cannot flip it.
        if first == Some(b'?')
            && matches!(command, 'h' | 'l')
            && params.iter().any(|param| param.first() == Some(&1007))
        {
            self.alternate_scroll = command == 'h';
            return;
        }
        if first.is_some() {
            return;
        }
        match (command, params.first().and_then(|p| p.first()).copied()) {
            ('n', Some(5)) => self.bytes.extend_from_slice(b"\x1b[0n"),
            ('n', Some(6)) => {
                let (row, col) = screen.cursor_position();
                self.bytes
                    .extend_from_slice(format!("\x1b[{};{}R", row + 1, col + 1).as_bytes());
            }
            ('c', None | Some(0)) => self.bytes.extend_from_slice(b"\x1b[?1;2c"),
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
    pub scrolled: bool,
    pub status: Option<String>,
    pub contents: String,
}

/// Input modes the running application has requested, read from the live
/// parser (not a snapshot) so wheel routing sees mode changes immediately.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct InputModes {
    pub alternate_screen: bool,
    pub application_cursor: bool,
    pub bracketed_paste: bool,
    pub alternate_scroll: bool,
    pub mouse_mode: vt100::MouseProtocolMode,
    pub mouse_encoding: vt100::MouseProtocolEncoding,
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
                        let response = std::mem::take(&mut state.parser.callbacks_mut().bytes);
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
        self.snapshot_with_text(true)
    }

    pub fn render_snapshot(&self) -> Snapshot {
        self.snapshot_with_text(false)
    }

    fn snapshot_with_text(&self, include_text: bool) -> Snapshot {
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
            scrolled: screen.scrollback() > 0,
            status: state.status.clone(),
            contents: if include_text {
                screen.contents()
            } else {
                String::new()
            },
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

    pub fn input_modes(&self) -> InputModes {
        let state = self.state.lock().unwrap();
        let screen = state.parser.screen();
        InputModes {
            alternate_screen: screen.alternate_screen(),
            application_cursor: screen.application_cursor(),
            bracketed_paste: screen.bracketed_paste(),
            alternate_scroll: state.parser.callbacks().alternate_scroll,
            mouse_mode: screen.mouse_protocol_mode(),
            mouse_encoding: screen.mouse_protocol_encoding(),
        }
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

/// Encode a wheel scroll for the running application, if it owns the wheel.
///
/// Full-screen TUIs such as opencode and Codex drive their own internal
/// viewport from the alternate screen, which has no scrollback to scroll:
/// moving the local scrollback offset there is a no-op (vt100 clamps it to
/// the alternate grid's zero-length scrollback). Like xterm, route the wheel
/// to the app instead:
///
/// - mouse reporting on: one mouse report per line at the pointer cell
///   (button 64 = wheel up/older, 65 = wheel down/newer), encoded per the
///   requested protocol. Codex/OpenTUI scroll one row per report.
/// - alternate screen with alternate scroll (DECSET 1007) still on: arrow
///   keys, as `less`/`vim`-style apps expect.
///
/// Returns empty when the app owns neither; the caller then scrolls the
/// terminal's own scrollback. `lines > 0` means wheel up (toward older
/// content), matching [`Terminal::scroll`].
pub(crate) fn wheel_bytes(lines: i32, row: u16, col: u16, modes: InputModes) -> Vec<u8> {
    let count = lines.unsigned_abs() as usize;
    if modes.mouse_mode != vt100::MouseProtocolMode::None {
        let button = if lines > 0 { 64 } else { 65 };
        let mut bytes = Vec::new();
        for _ in 0..count {
            match modes.mouse_encoding {
                vt100::MouseProtocolEncoding::Sgr => bytes.extend_from_slice(
                    format!(
                        "\x1b[<{button};{};{}M",
                        col.saturating_add(1),
                        row.saturating_add(1)
                    )
                    .as_bytes(),
                ),
                vt100::MouseProtocolEncoding::Utf8 => {
                    bytes.extend_from_slice(b"\x1b[M");
                    for value in [button, col.saturating_add(1), row.saturating_add(1)] {
                        let mut buf = [0; 4];
                        let ch = char::from_u32(u32::from(value) + 32).unwrap_or('?');
                        bytes.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
                    }
                }
                vt100::MouseProtocolEncoding::Default => {
                    bytes.extend_from_slice(b"\x1b[M");
                    // Single-byte protocol cannot represent cells past 223.
                    for value in [button, col.saturating_add(1), row.saturating_add(1)] {
                        bytes.push((u32::from(value) + 32).min(255) as u8);
                    }
                }
            }
        }
        return bytes;
    }
    if modes.alternate_screen && modes.alternate_scroll {
        let sequence: &[u8] = match (lines > 0, modes.application_cursor) {
            (true, true) => b"\x1bOA",
            (true, false) => b"\x1b[A",
            (false, true) => b"\x1bOB",
            (false, false) => b"\x1b[B",
        };
        return sequence.repeat(count);
    }
    Vec::new()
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
        assert_eq!(parser.callbacks().bytes, b"\x1b[2;1R");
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

    fn modes(
        alternate_screen: bool,
        alternate_scroll: bool,
        mouse_mode: vt100::MouseProtocolMode,
        mouse_encoding: vt100::MouseProtocolEncoding,
    ) -> InputModes {
        InputModes {
            alternate_screen,
            application_cursor: false,
            bracketed_paste: false,
            alternate_scroll,
            mouse_mode,
            mouse_encoding,
        }
    }

    #[test]
    fn wheel_is_forwarded_as_mouse_reports_to_apps_tracking_the_mouse() {
        use vt100::{MouseProtocolEncoding, MouseProtocolMode};
        // Codex/OpenTUI shape: alternate screen, alternate scroll off, SGR mouse.
        let sgr = modes(
            true,
            false,
            MouseProtocolMode::AnyMotion,
            MouseProtocolEncoding::Sgr,
        );
        assert_eq!(wheel_bytes(2, 1, 2, sgr), b"\x1b[<64;3;2M\x1b[<64;3;2M");
        assert_eq!(wheel_bytes(-1, 0, 0, sgr), b"\x1b[<65;1;1M");
        assert!(wheel_bytes(0, 0, 0, sgr).is_empty());

        let plain = modes(
            true,
            false,
            MouseProtocolMode::PressRelease,
            MouseProtocolEncoding::Default,
        );
        // ESC [ M, then button+32, col+1+32, row+1+32.
        assert_eq!(wheel_bytes(1, 1, 2, plain), b"\x1b[M`#\"");

        let utf8 = modes(
            true,
            false,
            MouseProtocolMode::Press,
            MouseProtocolEncoding::Utf8,
        );
        // Column 300 does not fit one byte; the UTF-8 encoding carries it.
        assert_eq!(wheel_bytes(1, 0, 300, utf8), "\x1b[M`\u{14d}!".as_bytes());

        // Mouse reporting wins even on the normal screen (e.g. vim mouse=a).
        let normal = modes(
            false,
            true,
            MouseProtocolMode::PressRelease,
            MouseProtocolEncoding::Sgr,
        );
        assert_eq!(wheel_bytes(1, 0, 0, normal), b"\x1b[<64;1;1M");
    }

    #[test]
    fn wheel_falls_back_to_arrows_only_when_alternate_scroll_is_on() {
        use vt100::{MouseProtocolEncoding, MouseProtocolMode};
        let alt = modes(
            true,
            true,
            MouseProtocolMode::None,
            MouseProtocolEncoding::Default,
        );
        assert_eq!(wheel_bytes(2, 0, 0, alt), b"\x1b[A\x1b[A");
        assert_eq!(wheel_bytes(-1, 0, 0, alt), b"\x1b[B");

        let mut app_cursor = alt;
        app_cursor.application_cursor = true;
        assert_eq!(wheel_bytes(1, 0, 0, app_cursor), b"\x1bOA");
        assert_eq!(wheel_bytes(-1, 0, 0, app_cursor), b"\x1bOB");

        // Explicitly off (Codex): the app does not want arrow keys.
        let off = modes(
            true,
            false,
            MouseProtocolMode::None,
            MouseProtocolEncoding::Default,
        );
        assert!(wheel_bytes(3, 0, 0, off).is_empty());

        // Normal screen without mouse reporting: caller scrolls scrollback.
        let normal = modes(
            false,
            true,
            MouseProtocolMode::None,
            MouseProtocolEncoding::Default,
        );
        assert!(wheel_bytes(3, 0, 0, normal).is_empty());
    }

    #[test]
    fn alternate_scroll_mode_is_tracked_from_decset_and_decrst() {
        let mut parser = vt100::Parser::new_with_callbacks(4, 40, 0, Replies::default());
        assert!(parser.callbacks().alternate_scroll);
        parser.process(b"\x1b[?1007l");
        assert!(!parser.callbacks().alternate_scroll);
        // Combined mode lists are reported with every param present.
        parser.process(b"\x1b[?1000;1006;1007h");
        assert!(parser.callbacks().alternate_scroll);
        parser.process(b"\x1b[?1007l");
        assert!(!parser.callbacks().alternate_scroll);
    }

    #[cfg(unix)]
    #[test]
    fn wheel_reaches_an_alt_screen_app_with_mouse_reporting() {
        use std::time::{Duration, Instant};
        use vt100::MouseProtocolMode;
        let directory = tempfile::tempdir().unwrap();
        let mut command = CommandBuilder::new("/bin/sh");
        command.cwd(directory.path());
        // The opencode/Codex shape: alternate screen, alternate scroll off,
        // SGR mouse reporting; `cat -v` plays the app and echoes input back
        // as visible text.
        command.args([
            "-c",
            "printf '\\033[?1049h\\033[?1007l\\033[?1000h\\033[?1006h'; stty raw -echo; cat -v",
        ]);
        let terminal =
            Terminal::spawn_command(directory.path(), 6, 40, command, Arc::new(|| {})).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while {
            let modes = terminal.input_modes();
            !(modes.alternate_screen
                && !modes.alternate_scroll
                && modes.mouse_mode != MouseProtocolMode::None)
        } {
            assert!(Instant::now() < deadline, "app modes never became active");
            std::thread::sleep(Duration::from_millis(10));
        }
        // Root cause: local scrollback cannot move the alternate screen.
        terminal.scroll(3);
        assert!(!terminal.snapshot().scrolled);

        let bytes = wheel_bytes(2, 1, 2, terminal.input_modes());
        assert_eq!(bytes, b"\x1b[<64;3;2M\x1b[<64;3;2M");
        terminal.write(bytes).unwrap();
        loop {
            let contents = terminal.snapshot().contents;
            if contents.matches("^[[<64;3;2M").count() == 2 {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "wheel reports never reached the app: {contents}"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}
