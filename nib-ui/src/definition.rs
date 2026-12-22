pub(crate) mod semantic;

use crate::{syntax::Language, workspace::scan_files};
use regex::Regex;
use std::collections::HashMap;
use std::fs::File;
use std::io::Read;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, OnceLock};

pub const MAX_SOURCE_BYTES: usize = 2 * 1024 * 1024;
const IDENTIFIER: &str = r"[\p{XID_Start}_$][\p{XID_Continue}$]*";

pub enum Lookup {
    Found(PathBuf, usize),
    Resolved(PathBuf, usize, usize),
    Missing,
    Ambiguous,
}

fn declaration_rules(language: Language) -> Option<&'static Regex> {
    let pattern = match language {
        Language::Rust => {
            r"\bfn\s+(?:r#)?(@)|\b(?:struct|enum|trait|union|type)\s+(?:r#)?(?P<type_name>@)"
        }
        Language::JavaScript => {
            r"\b(?:class|interface|enum)\s+(?P<type_name>@)|\bfunction(?:\s*\*\s*|\s+)(@)\s*(?:<[^>\r\n]+>)?\s*\(|\b(?:const|let|var)\s+(@)\s*(?::[^=;\r\n]+)?=\s*(?:async\s+)?(?:function\b|(?:<[^>\r\n]+>\s*)?(?:\([^;{}]*\)|@)\s*(?::[^=;{}]+)?=>)|(?:^|[{},;])\s*(?:(?:public|private|protected|static|async|override|get|set)\s+)*\*?(@)\s*(?:<[^>\r\n]+>)?\s*\([^;{}]*\)\s*(?::[^;{}\r\n]+)?\{"
        }
        Language::Python => r"\bdef\s+(@)|\bclass\s+(?P<type_name>@)",
        Language::Go => {
            r"\btype\s+(?P<type_name>@)|\bfunc\s+(?:\([^)]*\)\s*)?(@)\s*(?:\[[^\]]*\])?\s*\("
        }
        Language::Swift => {
            r"\bfunc\s+(@)|\b(?:actor|class|enum|protocol|struct|typealias)\s+(?P<type_name>@)"
        }
        Language::Kotlin => {
            r"\b(?:class|interface|object|typealias)\s+(?P<type_name>@)|\bfun\s+(?:<[^>]+>\s*)?(?:@\.)*(@)\s*\("
        }
        Language::Ruby => {
            r"\bdef\s+(?:(?:self|@)\.|(?:@::)*)(@[!?]?)|\b(?:class|module)\s+(?:(?:self|@)\.|(?:@::)*)(?P<type_name>@[!?]?)"
        }
        Language::Php => {
            r"(?i:\bfunction\s+)&?\s*(@)|(?i:\b(?:class|interface|trait|enum)\s+)&?\s*(?P<type_name>@)"
        }
        Language::Shell => {
            r"(?:^|[;{}])[ \t]*(?:function[ \t]+(@)(?:[ \t]*\([ \t]*\))?|(@)[ \t]*\([ \t]*\))[ \t\r\n]*\{"
        }
        Language::C | Language::Java | Language::CSharp => {
            r"\b(?:class|interface|struct|enum(?:\s+class)?|union|record(?:\s+(?:class|struct))?)\s+(?P<type_name>@)|(?:^|[;{}])\s*(?:(?:@::)*@(?:<[^;{}\r\n]+>)?(?:\s*\[\])*(?:\s+|\s*[*&]\s*)|[*&]\s*)+(?:@::)*(@)\s*(?:<[^>\r\n]+>)?\s*\([^;{}]*\)\s*(?:(?:const|noexcept|override|final|throws\s+(?:@\.)*@(?:\s*,\s*(?:@\.)*@)*)\s*)*(?:\{|=>)"
        }
        _ => return None,
    };
    static RULES: [OnceLock<Regex>; Language::COUNT] = [const { OnceLock::new() }; Language::COUNT];
    Some(RULES[language as usize].get_or_init(|| {
        Regex::new(&format!("(?m){}", pattern.replace('@', IDENTIFIER)))
            .expect("valid declaration patterns")
    }))
}

pub fn supports(language: Language) -> bool {
    declaration_rules(language).is_some()
}

