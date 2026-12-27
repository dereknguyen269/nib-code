use super::Lookup;
use crate::syntax::Language;
use serde_json::{json, Value};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::env;
use std::ffi::OsString;
use std::fs;
use std::io::{self, BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use url::Url;

pub mod tools;

const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);

/// The exact project directory approved by the user for this request.
#[derive(Clone, Copy)]
pub(crate) struct ToolScope<'a> {
    pub workspace: Option<&'a Path>,
    pub approved_root: &'a Path,
    pub pool: Option<(&'a SessionPool, u64)>,
}

pub fn lookup(
    path: &Path,
    text: &str,
    position: (usize, usize),
    language: Language,
    scope: ToolScope<'_>,
    open: &HashMap<PathBuf, Option<String>>,
) -> Option<Lookup> {
    let session = session(path, text, language, scope, open, false)?;
    let child = &session.server;
    let uri = &session.uri;
    let request_id = child.request_id();
    let (line, character) = position;
    if session.tsserver {
        let args = json!({"file": path, "line": line + 1, "offset": character + 1});
        child
            .send(&json!({
                "type": "request", "seq": request_id, "command": "definition", "arguments": args
            }))
            .ok()?;
        let response = child.response("request_seq", request_id)?;
        let targets = response["body"].as_array()?.iter().filter_map(|location| {
            Some((
                PathBuf::from(location["file"].as_str()?),
                index(&location["start"]["line"])?.checked_sub(1)?,
                index(&location["start"]["offset"])?.checked_sub(1)?,
            ))
        });
        let result = unique_target(targets);
        session.recycle();
        return result;
    }

    child.send(&json!({
        "jsonrpc": "2.0", "id": request_id, "method": "textDocument/definition",
        "params": {"textDocument": {"uri": uri}, "position": {"line": line, "character": character}}
    })).ok()?;
    let response = child.response("id", request_id)?;
    let result = response.get("result")?;
    let locations = result
        .as_array()
        .map_or_else(|| std::slice::from_ref(result), Vec::as_slice);
    let result = unique_target(locations.iter().filter_map(|location| {
        let uri = location
            .get("targetUri")
            .unwrap_or(&location["uri"])
            .as_str()?;
        let path = Url::parse(uri).ok()?.to_file_path().ok()?;
        let range = location
            .get("targetSelectionRange")
            .unwrap_or(&location["range"]);
        Some((
            path,
            index(&range["start"]["line"])?,
            index(&range["start"]["character"])?,
        ))
    }));
    session.recycle();
    result
}

/// Reuse one completed server per window only for an identical, bounded
/// document snapshot. Reopening/editing a file starts a fresh session;
/// diagnostics (which can return unsolicited messages) are never pooled.
const POOL_IDLE: Duration = Duration::from_secs(20);
const POOL_BYTES: usize = 4 * 1024 * 1024;

#[derive(Clone, Default)]
pub(crate) struct SessionPool(Arc<Mutex<PoolState>>);

#[derive(Default)]
struct PoolState {
    generation: u64,
    cached: Option<(CacheKey, Session, Instant)>,
}

#[derive(PartialEq, Eq)]
struct CacheKey {
    root: PathBuf,
    path: PathBuf,
    actual_path: PathBuf,
    language: Language,
    tools: bool,
    text: String,
    open: HashMap<PathBuf, Option<String>>,
    open_paths: Vec<(PathBuf, PathBuf)>,
}

impl SessionPool {
    pub fn generation(&self) -> u64 {
        self.0.lock().unwrap().generation
    }

    fn take(&self, generation: u64, key: &CacheKey) -> Option<Session> {
        let cached = {
            let mut state = self.0.lock().unwrap();
            if state.generation != generation {
                return None;
            }
            state.cached.take()
        };
        let (previous, mut session, last) = cached?;
        if previous != *key
            || last.elapsed() >= POOL_IDLE
            || session.server.child.try_wait().ok()?.is_some()
        {
            return None;
        }
        session.server.deadline = Instant::now() + REQUEST_TIMEOUT;
        session.server.diagnostics.borrow_mut().clear();
        Some(session)
    }

    fn put(&self, generation: u64, key: CacheKey, session: Session) {
        let old = {
            let mut state = self.0.lock().unwrap();
            if state.generation != generation {
                return;
            }
            state.cached.replace((key, session, Instant::now()))
        };
        drop(old);
    }

