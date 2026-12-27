use super::*;

#[derive(Debug)]
pub enum Action {
    Complete,
    Hover,
    Diagnose,
    Format { tab_size: usize, spaces: bool },
    References,
    Rename(String),
}

#[derive(Debug)]
pub struct Location {
    pub path: PathBuf,
    pub start: (usize, usize),
    pub end: (usize, usize),
}

#[derive(Debug)]
pub struct Edit {
    pub location: Location,
    pub text: String,
}

#[derive(Debug)]
pub struct Item {
    pub label: String,
    pub location: Option<Location>,
    pub edit: Option<Edit>,
}

#[derive(Debug)]
pub enum Reply {
    Items(Vec<Item>),
    Edits(Vec<Edit>),
    Hover(String),
}

pub fn request(
    path: &Path,
    text: &str,
    position: (usize, usize),
    language: Language,
    scope: ToolScope<'_>,
    open: &HashMap<PathBuf, Option<String>>,
    action: &Action,
) -> Result<Reply, String> {
    let scope = if matches!(action, Action::Diagnose) {
        ToolScope {
            pool: None,
            ..scope
        }
    } else {
        scope
    };
    let session = session(path, text, language, scope, open, true).ok_or_else(|| {
        "Language server unavailable. Install gopls, Ruby LSP, rust-analyzer, or TypeScript's language tools for this file.".to_owned()
    })?;
    let reply = if session.tsserver {
        typescript(&session.server, path, position, action, text)
    } else {
        lsp(&session, path, position, action, text)
    };
    if reply.is_some() {
        session.recycle();
    }
    reply.ok_or_else(|| "The language server did not return a supported result.".into())
}

fn lsp(
    session: &Session,
    path: &Path,
    (line, character): (usize, usize),
    action: &Action,
    source: &str,
) -> Option<Reply> {
    let server = &session.server;
    let mut params = json!({"textDocument": {"uri": session.uri}, "position": {"line": line, "character": character}});
    let method = match action {
        Action::Complete => "completion",
        Action::Hover => "hover",
        Action::Diagnose => "diagnostic",
        Action::References => {
            params["context"] = json!({"includeDeclaration": true});
            "references"
        }
        Action::Format { tab_size, spaces } => {
            params.as_object_mut()?.remove("position");
            params["options"] = json!({"tabSize": tab_size, "insertSpaces": spaces});
            "formatting"
        }
        Action::Rename(name) => {
            params["newName"] = json!(name);
            "rename"
        }
    };
    if matches!(action, Action::Diagnose) {
        params.as_object_mut()?.remove("position");
    }
    let request_id = server.request_id();
    server
        .send(&json!({
            "jsonrpc": "2.0", "id": request_id, "method": format!("textDocument/{method}"), "params": params
        }))
        .ok()?;
    if matches!(action, Action::Diagnose) {
        if let Some(items) = server.diagnostics.borrow_mut().remove(&session.uri) {
            return Some(Reply::Items(diagnostics(&items, path)));
        }
        while let Some(event) = server.event() {
            if event["id"] == request_id && event["result"]["items"].is_array() {
                return Some(Reply::Items(diagnostics(
                    event["result"]["items"].as_array()?,
                    path,
                )));
            }
            if event["method"] == "textDocument/publishDiagnostics"
                && event["params"]["uri"] == session.uri
            {
                return Some(Reply::Items(diagnostics(
                    event["params"]["diagnostics"].as_array()?,
                    path,
                )));
            }
        }
        return None;
    }
    let response = server.response("id", request_id)?;
    let result = response.get("result")?;
    match action {
        Action::Complete => {
            let items = result.as_array().or_else(|| result["items"].as_array());
            Some(Reply::Items(
                items
                    .into_iter()
                    .flatten()
                    .filter_map(|item| {
                        let label = item["label"].as_str()?;
                        // Snippets and additional edits need their own insertion flow.
                        if item["insertTextFormat"] == 2
                            || item["additionalTextEdits"]
                                .as_array()
                                .is_some_and(|edits| !edits.is_empty())
                        {
                            return None;
                        }
                        let edit = &item["textEdit"];
                        let fallback = Location {
                            path: path.into(),
                            start: completion_start(source, (line, character)),
                            end: (line, character),
                        };
                        let location = location(
                            edit.get("range")
                                .or_else(|| edit.get("insert"))
                                .unwrap_or(&Value::Null),
                            path,
                        )
                        .unwrap_or(fallback);
                        Some(Item {
                            label: label.into(),
                            location: None,
                            edit: Some(Edit {
                                location,
                                text: edit["newText"]
                                    .as_str()
                                    .or_else(|| item["insertText"].as_str())
                                    .unwrap_or(label)
                                    .into(),
                            }),
                        })
                    })
                    .take(200)
                    .collect(),
            ))
        }
        Action::Hover => Some(Reply::Hover(contents(&result["contents"]))),
        Action::Diagnose => unreachable!(),
        Action::References => Some(Reply::Items(
            result
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|item| reference(location(&item["range"], &file_uri(&item["uri"])?)?))
                .take(1000)
                .collect(),
        )),
        Action::Format { .. } => Some(Reply::Edits(lsp_edits(result.as_array()?, path)?)),
        Action::Rename(_) => {
            let mut edits = Vec::new();
            if let Some(changes) = result["changes"].as_object() {
                for (uri, changes) in changes {
                    edits.extend(lsp_edits(changes.as_array()?, &file_uri(&json!(uri))?)?);
                }
            }
            if let Some(changes) = result["documentChanges"].as_array() {
                for change in changes {
                    edits.extend(lsp_edits(
                        change["edits"].as_array()?,
                        &file_uri(&change["textDocument"]["uri"])?,
                    )?);
                }
            }
            Some(Reply::Edits(edits))
        }
    }
}