pub fn symbol_at(
    source: &str,
    offset: usize,
    allow_end: bool,
    language: Language,
) -> Option<Range<usize>> {
    static IDENTIFIERS: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(IDENTIFIER).expect("valid identifier pattern"));
    static RUBY_IDENTIFIERS: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(&format!(r"(?:@@?)?{IDENTIFIER}[!?]?")).expect("valid Ruby identifier pattern")
    });
    let rules = if language == Language::Ruby {
        &*RUBY_IDENTIFIERS
    } else {
        &*IDENTIFIERS
    };
    rules.find_iter(source).find_map(|symbol| {
        (symbol.start() <= offset && (offset < symbol.end() || allow_end && offset == symbol.end()))
            .then(|| symbol.range())
    })
}

fn masked_source(source: &str, language: Language) -> String {
    // Keep byte offsets and line boundaries while hiding strings and comments.
    let mut code = source.as_bytes().to_vec();
    for ignored in language.ignored().find_iter(source) {
        for byte in &mut code[ignored.range()] {
            if !matches!(*byte, b'\r' | b'\n') {
                *byte = b' ';
            }
        }
    }
    String::from_utf8(code).expect("mask preserves UTF-8")
}

// The first offset determines scope. The second is the identifier to jump to.
fn binding_offsets(code: &str, language: Language, name: &str) -> Vec<(usize, usize)> {
    static JS: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(&format!(
            r"\b(?:const|let|var)\s+(?:(?P<object>\{{[^{{}}]*\}})|(?P<array>\[[^\[\]]*\])|(?P<names>{IDENTIFIER}(?:[ \t]*,[ \t]*{IDENTIFIER})*))"
        ))
        .unwrap()
    });
    static GO: LazyLock<Regex> = LazyLock::new(|| {
        let names = format!(r"{IDENTIFIER}(?:[ \t]*,[ \t]*{IDENTIFIER})*");
        Regex::new(&format!(
            r"(?m)\b(?:var|const)\s+(?:(?P<group>\()|(?P<names>{names}))|\b(?P<short>{names})[ \t]*:="
        ))
        .unwrap()
    });
    static GO_GROUP: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(&format!(
            r"(?m)^[ \t]*({IDENTIFIER}(?:[ \t]*,[ \t]*{IDENTIFIER})*)"
        ))
        .unwrap()
    });
    static RUBY: LazyLock<Regex> = LazyLock::new(|| {
        let variable = format!(r"(?:@@?)?{IDENTIFIER}");
        Regex::new(&format!(
            r"(?m)(?:^|;)[ \t]*(?P<names>{variable}(?:[ \t]*,[ \t]*{variable})*)[ \t]*=(?:[^=>~]|\z)"
        ))
        .unwrap()
    });
    static NAME: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(&format!(r"(?:@@?)?{IDENTIFIER}")).unwrap());

    let rules = match language {
        Language::JavaScript => &*JS,
        Language::Go => &*GO,
        Language::Ruby => &*RUBY,
        _ => return Vec::new(),
    };
    let mut offsets = Vec::new();
    let mut collect = |text: &str, start: usize, scope_at: usize| {
        offsets.extend(
            NAME.find_iter(text)
                .filter(|word| word.as_str() == name)
                .map(|word| (scope_at, start + word.start())),
        );
    };
    for captures in rules.captures_iter(code) {
        if let Some(object) = captures.name("object").or_else(|| captures.name("array")) {
            let mut start = object.start();
            for item in object.as_str().split_inclusive(',') {
                let declaration = item.split('=').next().unwrap();
                let binding_start = declaration.rfind(':').map_or(0, |colon| colon + 1);
                collect(
                    &declaration[binding_start..],
                    start + binding_start,
                    captures.get(0).unwrap().start(),
                );
                start += item.len();
            }
        } else if let Some(names) = captures.name("names").or_else(|| captures.name("short")) {
            collect(names.as_str(), names.start(), names.start());
        } else if let Some(group) = captures.name("group") {
            // A declaration group may contain calls in its initializers.
            let start = group.end();
            let mut depth = 1;
            let end = code[start..].bytes().position(|byte| {
                match byte {
                    b'(' => depth += 1,
                    b')' => depth -= 1,
                    _ => {}
                }
                depth == 0
            });
            if let Some(end) = end {
                for declaration in GO_GROUP.captures_iter(&code[start..start + end]) {
                    let names = declaration.get(1).unwrap();
                    collect(names.as_str(), start + names.start(), group.start());
                }
            }
        }
    }
    offsets.extend(parameter_offsets(code, language, name));
    offsets.sort_unstable();
    offsets.dedup();
    offsets
}

