use crate::settings::Theme;
use glyphon::Color;
use regex::Regex;
use std::path::Path;
use std::sync::OnceLock;

const SLASH: &str = r"//[^\r\n]*|(?s:/\*.*?(?:\*/|\z))";
const HASH: &str = r"#[^\r\n]*";
const QUOTED: &str = r#""(?:\\.|[^"\\\r\n])*"|'(?:\\.|[^'\\\r\n])*'"#;
const BACKTICKS: &str = r"\x60(?:\\.|[^\x60\\])*(?:\x60|\z)";
const TRIPLE_QUOTES: &str = r#"(?s:""".*?(?:"""|\z)|'''.*?(?:'''|\z))"#;
const NUMBER: &str =
    r"\b(?:0[xX][a-fA-F0-9_]+|0[bB][01_]+|\d[\d_]*(?:\.[\d_]+)?(?:[eE][+-]?\d+)?)\b";

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Language {
    Rust,
    JavaScript,
    Python,
    C,
    Go,
    Java,
    CSharp,
    Swift,
    Kotlin,
    Ruby,
    Erb,
    Php,
    Shell,
    Config,
    Yaml,
    Dockerfile,
    Dotenv,
    Json,
    Markup,
    Css,
}

impl Language {
    pub const COUNT: usize = Self::Css as usize + 1;

    pub fn for_path(path: &Path) -> Option<Self> {
        let name = path.file_name()?.to_str()?;
        let lower = name.to_ascii_lowercase();
        let extension = path.extension().and_then(|ext| ext.to_str());
        if lower == "dockerfile"
            || lower.starts_with("dockerfile.")
            || lower.ends_with(".dockerfile")
        {
            return Some(Self::Dockerfile);
        }
        if lower == ".env" || lower.starts_with(".env.") || lower.ends_with(".env") {
            return Some(Self::Dotenv);
        }
        if let Some(extension) = extension {
            return Some(match extension.to_ascii_lowercase().as_str() {
                "rs" => Self::Rust,
                "js" | "jsx" | "mjs" | "cjs" | "ts" | "tsx" | "mts" | "cts" => Self::JavaScript,
                "py" | "pyi" | "pyw" => Self::Python,
                "c" | "cpp" | "cc" | "cxx" | "h" | "hpp" | "hh" | "hxx" => Self::C,
                "go" => Self::Go,
                "java" => Self::Java,
                "cs" => Self::CSharp,
                "swift" => Self::Swift,
                "kt" | "kts" => Self::Kotlin,
                "rb" | "rbw" | "rake" | "gemspec" | "ru" | "rbi" | "rbs" | "thor" | "podspec"
                | "builder" | "jbuilder" | "rabl" => Self::Ruby,
                "erb" | "rhtml" => Self::Erb,
                "php" | "phtml" => Self::Php,
                "sh" | "bash" | "zsh" => Self::Shell,
                "toml" => Self::Config,
                "yaml" | "yml" => Self::Yaml,
                "env" => Self::Dotenv,
                "json" | "jsonl" => Self::Json,
                "html" | "htm" | "xml" | "svg" => Self::Markup,
                "css" | "scss" => Self::Css,
                _ => return None,
            });
        }
        match name {
            "Gemfile" | "Rakefile" | "Guardfile" | "Capfile" | "Vagrantfile" | "Brewfile"
            | "Podfile" | "Thorfile" | "Berksfile" | "Appraisals" | "Steepfile" | "Fastfile"
            | "Appfile" | "Matchfile" | "Deliverfile" | "Scanfile" | "Snapfile" | ".irbrc"
            | ".pryrc" => Some(Self::Ruby),
            ".bashrc" | ".bash_profile" | ".zshrc" | ".zprofile" => Some(Self::Shell),
            _ => None,
        }
    }