    pub fn revoke(&self) {
        let cached = {
            let mut state = self.0.lock().unwrap();
            state.generation = state.generation.wrapping_add(1);
            state.cached.take()
        };
        if let Some(cached) = cached {
            std::thread::spawn(move || drop(cached));
        }
    }

    pub fn prune(&self) {
        let expired = {
            let mut state = self.0.lock().unwrap();
            if state
                .cached
                .as_ref()
                .is_some_and(|(_, _, last)| last.elapsed() >= POOL_IDLE)
            {
                state.cached.take()
            } else {
                None
            }
        };
        if let Some(expired) = expired {
            std::thread::spawn(move || drop(expired));
        }
    }
}

struct Reuse {
    pool: SessionPool,
    generation: u64,
    key: CacheKey,
}

struct Session {
    server: Server,
    uri: String,
    tsserver: bool,
    _ruby_bundle: Option<tempfile::NamedTempFile>,
    reuse: Option<Reuse>,
}

impl Session {
    fn recycle(mut self) {
        if let Some(reuse) = self.reuse.take() {
            reuse.pool.put(reuse.generation, reuse.key, self);
        }
    }
}

fn session(
    path: &Path,
    text: &str,
    language: Language,
    scope: ToolScope<'_>,
    open: &HashMap<PathBuf, Option<String>>,
    tools: bool,
) -> Option<Session> {
    // Recheck immediately before launch: the root and its symlinks may have
    // changed since consent was given. Pass the approved canonical directory
    // rather than following a possibly replaced workspace symlink.
    let root = canonical_project_root(path, scope.workspace, language)?;
    if root != scope.approved_root {
        return None;
    }
    let root = root.as_path();
    if scope
        .pool
        .is_some_and(|(pool, generation)| pool.generation() != generation)
    {
        return None;
    }
    // The exact contents and canonical path identities must match; never
    // reuse unsaved text from a different file, trust scope or window.
    let mut reuse = scope.pool.and_then(|(pool, generation)| {
        let bytes = open
            .values()
            .flatten()
            .fold(text.len(), |n, text| n.saturating_add(text.len()));
        if bytes > POOL_BYTES || open.len() > 64 {
            return None;
        }
        // If any open path changed outside the approved root, use a new
        // session instead of retaining the previous indexing state.
        let mut open_paths = open
            .keys()
            .map(|p| {
                let actual = p.canonicalize().ok()?;
                actual.starts_with(root).then_some((p.clone(), actual))
            })
            .collect::<Option<Vec<_>>>()?;
        open_paths.sort_unstable();
        Some(Reuse {
            pool: pool.clone(),
            generation,
            key: CacheKey {
                root: root.to_path_buf(),
                path: path.to_path_buf(),
                actual_path: path.canonicalize().ok()?,
                language,
                tools,
                text: text.to_string(),
                open: open.clone(),
                open_paths,
            },
        })
    });
    if let Some(ticket) = reuse.take() {
        if let Some(mut session) = ticket.pool.take(ticket.generation, &ticket.key) {
            session.reuse = Some(ticket);
            return Some(session);
        }
        reuse = Some(ticket);
    }
    let dirs = tool_directories();
    let (mut command, tsserver) = server_command(&dirs, language)?;
    // Ruby's indexer expects a Bundler context even for standalone scripts.
    // An empty temporary Gemfile keeps the workspace and its dependencies untouched.
    let ruby_bundle = if language == Language::Ruby {
        let gemfile = tempfile::NamedTempFile::new().ok()?;
        command.env("BUNDLE_GEMFILE", gemfile.path());
        Some(gemfile)
    } else {
        None
    };
    let child = Server::start(command, &dirs, root, !tsserver).ok()?;
    let open = open.iter().filter_map(|(path, source)| {
        path.canonicalize()
            .ok()?
            .starts_with(root)
            .then_some((path.as_path(), source.as_deref()?))
    });
    let uri = Url::from_file_path(path).ok()?.to_string();
    if tsserver {
        for (file, source) in open.chain(std::iter::once((path, text))) {
            child
                .send(&json!({
                    "type": "request", "seq": child.request_id(), "command": "open",
                    "arguments": {"file": file, "fileContent": source, "projectRootPath": root}
                }))
                .ok()?;
        }
    } else {
        let root_uri = Url::from_directory_path(root).ok()?.to_string();
        child
        .send(&json!({
            "jsonrpc": "2.0", "id": 1, "method": "initialize",
            "params": {
                "processId": std::process::id(), "rootUri": root_uri,
                "workspaceFolders": [{"uri": root_uri, "name": root.file_name().unwrap_or_default().to_string_lossy()}],
                "capabilities": {
                    "general": {"positionEncodings": ["utf-16"]},
                "window": {"workDoneProgress": language == Language::Ruby},
                    "workspace": {"workspaceEdit": {"documentChanges": true}},
                    "textDocument": {"definition": {"linkSupport": true}}
                },
                "initializationOptions": if language == Language::Ruby {
                json!({"formatter": if tools { "auto" } else { "none" }, "linters": []})
            } else {
                json!({})
            }
            }
        }))
        .ok()?;
        child.response("id", 1)?.get("result")?;
        child
            .send(&json!({"jsonrpc": "2.0", "method": "initialized", "params": {}}))
            .ok()?;
        for (file, source) in open.chain(std::iter::once((path, text))) {
            let uri = Url::from_file_path(file).ok()?.to_string();
            let id = match language {
                Language::Go => "go",
                Language::Rust => "rust",
                Language::Ruby => "ruby",
                _ => match file.extension().and_then(|ext| ext.to_str()) {
                    Some("ts" | "mts" | "cts") => "typescript",
                    Some("tsx") => "typescriptreact",
                    Some("jsx") => "javascriptreact",
                    _ => "javascript",
                },
            };
            child.send(&json!({
            "jsonrpc": "2.0", "method": "textDocument/didOpen",
            "params": {"textDocument": {"uri": uri, "languageId": id, "version": 1, "text": source}}
        })).ok()?;
        }
        if language == Language::Ruby {
            // Ruby LSP indexes on a separate thread after initialization.
            while let Some(event) = child.event() {
                if event["method"] == "$/progress"
                    && event["params"]["token"] == "indexing-progress"
                    && event["params"]["value"]["kind"] == "end"
                {
                    break;
                }
            }
        }
    }
    Some(Session {
        server: child,
        uri,
        tsserver,
        _ruby_bundle: ruby_bundle,
        reuse,
    })
}