fn parameter_offsets(code: &str, language: Language, name: &str) -> Vec<(usize, usize)> {
    static JS: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(&format!(
            r"\bfunction(?:\s*\*\s*|\s+)(?:{IDENTIFIER}\s*)?\((?P<params>[^()]*)\)\s*(?::[^{{\r\n]+)?(?P<body>\{{)"
        ))
        .unwrap()
    });
    static GO: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(&format!(
            r"\bfunc\s+(?:\((?P<receiver>[^()]*)\)\s*)?{IDENTIFIER}\s*(?:\[[^\]]*\])?\s*\((?P<params>[^()]*)\)[^{{\r\n]*(?P<body>\{{)"
        ))
        .unwrap()
    });
    static RUBY: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(&format!(
            r"\bdef[ \t]+(?:self\.)?{IDENTIFIER}[!?]?[ \t]*\((?P<params>[^()]*)\)"
        ))
        .unwrap()
    });
    static PARAMETER: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(&format!(r"^[ \t\r\n]*(?:\.\.\.|\*\*?|&)?({IDENTIFIER})")).unwrap()
    });
    let rules = match language {
        Language::JavaScript => &*JS,
        Language::Go => &*GO,
        Language::Ruby => &*RUBY,
        _ => return Vec::new(),
    };
    let mut offsets = Vec::new();
    for signature in rules.captures_iter(code) {
        let params = signature.name("params").unwrap();
        let scope_at = signature
            .name("body")
            .map_or(params.start(), |body| body.end());
        for list in std::iter::once(params).chain(signature.name("receiver")) {
            let mut position = list.start();
            for param in list.as_str().split_inclusive(',') {
                if let Some(capture) = PARAMETER.captures(param) {
                    let identifier = capture.get(1).unwrap();
                    if identifier.as_str() == name {
                        offsets.push((scope_at, position + identifier.start()));
                    }
                }
                position += param.len();
            }
        }
    }
    offsets
}

fn scoped_binding(
    code: &str,
    language: Language,
    name: &str,
    reference: Option<usize>,
) -> Option<usize> {
    static BRACES: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[{}]").unwrap());
    static RUBY_SCOPE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"(?m)(?:^|;)[ \t]*(def|class|module|if|unless|case|begin|while|until|for|end)\b|\b(do)\b[ \t]*(?:\|[^|\r\n]*\|[ \t]*)?$",
        )
        .unwrap()
    });
    let bindings = binding_offsets(code, language, name);
    if bindings.is_empty() {
        return None;
    }

    // A scope is identified by its opening byte offset. Ruby control-flow
    // blocks share locals with their enclosing method, class or module.
    let mut scopes = vec![("", 0)];
    let mut definitions = HashMap::new();
    let mut offsets = bindings.into_iter().peekable();
    let mut reference_scopes = None;
    let mut record_until = |end, scopes: &[(&str, usize)]| {
        let record_reference =
            reference_scopes.is_none() && reference.is_some_and(|reference| reference < end);
        if !record_reference && offsets.peek().is_none_or(|&(position, _)| position >= end) {
            return;
        }
        let visible: Vec<_> = if language == Language::Ruby {
            if name.starts_with('$') {
                vec![0]
            } else if name.starts_with('@') || name.starts_with(char::is_uppercase) {
                scopes
                    .iter()
                    .filter(|(kind, _)| matches!(*kind, "" | "class" | "module"))
                    .map(|(_, offset)| *offset)
                    .collect()
            } else {
                vec![
                    scopes
                        .iter()
                        .rfind(|(kind, _)| matches!(*kind, "" | "def" | "class" | "module"))
                        .unwrap()
                        .1,
                ]
            }
        } else {
            scopes.iter().map(|(_, offset)| *offset).collect()
        };
        let scope = *visible.last().unwrap();
        while offsets.peek().is_some_and(|&(position, _)| position < end) {
            let (_, offset) = offsets.next().unwrap();
            if scope == 0
                || reference.is_some_and(|reference| offset <= reference)
                || name.starts_with('@')
            {
                definitions.entry(scope).or_insert(offset);
            }
        }
        if record_reference {
            reference_scopes = Some(visible);
        }
    };

    if language == Language::Ruby {
        let mut last_loop_end = 0;
        for capture in RUBY_SCOPE.captures_iter(code) {
            let token = capture.get(1).or_else(|| capture.get(2)).unwrap();
            record_until(token.start(), &scopes);
            match token.as_str() {
                "end" if scopes.len() > 1 => {
                    scopes.pop();
                }
                "end" => {}
                "do" if token.start() < last_loop_end => {}
                kind => {
                    if matches!(kind, "while" | "until" | "for") {
                        last_loop_end = code[token.end()..]
                            .find('\n')
                            .map_or(code.len(), |n| token.end() + n);
                    }
                    scopes.push((kind, token.end()));
                }
            }
        }
    } else {
        for token in BRACES.find_iter(code) {
            record_until(token.start(), &scopes);
            if token.as_str() == "{" {
                scopes.push(("{", token.end()));
            } else if scopes.len() > 1 {
                scopes.pop();
            }
        }
    }
    record_until(code.len() + 1, &scopes);
    reference_scopes
        .unwrap_or_else(|| vec![0])
        .iter()
        .rev()
        .find_map(|scope| definitions.get(scope).copied())
}