fn typescript(
    server: &Server,
    path: &Path,
    (line, column): (usize, usize),
    action: &Action,
    source: &str,
) -> Option<Reply> {
    let mut args = json!({"file": path, "line": line + 1, "offset": column + 1});
    let method = match action {
        Action::Complete => "completionInfo",
        Action::Hover => "quickinfo",
        Action::References => "references",
        Action::Rename(_) => {
            args["findInStrings"] = json!(false);
            args["findInComments"] = json!(false);
            "rename"
        }
        Action::Format { tab_size, spaces } => {
            let lines = source.split('\n').count();
            let end = source
                .rsplit('\n')
                .next()?
                .trim_end_matches('\r')
                .encode_utf16()
                .count();
            args = json!({"file": path, "line": 1, "offset": 1, "endLine": lines, "endOffset": end + 1,
                "options": {"tabSize": tab_size, "indentSize": tab_size, "convertTabsToSpaces": spaces}});
            "format"
        }
        Action::Diagnose => {
            let mut items = Vec::new();
            for command in ["syntacticDiagnosticsSync", "semanticDiagnosticsSync"] {
                let id = server.request_id();
                server.send(&json!({"type": "request", "seq": id, "command": command, "arguments": {"file": path, "includeLinePosition": true}})).ok()?;
                let response = server.response("request_seq", id)?;
                items.extend(response["body"].as_array()?.iter().filter_map(|item| {
                    let start = ts_position(&item["startLocation"])?;
                    let end = ts_position(&item["endLocation"])?;
                    Some(Item {
                        label: contents(&item["message"]),
                        location: Some(Location {
                            path: path.into(),
                            start,
                            end,
                        }),
                        edit: None,
                    })
                }));
            }
            return Some(Reply::Items(items));
        }
    };
    let request_id = server.request_id();
    server
        .send(&json!({"type":"request", "seq":request_id, "command":method, "arguments":args}))
        .ok()?;
    let response = server.response("request_seq", request_id)?;
    let body = response.get("body")?;
    match action {
        Action::Complete => Some(Reply::Items(
            body["entries"]
                .as_array()?
                .iter()
                .filter_map(|entry| {
                    let label = entry["name"].as_str()?;
                    if entry["hasAction"] == true || entry["isSnippet"] == true {
                        return None;
                    }
                    let span = entry
                        .get("replacementSpan")
                        .unwrap_or(&body["optionalReplacementSpan"]);
                    let location = ts_location(span, path).unwrap_or(Location {
                        path: path.into(),
                        start: completion_start(source, (line, column)),
                        end: (line, column),
                    });
                    Some(Item {
                        label: label.into(),
                        location: None,
                        edit: Some(Edit {
                            location,
                            text: entry["insertText"].as_str().unwrap_or(label).into(),
                        }),
                    })
                })
                .take(200)
                .collect(),
        )),
        Action::Hover => Some(Reply::Hover(format!(
            "{}\n{}",
            contents(&body["displayString"]),
            contents(&body["documentation"])
        ))),
        Action::References => Some(Reply::Items(
            body["refs"]
                .as_array()?
                .iter()
                .filter_map(|item| reference(ts_location(item, Path::new(item["file"].as_str()?))?))
                .take(1000)
                .collect(),
        )),
        Action::Rename(name) => {
            let mut edits = Vec::new();
            for entry in body["locs"].as_array()? {
                let file = Path::new(entry["file"].as_str()?);
                for span in entry["locs"].as_array()? {
                    edits.push(Edit {
                        location: ts_location(span, file)?,
                        text: format!(
                            "{}{name}{}",
                            span["prefixText"].as_str().unwrap_or_default(),
                            span["suffixText"].as_str().unwrap_or_default()
                        ),
                    });
                }
            }
            Some(Reply::Edits(edits))
        }
        Action::Format { .. } => Some(Reply::Edits(
            body.as_array()?
                .iter()
                .map(|item| {
                    Some(Edit {
                        location: ts_location(item, path)?,
                        text: item["newText"].as_str()?.into(),
                    })
                })
                .collect::<Option<Vec<_>>>()?,
        )),
        Action::Diagnose => unreachable!(),
    }
}