fn index(value: &Value) -> Option<usize> {
    usize::try_from(value.as_u64()?).ok()
}

fn unique_target(mut targets: impl Iterator<Item = (PathBuf, usize, usize)>) -> Option<Lookup> {
    let target = targets.next()?;
    if targets.any(|other| other != target) {
        return Some(Lookup::Ambiguous);
    }
    let (path, line, character) = target;
    Some(Lookup::Resolved(path, line, character))
}

/// Resolve exactly the directory a language server would start in.
pub(crate) fn canonical_project_root(
    path: &Path,
    workspace: Option<&Path>,
    language: Language,
) -> Option<PathBuf> {
    let root = project_root(path, workspace, language)?
        .canonicalize()
        .ok()?;
    let actual = path.canonicalize().ok()?;
    (root.is_dir() && actual.starts_with(&root)).then_some(root)
}

fn project_root<'a>(
    path: &'a Path,
    workspace: Option<&'a Path>,
    language: Language,
) -> Option<&'a Path> {
    let parent = path.parent()?;
    let markers: &[&str] = match language {
        Language::Go => &["go.work", "go.mod"],
        Language::Rust => &["Cargo.toml", "rust-project.json"],
        Language::Ruby => &["Gemfile", ".ruby-version", ".git"],
        Language::JavaScript => &["tsconfig.json", "jsconfig.json", "package.json"],
        _ => return None,
    };
    workspace
        .filter(|root| path.starts_with(root))
        .map(|root| {
            parent
                .ancestors()
                .take_while(|dir| dir.starts_with(root))
                .find(|dir| markers.iter().any(|marker| dir.join(marker).exists()))
                .unwrap_or(root)
        })
        .or_else(|| {
            parent
                .ancestors()
                .find(|dir| markers.iter().any(|marker| dir.join(marker).exists()))
        })
        .or(Some(parent))
}

fn tool_directories() -> Vec<PathBuf> {
    let mut dirs: Vec<_> = env::var_os("PATH")
        .iter()
        .flat_map(|path| env::split_paths(path))
        .collect();
    if let Some(home) = env::home_dir() {
        dirs.extend(
            [".local/bin", ".asdf/shims", "go/bin", ".cargo/bin"].map(|dir| home.join(dir)),
        );
        let nvm = env::var_os("NVM_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".nvm"));
        let mut versions: Vec<_> = fs::read_dir(nvm.join("versions/node"))
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|entry| {
                let name = entry.file_name();
                let version = name
                    .to_str()?
                    .strip_prefix('v')?
                    .split('.')
                    .map(str::parse::<u32>)
                    .collect::<Result<Vec<_>, _>>()
                    .ok()?;
                Some((version, entry.path().join("bin")))
            })
            .collect();
        versions.sort_unstable_by(|a, b| b.0.cmp(&a.0));
        dirs.extend(versions.into_iter().map(|(_, dir)| dir));
    }
    dirs.extend(["/opt/homebrew/bin", "/usr/local/bin"].map(PathBuf::from));
    if let Some(gobin) = env::var_os("GOBIN") {
        dirs.push(gobin.into());
    }
    dirs
}