fn declarations<'a>(
    rules: &'a Regex,
    code: &'a str,
) -> impl Iterator<Item = (regex::Match<'a>, bool)> + 'a {
    let mut start = 0;
    std::iter::from_fn(move || {
        let captures = rules.captures_at(code, start)?;
        let identifier = captures.iter().skip(1).flatten().next().unwrap();
        // Resume at the identifier so a signature cannot hide a nested declaration.
        start = identifier.end();
        Some((identifier, captures.name("type_name").is_some()))
    })
}

#[derive(Clone)]
pub struct Function {
    pub name: String,
    pub offset: usize,
    pub line: usize,
}

pub fn functions(source: &str, language: Language) -> Vec<Function> {
    let Some(rules) = declaration_rules(language) else {
        return Vec::new();
    };
    if source.len() > MAX_SOURCE_BYTES || source.contains('\0') {
        return Vec::new();
    }
    let code = masked_source(source, language);
    let mut newlines = source
        .match_indices(['\r', '\n'])
        .filter(|&(offset, ending)| {
            ending == "\r" || offset == 0 || source.as_bytes()[offset - 1] != b'\r'
        })
        .peekable();
    let mut line = 1;
    // shortcut: lexical patterns cover common declarations; use language parsers for more syntax.
    declarations(rules, &code)
        .filter(|(identifier, is_type)| {
            !is_type
                && !(matches!(
                    language,
                    Language::JavaScript | Language::C | Language::Java | Language::CSharp
                ) && matches!(
                    identifier.as_str(),
                    "if" | "for"
                        | "while"
                        | "switch"
                        | "catch"
                        | "with"
                        | "foreach"
                        | "synchronized"
                ))
        })
        .map(|(identifier, _)| {
            while newlines
                .next_if(|&(offset, _)| offset < identifier.start())
                .is_some()
            {
                line += 1;
            }
            Function {
                name: identifier.as_str().to_owned(),
                offset: identifier.start(),
                line,
            }
        })
        .collect()
}

fn matches(source: &str, language: Language, name: &str, reference: Option<usize>) -> Vec<usize> {
    if source.len() > MAX_SOURCE_BYTES || !source.contains(name) {
        return Vec::new();
    }
    let Some(rules) = declaration_rules(language) else {
        return Vec::new();
    };
    let code = masked_source(source, language);
    let qualified = reference.is_some_and(|offset| code[..offset].trim_end().ends_with(['.', ':']));
    if !qualified {
        if let Some(binding) = scoped_binding(&code, language, name, reference) {
            return vec![binding];
        }
    }
    declarations(rules, &code)
        .filter(|(identifier, _)| identifier.as_str() == name)
        .map(|(identifier, _)| identifier.start())
        .take(2)
        .collect()
}

fn outcome(path: &Path, offsets: &[usize]) -> Lookup {
    match offsets {
        [offset] => Lookup::Found(path.to_owned(), *offset),
        [] => Lookup::Missing,
        _ => Lookup::Ambiguous,
    }
}

pub fn read_source(path: &Path) -> Option<String> {
    let file = File::open(path).ok()?;
    if file.metadata().ok()?.len() > MAX_SOURCE_BYTES as u64 {
        return None;
    }
    let mut source = String::new();
    file.take(MAX_SOURCE_BYTES as u64 + 1)
        .read_to_string(&mut source)
        .ok()?;
    (source.len() <= MAX_SOURCE_BYTES && !source.contains('\0')).then_some(source)
}

fn is_interpolation(literal: &str, offset: usize, language: Language) -> bool {
    let marker = match (language, literal.as_bytes().first()) {
        (Language::JavaScript, Some(b'`')) => b'$',
        (Language::Ruby, Some(b'"')) => b'#',
        _ => return false,
    };
    let mut depth = 0;
    let mut escaped = false;
    let bytes = literal.as_bytes();
    for (index, &byte) in bytes[..offset].iter().enumerate() {
        if escaped {
            escaped = false;
        } else if byte == b'\\' {
            escaped = true;
        } else if byte == b'{' && depth > 0 {
            depth += 1;
        } else if byte == b'{'
            && index > 0
            && bytes[index - 1] == marker
            && (index < 2 || bytes[index - 2] != b'\\')
        {
            depth = 1;
        } else if byte == b'}' && depth > 0 {
            depth -= 1;
        }
    }
    depth > 0
}

pub fn resolve(
    current: (&Path, &str, usize),
    position: (usize, usize),
    language: Language,
    name: &str,
    root: Option<&Path>,
    open: HashMap<PathBuf, Option<String>>,
    trusted_root: Option<&Path>,
) -> Lookup {
    let (path, source, _) = current;
    if let Some(approved_root) = trusted_root {
        let scope = semantic::ToolScope {
            workspace: root,
            approved_root,
        };
        if let Some(result) = semantic::lookup(path, source, position, language, scope, &open) {
            return result;
        }
    }
    lookup(current, language, name, root, open)
}

pub fn utf16_to_byte(line: &str, character: usize) -> Option<usize> {
    let mut units = 0;
    for (offset, value) in line.char_indices() {
        if units == character {
            return Some(offset);
        }
        units += value.len_utf16();
    }
    (units == character).then_some(line.len())
}

pub fn lookup(
    current: (&Path, &str, usize),
    language: Language,
    name: &str,
    root: Option<&Path>,
    open: HashMap<PathBuf, Option<String>>,
) -> Lookup {
    let (path, source, offset) = current;
    if language.ignored().find_iter(source).any(|token| {
        token.range().contains(&offset)
            && !is_interpolation(token.as_str(), offset - token.start(), language)
    }) {
        return Lookup::Missing;
    }
    let local = matches(source, language, name, Some(offset));
    if !local.is_empty() {
        return outcome(path, &local);
    }

    let mut result = Lookup::Missing;
    let disk = if let Some(root) = root.filter(|root| path.starts_with(root)) {
        scan_files(root).0
    } else {
        path.parent()
            .and_then(|directory| std::fs::read_dir(directory).ok())
            .into_iter()
            .flatten()
            .take(20_000)
            .flatten()
            .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_file()))
            .map(|entry| entry.path())
            .collect()
    };
    let closed = disk.iter().filter(|path| !open.contains_key(*path));
    for (candidate, source) in open
        .iter()
        .filter_map(|(path, source)| source.as_deref().map(|source| (path, Some(source))))
        .chain(closed.map(|path| (path, None)))
    {
        if candidate == path || Language::for_path(candidate) != Some(language) {
            continue;
        }
        let loaded;
        let source = match source {
            Some(source) => source,
            None => {
                loaded = read_source(candidate);
                let Some(source) = loaded.as_deref() else {
                    continue;
                };
                source
            }
        };
        match outcome(candidate, &matches(source, language, name, None)) {
            Lookup::Missing => {}
            found @ Lookup::Found(..) if matches!(result, Lookup::Missing) => result = found,
            _ => return Lookup::Ambiguous,
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handles_functions_and_types_in_supported_languages() {
        for (language, source, name) in [
            (
                Language::Rust,
                "/*\nfn café() {}\n*/\npub fn café() {}",
                "café",
            ),
            (
                Language::JavaScript,
                "const run = (x: string): string => x;",
                "run",
            ),
            (
                Language::JavaScript,
                "class Box {\n static make(): Box { if (empty) { return new Box() } }\n}",
                "make",
            ),
            (
                Language::Python,
                "doc = \"\"\"\ndef render(): pass\n\"\"\"\nasync def render(): pass",
                "render",
            ),
            (Language::C, "void render(int n)\n{ }", "render"),
            (
                Language::C,
                "std::string Widget::render() const {}",
                "render",
            ),
            (Language::Go, "func (w *Widget) Draw() {}", "Draw"),
            (
                Language::Java,
                "class Widget { public void render() {} }",
                "render",
            ),
            (
                Language::CSharp,
                "public string Render() => \"ok\";",
                "Render",
            ),
            (Language::Swift, "public struct Widget {}", "Widget"),
            (Language::Swift, "public func render() {}", "render"),
            (Language::Kotlin, "fun String.render() {}", "render"),
            (Language::Ruby, "def self.ready?; end", "ready?"),
            (Language::Php, "public function render() {}", "render"),
            (Language::Shell, "render () { echo hello; }", "render"),
        ] {
            let offset = source.rfind(name).unwrap();
            assert_eq!(
                matches(source, language, name, None),
                vec![offset],
                "{source}"
            );
            let functions = functions(source, language);
            let results: Vec<_> = functions
                .iter()
                .map(|function| (function.name.as_str(), function.offset))
                .collect();
            if name == "Widget" {
                assert!(results.is_empty(), "{source}");
            } else {
                assert_eq!(results, vec![(name, offset)], "{source}");
            }
        }
    }

    #[test]
    fn jumps_from_uses_to_variables_in_go_ruby_and_javascript() {
        for (filename, source, declaration, use_site, name) in [
            (
                "main.go",
                "package main\nvar count = 0\nfunc main() {\n  count, err := count + 1, error(nil)\n  println(err)\n}",
                "err :=", "err)", "err",
            ),
            (
                "main.go",
                "package main\nfunc old() { value := 1 }\nfunc main() { value := 2; println(value) }",
                "value := 2", "value)", "value",
            ),
            (
                "main.go",
                "package main\nconst (\n greeting = \"hello\"\n)\nfunc main() { println(greeting) }",
                "greeting =", "greeting)", "greeting",
            ),
            (
                "main.rb",
                "def first\n  label = 0\nend\ndef second\n  label = 1\n  label = label + 1\n  puts label\nend",
                "label = 1", "label\nend", "label",
            ),
            (
                "main.rb",
                "class Counter\n def initialize\n  @count = 0\n end\n def tick\n  puts @count\n end\nend",
                "@count =", "@count\n", "@count",
            ),
            (
                "main.js",
                "const name = 'outer';\nfunction greet() { const name = 'inner'; console.log(name); }",
                "name = 'inner'", "name)", "name",
            ),
            (
                "main.js",
                "const { title: label = 'untitled' } = data;\nconsole.log(label);",
                "label =", "label)", "label",
            ),
            (
                "main.js",
                "let [first, second = fallback] = pair;\nconsole.log(second);",
                "second =", "second)", "second",
            ),
            (
                "main.jsx",
                "let title;\nconsole.log(title);",
                "title;", "title)", "title",
            ),
        ] {
            let path = Path::new(filename);
            let language = Language::for_path(path).unwrap();
            let click = source.rfind(use_site).unwrap();
            let symbol = symbol_at(source, click + 1, false, language).unwrap();
            assert_eq!(&source[symbol.clone()], name, "{source}");
            assert!(matches!(
                lookup((path, source, symbol.start), language, name, None, HashMap::new()),
                Lookup::Found(_, offset) if offset == source.find(declaration).unwrap()
            ), "{source}");
        }
    }

    #[test]
    fn jumps_to_function_parameters_from_the_body() {
        for (path, source, name) in [
            (
                "main.go",
                "func (c *Counter) add(amount int) { c.total += amount }",
                "c",
            ),
            (
                "main.go",
                "func (c *Counter) add(amount int) { c.total += amount }",
                "amount",
            ),
            ("main.rb", "def greet(name)\n  puts name\nend", "name"),
            ("main.js", "function greet(name) { return name; }", "name"),
        ] {
            let path = Path::new(path);
            let language = Language::for_path(path).unwrap();
            let offset = source.rfind(name).unwrap();
            assert!(
                matches!(
                    lookup((path, source, offset), language, name, None, HashMap::new()),
                    Lookup::Found(_, offset) if offset == source.find(&format!("({name}")).unwrap() + 1
                ),
                "{source}"
            );
        }
    }

    #[test]
    fn finds_local_bindings_inside_interpolated_strings() {
        for (path, source, name) in [
            (
                "main.js",
                "let title = 'demo';\nconsole.log(`the ${title}`);",
                "title",
            ),
            ("main.rb", "title = 'demo'\nputs \"the #{title}\"", "title"),
        ] {
            let path = Path::new(path);
            let language = Language::for_path(path).unwrap();
            let offset = source.rfind(name).unwrap();
            assert!(
                matches!(
                    lookup((path, source, offset), language, name, None, HashMap::new()),
                    Lookup::Found(_, offset) if offset == source.find(name).unwrap()
                ),
                "{source}"
            );
        }
    }

    #[test]
    fn jumps_to_functions_in_neighboring_source_files() {
        let project = tempfile::tempdir().unwrap();
        for (caller, target, source, implementation, name) in [
            (
                "main.go",
                "helper.go",
                "package main\nfunc main() { greet() }",
                "package main\nfunc greet() {}",
                "greet",
            ),
            (
                "main.rb",
                "helper.rb",
                "require_relative 'helper'\ngreet!",
                "def greet!; end",
                "greet!",
            ),
            (
                "main.js",
                "helper.js",
                "import { greet } from './helper.js';\ngreet();",
                "export function greet() {}",
                "greet",
            ),
        ] {
            let caller = project.path().join(caller);
            let target = project.path().join(target);
            std::fs::write(&target, implementation).unwrap();
            let language = Language::for_path(&caller).unwrap();
            let offset = source.rfind(name).unwrap();
            assert!(
                matches!(
                    lookup((&caller, source, offset), language, name, None, HashMap::new()),
                    Lookup::Found(path, offset) if path == target && offset == implementation.find(name).unwrap()
                ),
                "{source}"
            );
        }
    }

    #[test]
    fn resolves_unicode_symbol_at_its_call_and_ignores_comments() {
        let path = Path::new("main.rs");
        let source = "fn café() {}\r\n// café()\r\ncafé()";
        let call = source.rfind("café").unwrap();
        assert_eq!(
            symbol_at(&source[call..], 4, false, Language::Rust),
            Some(0..5)
        );
        assert_eq!(symbol_at("café()", 5, false, Language::Rust), None);
        assert_eq!(symbol_at("café()", 5, true, Language::Rust), Some(0..5));
        assert!(matches!(
            lookup(
                (path, source, call),
                Language::Rust,
                "café",
                None,
                HashMap::new()
            ),
            Lookup::Found(_, 3)
        ));
        assert!(matches!(
            lookup(
                (path, source, source.find("//").unwrap() + 3),
                Language::Rust,
                "café",
                None,
                HashMap::new()
            ),
            Lookup::Missing
        ));
    }

    #[test]
    fn finds_workspace_definitions_using_unsaved_tabs_and_reports_duplicates() {
        let workspace = tempfile::tempdir().unwrap();
        let root = workspace.path();
        let current = root.join("main.ts");
        let target = root.join("functions.ts");
        let duplicate = root.join("other.ts");
        let source = "render()";
        std::fs::write(&target, "export function render() {}").unwrap();
        assert!(matches!(
            lookup((&current, source, 0), Language::JavaScript, "render", Some(root), HashMap::new()),
            Lookup::Found(path, 16) if path == target
        ));
        let open = HashMap::from([(target.clone(), Some("export function renamed() {}".into()))]);
        assert!(matches!(
            lookup(
                (&current, source, 0),
                Language::JavaScript,
                "render",
                Some(root),
                open
            ),
            Lookup::Missing
        ));
        std::fs::write(&duplicate, "function render() {}").unwrap();
        assert!(matches!(
            lookup(
                (&current, source, 0),
                Language::JavaScript,
                "render",
                Some(root),
                HashMap::new()
            ),
            Lookup::Ambiguous
        ));
    }
}