    fn comments(self) -> &'static str {
        match self {
            Self::Python | Self::Ruby | Self::Shell | Self::Config | Self::Yaml | Self::Dotenv => {
                HASH
            }
            Self::Dockerfile => r"^[ \t]*#[^\r\n]*",
            Self::Php => r"#[^\r\n]*|//[^\r\n]*|(?s:/\*.*?(?:\*/|\z))",
            Self::Markup | Self::Erb => r"(?s:<!--.*?(?:-->|\z))",
            Self::Css => r"(?s:/\*.*?(?:\*/|\z))",
            Self::Json => r"\b\B",
            _ => SLASH,
        }
    }

    fn strings(self) -> String {
        match self {
            Self::JavaScript | Self::Go | Self::Shell | Self::Ruby => {
                format!("{BACKTICKS}|{QUOTED}")
            }
            Self::Python | Self::Java | Self::Kotlin | Self::Swift => {
                format!("{TRIPLE_QUOTES}|{QUOTED}")
            }
            _ => QUOTED.to_owned(),
        }
    }

    pub fn ignored(self) -> &'static Regex {
        static PATTERNS: [OnceLock<Regex>; Language::COUNT] =
            [const { OnceLock::new() }; Language::COUNT];
        PATTERNS[self as usize].get_or_init(|| {
            Regex::new(&format!("{}|{}", self.comments(), self.strings()))
                .expect("valid comment and string patterns")
        })
    }

    fn keywords(self) -> &'static str {
        match self {
            Self::Rust => "as|async|await|break|const|continue|crate|dyn|else|enum|extern|false|fn|for|if|impl|in|let|loop|match|mod|move|mut|pub|ref|return|self|Self|static|struct|super|trait|true|type|union|unsafe|use|where|while",
            Self::JavaScript => "as|async|await|break|case|catch|class|const|continue|default|delete|do|else|enum|export|extends|false|finally|for|from|function|if|implements|import|in|instanceof|interface|let|new|null|of|private|protected|public|return|static|super|switch|this|throw|true|try|type|typeof|undefined|var|void|while|yield",
            Self::Python => "and|as|assert|async|await|break|case|class|continue|def|del|elif|else|except|False|finally|for|from|global|if|import|in|is|lambda|match|None|nonlocal|not|or|pass|raise|return|True|try|while|with|yield",
            Self::C => "auto|bool|break|case|char|class|const|consteval|constexpr|continue|default|delete|do|double|else|enum|false|float|for|if|inline|int|long|namespace|new|nullptr|private|protected|public|return|short|signed|sizeof|static|struct|switch|template|throw|true|try|typedef|typename|union|unsigned|using|virtual|void|while",
            Self::Go => "break|case|chan|const|continue|default|defer|else|fallthrough|false|for|func|go|goto|if|import|interface|map|nil|package|range|return|select|struct|switch|true|type|var",
            Self::Java => "abstract|boolean|break|byte|case|catch|char|class|continue|default|do|double|else|enum|extends|false|final|finally|float|for|if|implements|import|instanceof|int|interface|long|new|null|package|private|protected|public|record|return|short|static|super|switch|this|throw|throws|true|try|var|void|while",
            Self::CSharp => "abstract|as|async|await|bool|break|case|catch|class|const|continue|default|delegate|do|else|enum|false|float|for|foreach|if|in|int|interface|internal|namespace|new|null|out|override|private|protected|public|record|ref|required|return|sealed|static|string|struct|switch|this|throw|true|try|using|var|virtual|void|while|yield",
            Self::Swift => "actor|as|async|await|break|case|catch|class|continue|default|defer|do|else|enum|extension|false|for|func|guard|if|import|in|init|let|nil|private|protocol|public|return|self|static|struct|switch|throw|throws|true|try|typealias|var|where|while",
            Self::Kotlin => "abstract|as|break|by|catch|class|companion|continue|data|do|else|enum|false|finally|for|fun|if|import|in|interface|is|null|object|open|override|package|private|public|return|sealed|super|suspend|this|throw|true|try|typealias|val|var|when|while",
            Self::Ruby => "alias|and|begin|break|case|class|def|defined|do|else|elsif|end|ensure|false|for|if|in|module|next|nil|not|or|redo|rescue|retry|return|self|super|then|true|undef|unless|until|when|while|yield|BEGIN|END",
            Self::Php => "abstract|as|break|case|catch|class|const|continue|default|echo|else|elseif|enum|extends|false|final|finally|fn|for|foreach|function|if|implements|interface|match|namespace|new|null|private|protected|public|readonly|return|static|switch|throw|trait|true|try|use|while|yield",
            Self::Shell => "case|do|done|elif|else|esac|export|false|fi|for|function|if|in|local|then|true|until|while",
            Self::Config => "false|null|true",
            Self::Yaml => "(?i:false|null|true)",
            Self::Dockerfile => "ADD|ARG|CMD|COPY|ENTRYPOINT|ENV|EXPOSE|FROM|HEALTHCHECK|LABEL|MAINTAINER|ONBUILD|RUN|SHELL|STOPSIGNAL|USER|VOLUME|WORKDIR",
            Self::Dotenv => "export",
            Self::Json => "false|null|true",
            Self::Markup | Self::Erb => r"</?[\w:-]+|/>|>",
            Self::Css => r"@[\w-]+|#[a-fA-F0-9]+\b|[\w-]+\s*:",
        }
    }
}