fn server_command(dirs: &[PathBuf], language: Language) -> Option<(Command, bool)> {
    let find = |name| {
        dirs.iter()
            .map(|dir| dir.join(name))
            .find(|path| path.is_file())
    };
    match language {
        Language::Go => Some((Command::new(find("gopls")?), false)),
        Language::Rust => Some((Command::new(find("rust-analyzer")?), false)),
        Language::Ruby => {
            let launcher = find("ruby-lsp")?;
            let ruby = launcher.with_file_name("ruby");
            let mut command = Command::new(if ruby.is_file() { ruby } else { find("ruby")? });
            // Load the installed server directly, without the CLI's bundle setup.
            command.args([
                "-r",
                "ruby_lsp/internal",
                "-e",
                "$stdin.binmode; $stdout.binmode; $stdout.sync = true;                  class NibDefinitionServer < RubyLsp::Server;                    def load_addons; end;                  end; NibDefinitionServer.new.start",
            ]);
            Some((command, false))
        }
        Language::JavaScript => {
            if let Some(server) = find("typescript-language-server") {
                let mut command = Command::new(server);
                command.arg("--stdio");
                return Some((command, false));
            }
            let mut command = if let Some(server) = find("tsserver") {
                Command::new(server)
            } else {
                let relative = "node_modules/typescript/lib/tsserver.js";
                let script = [
                    PathBuf::from(
                        "/Applications/Visual Studio Code.app/Contents/Resources/app/extensions",
                    )
                    .join(relative),
                    PathBuf::from("/usr/share/code/resources/app/extensions").join(relative),
                ]
                .into_iter()
                .find(|file| file.is_file())?;
                let mut command = Command::new(find("node")?);
                command.arg(script);
                command
            };
            command.arg("--disableAutomaticTypingAcquisition");
            Some((command, true))
        }
        _ => None,
    }
}

struct Server {
    child: Child,
    input: Sender<Vec<u8>>,
    output: Receiver<Value>,
    deadline: Instant,
    next_id: Cell<u64>,
    lsp: bool,
    diagnostics: RefCell<HashMap<String, Vec<Value>>>,
}

impl Server {
    fn start(mut command: Command, dirs: &[PathBuf], root: &Path, lsp: bool) -> io::Result<Self> {
        let search_path: OsString = env::join_paths(dirs).map_err(io::Error::other)?;
        let mut child = command
            .current_dir(root)
            .env("PATH", search_path)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(if crate::perf_enabled() {
                Stdio::inherit()
            } else {
                Stdio::null()
            })
            .spawn()?;
        let mut stdin = child.stdin.take().unwrap();
        let (input, outgoing) = mpsc::channel::<Vec<u8>>();
        std::thread::spawn(move || {
            for frame in outgoing {
                if stdin.write_all(&frame).is_err() {
                    break;
                }
            }
        });
        let mut stdout = BufReader::new(child.stdout.take().unwrap());
        let (sender, output) = mpsc::sync_channel(1024);
        std::thread::spawn(move || {
            while let Ok(Some(message)) = read_frame(&mut stdout) {
                if sender.send(message).is_err() {
                    break;
                }
            }
        });
        Ok(Self {
            child,
            input,
            output,
            deadline: Instant::now() + REQUEST_TIMEOUT,
            next_id: Cell::new(2),
            lsp,
            diagnostics: RefCell::default(),
        })
    }

    fn request_id(&self) -> u64 {
        let id = self.next_id.get();
        self.next_id
            .set(id.checked_add(1).expect("request ID exhausted"));
        id
    }

    fn send(&self, message: &Value) -> io::Result<()> {
        let mut body = serde_json::to_vec(message)?;
        if self.lsp {
            let mut frame = format!("Content-Length: {}\r\n\r\n", body.len()).into_bytes();
            frame.append(&mut body);
            body = frame;
        } else {
            body.push(b'\n');
        }
        self.input
            .send(body)
            .map_err(|error| io::Error::new(io::ErrorKind::BrokenPipe, error))
    }