fn completion_start(source: &str, (line, column): (usize, usize)) -> (usize, usize) {
    let Some(text) = source.split('\n').nth(line) else {
        return (line, column);
    };
    let mut units = 0;
    let mut start = 0;
    for ch in text.chars() {
        if units >= column {
            break;
        }
        units += ch.len_utf16();
        if !(ch.is_alphanumeric() || ch == '_' || ch == '$') {
            start = units;
        }
    }
    (line, start.min(column))
}

fn ts_position(value: &Value) -> Option<(usize, usize)> {
    Some((
        index(&value["line"])?.checked_sub(1)?,
        index(&value["offset"])?.checked_sub(1)?,
    ))
}
fn ts_location(value: &Value, path: &Path) -> Option<Location> {
    Some(Location {
        path: path.into(),
        start: ts_position(&value["start"])?,
        end: ts_position(&value["end"])?,
    })
}
fn location(value: &Value, path: &Path) -> Option<Location> {
    let position = |value: &Value| Some((index(&value["line"])?, index(&value["character"])?));
    Some(Location {
        path: path.into(),
        start: position(&value["start"])?,
        end: position(&value["end"])?,
    })
}
fn file_uri(uri: &Value) -> Option<PathBuf> {
    Url::parse(uri.as_str()?).ok()?.to_file_path().ok()
}
fn lsp_edits(values: &[Value], path: &Path) -> Option<Vec<Edit>> {
    values
        .iter()
        .map(|edit| {
            Some(Edit {
                location: location(&edit["range"], path)?,
                text: edit["newText"].as_str()?.into(),
            })
        })
        .collect()
}
fn reference(location: Location) -> Option<Item> {
    Some(Item {
        label: format!(
            "{}:{}:{}",
            location.path.display(),
            location.start.0 + 1,
            location.start.1 + 1
        ),
        location: Some(location),
        edit: None,
    })
}
fn diagnostics(values: &[Value], path: &Path) -> Vec<Item> {
    values
        .iter()
        .filter_map(|item| {
            Some(Item {
                label: item["message"].as_str()?.to_owned(),
                location: Some(location(&item["range"], path)?),
                edit: None,
            })
        })
        .take(1000)
        .collect()
}
fn contents(value: &Value) -> String {
    if let Some(text) = value.as_str() {
        text.to_owned()
    } else if let Some(list) = value.as_array() {
        list.iter().map(contents).collect::<Vec<_>>().join("\n")
    } else {
        value["value"]
            .as_str()
            .or_else(|| value["text"].as_str())
            .unwrap_or_default()
            .to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires TypeScript language tools and Node.js"]
    fn typescript_language_tools_work_on_unsaved_source() {
        let project = tempfile::tempdir().unwrap();
        let root = project.path();
        fs::write(root.join("tsconfig.json"), "{}").unwrap();
        let path = root.join("main.ts");
        let source = "function greet(){return 1}
greet()
";
        fs::write(&path, "").unwrap();
        let pool = SessionPool::default();
        let call = |text, position, action| {
            request(
                &path,
                text,
                position,
                Language::JavaScript,
                ToolScope {
                    workspace: Some(root),
                    approved_root: &root.canonicalize().unwrap(),
                    pool: Some((&pool, pool.generation())),
                },
                &HashMap::new(),
                &action,
            )
            .unwrap()
        };
        assert!(
            matches!(call(source, (1, 2), Action::Hover), Reply::Hover(text) if text.contains("greet"))
        );
        let pid = pool
            .0
            .lock()
            .unwrap()
            .cached
            .as_ref()
            .unwrap()
            .1
            .server
            .child
            .id();
        assert!(
            matches!(call(source, (1, 2), Action::References), Reply::Items(items) if items.len() == 2)
        );
        assert_eq!(
            pool.0
                .lock()
                .unwrap()
                .cached
                .as_ref()
                .unwrap()
                .1
                .server
                .child
                .id(),
            pid
        );
        assert!(
            matches!(call(source, (1, 2), Action::Rename("welcome".into())), Reply::Edits(edits) if edits.len() == 2 && edits.iter().all(|edit| edit.text == "welcome"))
        );
        assert!(
            matches!(call(source, (0, 0), Action::Format { tab_size: 4, spaces: true }), Reply::Edits(edits) if !edits.is_empty())
        );
        let incomplete = "function greet(){return 1}
gre
";
        assert!(
            matches!(call(incomplete, (1, 3), Action::Complete), Reply::Items(items) if items.iter().any(|item| item.label == "greet"))
        );
        assert!(
            matches!(call(incomplete, (0, 0), Action::Diagnose), Reply::Items(items) if items.iter().any(|item| item.label.contains("gre")))
        );
    }

    #[test]
    #[ignore = "requires rust-analyzer, rustfmt and a Rust toolchain"]
    fn rust_language_tools_format_unsaved_source() {
        let project = tempfile::tempdir().unwrap();
        let root = project.path();
        fs::create_dir(root.join("src")).unwrap();
        fs::write(
            root.join("Cargo.toml"),
            "[package]\nname = \"nib-test\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        )
        .unwrap();
        let path = root.join("src/main.rs");
        fs::write(&path, "fn main() {}\n").unwrap();
        let source = "fn main(){let x=1;println!(\"{x}\");}\n";
        let result = request(
            &path,
            source,
            (0, 0),
            Language::Rust,
            ToolScope {
                workspace: Some(root),
                approved_root: &root.canonicalize().unwrap(),
                pool: None,
            },
            &HashMap::new(),
            &Action::Format {
                tab_size: 4,
                spaces: true,
            },
        )
        .unwrap();
        assert!(matches!(result, Reply::Edits(edits) if !edits.is_empty()));
        assert_eq!(fs::read_to_string(&path).unwrap(), "fn main() {}\n");
    }

    #[test]
    #[ignore = "requires an installed gopls and Go toolchain"]
    fn go_language_tools_work_on_unsaved_source() {
        let project = tempfile::tempdir().unwrap();
        let root = project.path();
        fs::write(
            root.join("go.mod"),
            "module example.org/nibtest\n\ngo 1.21\n",
        )
        .unwrap();
        let path = root.join("main.go");
        let source = "package main\n\nfunc greet() int {return 1}\nfunc main(){_ = greet()}\n";
        fs::write(&path, "package main\n").unwrap();
        let pool = SessionPool::default();
        let call = |text, position, action| {
            request(
                &path,
                text,
                position,
                Language::Go,
                ToolScope {
                    workspace: Some(root),
                    approved_root: &root.canonicalize().unwrap(),
                    pool: Some((&pool, pool.generation())),
                },
                &HashMap::new(),
                &action,
            )
            .unwrap()
        };
        assert!(
            matches!(call(source, (3, 18), Action::Hover), Reply::Hover(text) if text.contains("greet"))
        );
        let pid = pool
            .0
            .lock()
            .unwrap()
            .cached
            .as_ref()
            .unwrap()
            .1
            .server
            .child
            .id();
        assert!(
            matches!(call(source, (3, 18), Action::References), Reply::Items(items) if items.len() == 2)
        );
        assert_eq!(
            pool.0
                .lock()
                .unwrap()
                .cached
                .as_ref()
                .unwrap()
                .1
                .server
                .child
                .id(),
            pid
        );
        assert!(
            matches!(call(source, (3, 18), Action::Rename("welcome".into())), Reply::Edits(edits) if edits.len() == 2 && edits.iter().all(|edit| edit.text == "welcome"))
        );
        assert!(
            matches!(call(source, (0, 0), Action::Format { tab_size: 4, spaces: false }), Reply::Edits(edits) if !edits.is_empty())
        );
        let incomplete = "package main\n\nfunc greet() int {return 1}\nfunc main(){_ = gre}\n";
        assert!(
            matches!(call(incomplete, (3, 19), Action::Complete), Reply::Items(items) if items.iter().any(|item| item.label == "greet"))
        );
        assert!(
            matches!(call(incomplete, (0, 0), Action::Diagnose), Reply::Items(items) if items.iter().any(|item| item.label.contains("gre")))
        );
    }
}