fn rules(language: Language) -> &'static Regex {
    static PATTERNS: [OnceLock<Regex>; Language::COUNT] =
        [const { OnceLock::new() }; Language::COUNT];

    PATTERNS[language as usize].get_or_init(|| {
        let comment = language.comments();
        let strings = language.strings();
        let keywords = language.keywords();
        let number = format!("(?P<number>{NUMBER})");
        let pattern = match language {
            Language::Dockerfile => format!(
                r"(?P<comment>{comment})|^[ \t]*(?P<keyword>(?i:{keywords}))\b|(?P<string>{strings})|(?P<variable>\$(?:\{{[^}}\r\n]+\}}|[A-Za-z_]\w*))|(?P<property>--[a-zA-Z][\w-]*)|{number}"
            ),
            Language::Dotenv => format!(
                r#"^[ \t]*(?:(?P<keyword>export)[ \t]+)?(?P<property>[A-Za-z_][\w.-]*)[ \t]*=[ \t]*(?P<string>{QUOTED}|[^ \t#'"\r\n][^ \t\r\n]*(?:[ \t]+[^# \t\r\n][^ \t\r\n]*)*)?|(?P<comment>{comment})"#
            ),
            Language::Yaml => {
                let key = format!(r"(?:^|[{{,])[ \t]*(?:-[ \t]+)?(?P<property>{QUOTED}|[\w.-]+(?:[ \t]+[\w.-]+)*):");
                format!(
                    r"{key}|(?:^|[ \t])(?P<comment>{comment})|(?P<string>{strings})|(?P<variable>[&*!][\w:.-]+)|(?P<keyword>^[ \t]*(?:---|\.\.\.)(?:[ \t]|$)|[|>][1-9+-]{{0,2}}$)|(?P<literal>\b(?:{keywords})\b|~)|{number}"
                )
            }
            _ => {
                let keyword = if matches!(language, Language::Markup | Language::Css) {
                    keywords.to_owned()
                } else {
                    format!(r"\b(?:{keywords})\b")
                };
                let ruby = if language == Language::Ruby {
                    r"(?P<variable>@@?[\p{L}_]\w*|\$[\p{L}_]\w*)|::|(?P<symbol>:[\p{L}_]\w*[!?]?)|"
                } else {
                    ""
                };
                format!(
                    r"(?P<comment>{comment})|(?P<string>{strings})|{ruby}(?P<keyword>{keyword})|{number}|(?P<identifier>\b[\p{{L}}_]\w*)"
                )
            }
        };
        Regex::new(&pattern).expect("valid built-in syntax")
    })
}

pub fn is_markdown(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| {
            ["md", "markdown", "mdown", "mkd"]
                .iter()
                .any(|suffix| ext.eq_ignore_ascii_case(suffix))
        })
}

pub fn language_name(path: &Path) -> &'static str {
    let extension = path
        .extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or_default();
    match Language::for_path(path) {
        Some(Language::Rust) => "Rust",
        Some(Language::JavaScript)
            if extension.starts_with("ts") || matches!(extension, "mts" | "cts") =>
        {
            "TypeScript"
        }
        Some(Language::JavaScript) => "JavaScript",
        Some(Language::Python) => "Python",
        Some(Language::C) => "C / C++",
        Some(Language::Go) => "Go",
        Some(Language::Java) => "Java",
        Some(Language::CSharp) => "C#",
        Some(Language::Swift) => "Swift",
        Some(Language::Kotlin) => "Kotlin",
        Some(Language::Ruby) => "Ruby",
        Some(Language::Erb) => "ERB",
        Some(Language::Php) => "PHP",
        Some(Language::Shell) => "Shell",
        Some(Language::Config) => "TOML",
        Some(Language::Yaml) => "YAML",
        Some(Language::Dockerfile) => "Dockerfile",
        Some(Language::Dotenv) => "Dotenv",
        Some(Language::Json) => "JSON",
        Some(Language::Markup) if matches!(extension, "html" | "htm") => "HTML",
        Some(Language::Markup) => "XML",
        Some(Language::Css) => "CSS",
        None if is_markdown(path) => "Markdown",
        None => "Plain Text",
    }
}