    fn event(&self) -> Option<Value> {
        loop {
            let timeout = self.deadline.checked_duration_since(Instant::now())?;
            let message = self.output.recv_timeout(timeout).ok()?;
            if self.lsp && message.get("method").is_some() {
                if let Some(request) = message.get("id") {
                    let result = match message["method"].as_str() {
                        Some("workspace/configuration") => {
                            let items = message["params"]["items"].as_array().map_or(0, Vec::len);
                            json!(vec![Value::Null; items])
                        }
                        Some("workspace/workspaceFolders") => json!([]),
                        Some("workspace/applyEdit") => json!({"applied": false}),
                        _ => Value::Null,
                    };
                    self.send(&json!({"jsonrpc": "2.0", "id": request, "result": result}))
                        .ok()?;
                    continue;
                }
            }
            if self.lsp && message["method"] == "textDocument/publishDiagnostics" {
                if let (Some(uri), Some(items)) = (
                    message["params"]["uri"].as_str(),
                    message["params"]["diagnostics"].as_array(),
                ) {
                    self.diagnostics
                        .borrow_mut()
                        .insert(uri.into(), items.clone());
                }
            }
            return Some(message);
        }
    }

    fn response(&self, key: &str, id: u64) -> Option<Value> {
        while let Some(message) = self.event() {
            if message[key].as_u64() == Some(id) {
                if crate::perf_enabled() && message.get("error").is_some() {
                    eprintln!("[definition] {}", message["error"]);
                }
                return Some(message);
            }
        }
        None
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn read_frame(input: &mut impl BufRead) -> io::Result<Option<Value>> {
    let mut length: Option<usize> = None;
    let mut header = String::new();
    loop {
        header.clear();
        if input.read_line(&mut header)? == 0 {
            return Ok(None);
        }
        if let Some((name, value)) = header.split_once(':') {
            if name.eq_ignore_ascii_case("Content-Length") {
                length = value.trim().parse().ok();
            }
        } else if header.trim().is_empty() && length.is_some() {
            break;
        }
    }
    let length = length
        .filter(|length| *length <= 16 * 1024 * 1024)
        .ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidData, "invalid server message length")
        })?;
    let mut body = vec![0; length];
    input.read_exact(&mut body)?;
    Ok(Some(serde_json::from_slice(&body)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_framed_responses_and_converts_utf16_columns() {
        let message = json!({"id": 1, "result": "café 🌱"});
        let body = message.to_string();
        let frame = format!("Content-Length: {}\r\n\r\n{body}", body.len());
        assert_eq!(read_frame(&mut frame.as_bytes()).unwrap(), Some(message));
        assert_eq!(super::super::utf16_to_byte("🌱 café", 3), Some(5));
        assert_eq!(super::super::utf16_to_byte("🌱 café", 1), None);
    }

    #[cfg(unix)]
    #[test]
    fn project_trust_does_not_follow_source_symlink_outside_root() {
        let folder = tempfile::tempdir().unwrap();
        let root = folder.path().join("project");
        fs::create_dir(&root).unwrap();
        fs::write(root.join("Cargo.toml"), "").unwrap();
        let outside = folder.path().join("outside.rs");
        fs::write(&outside, "fn main() {}").unwrap();
        let link = root.join("outside.rs");
        std::os::unix::fs::symlink(&outside, &link).unwrap();
        assert!(canonical_project_root(&link, Some(&root), Language::Rust).is_none());
    }

    #[test]
    #[cfg(unix)]
    fn server_pool_reuses_exact_snapshot_and_revocation_blocks_old_ticket() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let pool = SessionPool::default();
        let generation = pool.generation();
        let key = || CacheKey {
            root: root.to_path_buf(),
            path: root.join("main.rs"),
            actual_path: root.join("main.rs"),
            language: Language::Rust,
            tools: false,
            text: "fn main() {}".into(),
            open: HashMap::new(),
            open_paths: Vec::new(),
        };
        let mut command = Command::new("/bin/sh");
        command.args(["-c", "while read -r line; do :; done"]);
        let server = Server::start(command, &[PathBuf::from("/bin")], root, true).unwrap();
        let pid = server.child.id();
        let first_id = server.request_id();
        pool.put(
            generation,
            key(),
            Session {
                server,
                uri: "file:///main.rs".into(),
                tsserver: false,
                _ruby_bundle: None,
                reuse: None,
            },
        );
        let cached = pool.take(generation, &key()).unwrap();
        assert_eq!(cached.server.child.id(), pid);
        assert!(cached.server.request_id() > first_id);
        pool.revoke();
        pool.put(generation, key(), cached);
        assert!(pool.take(generation, &key()).is_none());
        assert!(pool.take(pool.generation(), &key()).is_none());
    }

    #[test]
    fn mismatched_trust_scope_is_rejected_before_server_launch() {
        let folder = tempfile::tempdir().unwrap();
        let root = folder.path().join("project");
        fs::create_dir(&root).unwrap();
        let other_root = folder.path().join("other");
        fs::create_dir(&other_root).unwrap();
        let file = root.join("main.rs");
        fs::write(&file, "fn main() {}").unwrap();
        let scope = ToolScope {
            workspace: Some(&root),
            approved_root: &other_root,
            pool: None,
        };
        assert!(session(
            &file,
            "fn main() {}",
            Language::Rust,
            scope,
            &HashMap::new(),
            false
        )
        .is_none());
    }

    #[test]
    #[ignore = "requires gopls, Ruby LSP, and a TypeScript server"]
    fn language_servers_disambiguate_functions_and_classes() {
        let project = tempfile::tempdir().unwrap();
        for directory in ["go", "ruby", "js"] {
            fs::create_dir(project.path().join(directory)).unwrap();
        }
        let go = project.path().join("go");
        fs::create_dir(go.join("first")).unwrap();
        fs::create_dir(go.join("second")).unwrap();
        fs::write(
            go.join("go.mod"),
            "module example.test/project\n\ngo 1.23\n",
        )
        .unwrap();
        fs::write(
            go.join("first/widgets.go"),
            "package first\nfunc Make() {}\n",
        )
        .unwrap();
        fs::write(
            go.join("second/widgets.go"),
            "package second\nfunc Make() {}\n",
        )
        .unwrap();
        let go_source =
            "package main\nimport \"example.test/project/first\"\nfunc main() { first.Make() }\n";

        let ruby = project.path().join("ruby");
        fs::write(
            ruby.join("first.rb"),
            "module First\n  class Widget\n  end\nend\n",
        )
        .unwrap();
        fs::write(
            ruby.join("second.rb"),
            "module Second\n  class Widget\n  end\nend\n",
        )
        .unwrap();
        let ruby_source = "require_relative 'first'\nFirst::Widget.new\n";

        let js = project.path().join("js");
        fs::write(js.join("first.js"), "export class Widget {}\n").unwrap();
        fs::write(js.join("second.js"), "export class Widget {}\n").unwrap();
        let js_source =
            "import { Widget as ActiveWidget } from './first.js';\nnew ActiveWidget();\n";

        for (root, language, path, source, symbol, target) in [
            (
                &go,
                Language::Go,
                "main.go",
                go_source,
                "Make",
                "first/widgets.go",
            ),
            (
                &ruby,
                Language::Ruby,
                "main.rb",
                ruby_source,
                "Widget",
                "first.rb",
            ),
            (
                &js,
                Language::JavaScript,
                "main.js",
                js_source,
                "ActiveWidget",
                "first.js",
            ),
        ] {
            let path = root.join(path);
            fs::write(&path, source).unwrap();
            let reference = source.lines().last().unwrap();
            let character = reference.find(symbol).unwrap();
            let offset = source.rfind(symbol).unwrap();
            let root_file = root.join(target);
            let open = if language == Language::JavaScript {
                HashMap::from([(
                    root_file,
                    Some("// unsaved edit\nexport class Widget {}\n".into()),
                )])
            } else {
                HashMap::new()
            };
            let result = super::super::resolve(
                (&path, source, offset),
                (source.lines().count() - 1, character),
                language,
                symbol,
                Some(root),
                open,
                canonical_project_root(&path, Some(root), language)
                    .as_deref()
                    .map(|approved_root| ToolScope {
                        workspace: Some(root),
                        approved_root,
                        pool: None,
                    }),
            );
            assert!(
                matches!(result, Lookup::Resolved(ref path, line, _) if path.ends_with(target)
                    && (language != Language::JavaScript || line == 1)),
                "failed to resolve {symbol} in {path:?} (got {})",
                match result {
                    Lookup::Resolved(ref target, line, col) => format!("{target:?}:{line}:{col}"),
                    Lookup::Ambiguous => "multiple targets".into(),
                    _ => "no target".into(),
                }
            );
        }
    }
}