/// Color only the line being shaped.
pub fn spans(line: &str, language: Language, theme: Theme) -> Vec<(&str, Option<Color>)> {
    let mut spans = Vec::new();
    if language == Language::Erb {
        static TAGS: OnceLock<Regex> = OnceLock::new();
        let tags = TAGS.get_or_init(|| {
            Regex::new(r"<%%|(<%[-=#]?)(.*?)(-?%>|$)").expect("valid ERB tag pattern")
        });
        let mut end = 0;
        for tag in tags.captures_iter(line) {
            let Some(open) = tag.get(1) else {
                continue;
            };
            let close = tag.get(3).unwrap();
            code_spans(
                &line[end..open.start()],
                Language::Markup,
                theme,
                &mut spans,
            );
            end = close.end();
            if open.as_str() == "<%#" {
                spans.push((
                    &line[open.start()..end],
                    Some(token_color("comment", theme)),
                ));
            } else {
                spans.push((open.as_str(), Some(token_color("keyword", theme))));
                code_spans(
                    tag.get(2).unwrap().as_str(),
                    Language::Ruby,
                    theme,
                    &mut spans,
                );
                if !close.is_empty() {
                    spans.push((close.as_str(), Some(token_color("keyword", theme))));
                }
            }
        }
        code_spans(&line[end..], Language::Markup, theme, &mut spans);
    } else {
        code_spans(line, language, theme, &mut spans);
    }
    spans
}

fn code_spans<'a>(
    line: &'a str,
    language: Language,
    theme: Theme,
    spans: &mut Vec<(&'a str, Option<Color>)>,
) {
    let syntax = rules(language);
    let mut end = 0;
    for captures in syntax.captures_iter(line) {
        for (kind, token) in syntax.capture_names().zip(captures.iter()).skip(1) {
            let (Some(kind), Some(token)) = (kind, token) else {
                continue;
            };
            let word = token.as_str();
            let kind = match kind {
                "property"
                    if language == Language::Yaml
                        && !word.starts_with(['"', '\''])
                        && !line[token.end() + 1..].starts_with([' ', '\t'])
                        && token.end() + 1 != line.len() =>
                {
                    continue;
                }
                "identifier"
                    if language == Language::Ruby && word.starts_with(char::is_uppercase) =>
                {
                    "literal"
                }
                "identifier" if line[token.end()..].trim_start().starts_with('(') => "function",
                "identifier"
                    if word.len() > 1
                        && word
                            .bytes()
                            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == b'_') =>
                {
                    "literal"
                }
                "identifier" => continue,
                "keyword"
                    if matches!(
                        word,
                        "true"
                            | "false"
                            | "True"
                            | "False"
                            | "null"
                            | "nullptr"
                            | "nil"
                            | "None"
                            | "undefined"
                    ) =>
                {
                    "literal"
                }
                _ => kind,
            };
            if end < token.start() {
                spans.push((&line[end..token.start()], None));
            }
            end = token.end();
            spans.push((word, Some(token_color(kind, theme))));
        }
    }
    if end < line.len() {
        spans.push((&line[end..], None));
    }
}

fn token_color(kind: &str, theme: Theme) -> Color {
    let (dark, light) = match kind {
        "comment" => (Color::rgb(154, 161, 173), Color::rgb(87, 104, 127)),
        "string" => (Color::rgb(166, 218, 149), Color::rgb(21, 108, 76)),
        "function" | "property" => (Color::rgb(138, 180, 255), Color::rgb(40, 84, 173)),
        "keyword" => (Color::rgb(198, 160, 246), Color::rgb(62, 68, 181)),
        _ => (Color::rgb(245, 169, 127), Color::rgb(138, 71, 15)),
    };
    if theme == Theme::Dark {
        dark
    } else {
        light
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_code_without_coloring_inside_strings_or_identifiers() {
        let rust = Language::for_path(Path::new("main.rs")).unwrap();
        let line = r#"let letter = "true // hello"; // 42"#;
        let tokens: Vec<_> = spans(line, rust, Theme::Dark)
            .into_iter()
            .filter_map(|(text, color)| color.map(|_| text))
            .collect();
        assert_eq!(tokens, ["let", r#""true // hello""#, "// 42"]);
        let source = "let café = 42; café";
        assert_eq!(
            spans(source, rust, Theme::Dark)
                .into_iter()
                .map(|(text, _)| text)
                .collect::<String>(),
            source
        );
        assert!(Language::for_path(Path::new("notes.txt")).is_none());
    }

    #[test]
    fn typescript_calls_constants_and_literals_have_distinct_colors() {
        let rules = Language::for_path(Path::new("main.ts")).unwrap();
        let line = r#"const app = new Editor("open()", true, MAX_SIZE); app.open();"#;
        let colored: Vec<_> = spans(line, rules, Theme::Dark)
            .into_iter()
            .filter_map(|(word, color)| color.map(|c| (word, c)))
            .collect();
        let keyword = Color::rgb(198, 160, 246);
        let call = Color::rgb(138, 180, 255);
        let constant = Color::rgb(245, 169, 127);
        assert_eq!(
            colored,
            [
                ("const", keyword),
                ("new", keyword),
                ("Editor", call),
                (r#""open()""#, Color::rgb(166, 218, 149)),
                ("true", constant),
                ("MAX_SIZE", constant),
                ("open", call)
            ]
        );
    }

    #[test]
    fn highlights_keywords_for_each_language() {
        for (file, keyword) in [
            ("a.rs", "trait"),
            ("a.ts", "interface"),
            ("a.py", "def"),
            ("a.cpp", "constexpr"),
            ("a.go", "defer"),
            ("a.java", "throws"),
            ("a.cs", "foreach"),
            ("a.swift", "guard"),
            ("a.kt", "fun"),
            ("Gemfile", "yield"),
            ("a.php", "trait"),
            (".zshrc", "fi"),
            ("a.toml", "true"),
            ("a.json", "null"),
            ("a.html", "<div"),
            ("a.css", "color:"),
        ] {
            let rules = Language::for_path(Path::new(file)).unwrap();
            assert_eq!(
                spans(keyword, rules, Theme::Dark),
                vec![(
                    keyword,
                    Some(if matches!(keyword, "true" | "null") {
                        Color::rgb(245, 169, 127)
                    } else {
                        Color::rgb(198, 160, 246)
                    })
                )],
                "{file}"
            );
        }
    }

    #[test]
    fn recognizes_project_files_by_name_and_extension() {
        for (files, language) in [
            (
                &["Dockerfile", "Dockerfile.dev", "prod.Dockerfile"][..],
                Language::Dockerfile,
            ),
            (
                &[".env", ".env.test.local", "prod.env"][..],
                Language::Dotenv,
            ),
            (&["docker-compose.yml", "ci.YAML"][..], Language::Yaml),
            (
                &[
                    "Gemfile",
                    "Rakefile",
                    "config.ru",
                    "task.rake",
                    "project.gemspec",
                    "Fastfile",
                    ".irbrc",
                ][..],
                Language::Ruby,
            ),
            (&["index.html.erb", "legacy.rhtml"][..], Language::Erb),
        ] {
            for file in files {
                assert!(
                    Language::for_path(Path::new(file)) == Some(language),
                    "{file}"
                );
            }
        }
        assert!(is_markdown(Path::new("README.MARKDOWN")));
        assert!(!is_markdown(Path::new("README.md.bak")));
    }

    #[test]
    fn highlights_project_file_tokens_and_preserves_source_bytes() {
        for (language, line, expected) in [
            (
                Language::Dockerfile,
                "  copy --from=${stage} x y",
                &["copy", "--from", "${stage}"][..],
            ),
            (
                Language::Dotenv,
                r#"export SECRET="café # value" # comment"#,
                &["export", "SECRET", r#""café # value""#, "# comment"][..],
            ),
            (
                Language::Dotenv,
                "URL=https://example.test/#fragment # comment",
                &["URL", "https://example.test/#fragment", "# comment"][..],
            ),
            (
                Language::Yaml,
                "  - café: &default true # note",
                &["café", "&default", "true", "# note"][..],
            ),
            (Language::Yaml, "  name: # note", &["name", "# note"][..]),
            (
                Language::Ruby,
                "class Rails::App; @name = :ready; end",
                &["class", "Rails", "App", "@name", ":ready", "end"][..],
            ),
            (
                Language::Erb,
                "<p><%= @name || :guest %></p>",
                &["<p", ">", "<%=", "@name", ":guest", "%>", "</p", ">"][..],
            ),
        ] {
            let spans = spans(line, language, Theme::Dark);
            let colored: Vec<_> = spans
                .iter()
                .filter_map(|(word, color)| color.map(|_| *word))
                .collect();
            assert_eq!(colored, expected, "{line}");
            assert_eq!(
                spans.into_iter().map(|(text, _)| text).collect::<String>(),
                line
            );
        }
    }
}
