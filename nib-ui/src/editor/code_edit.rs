use super::*;

pub(super) struct Indentation {
    pub unit: String,
    pub width: usize,
    pub tab_width: usize,
}

impl Default for Indentation {
    fn default() -> Self {
        Self {
            unit: "\t".into(),
            width: 4,
            tab_width: 8,
        }
    }
}

// Read the indentation properties from matching EditorConfig sections, applying
// the closest file and the last matching section at each level.
pub(super) fn indentation(path: &Path) -> Indentation {
    let mut configs = Vec::new();
    for directory in path.parent().into_iter().flat_map(Path::ancestors) {
        let config = directory.join(".editorconfig");
        if fs::metadata(&config).map_or(true, |meta| meta.len() > 64 * 1024) {
            continue;
        }
        let Ok(text) = fs::read_to_string(config) else {
            continue;
        };
        let root = text
            .lines()
            .take_while(|line| !line.trim_start().starts_with('['))
            .any(|line| {
                property(line).is_some_and(|(key, value)| key == "root" && value == "true")
            });
        configs.push((directory, text));
        if root {
            break;
        }
    }
    let mut style = None;
    let mut size = None;
    let mut tab_width = None;
    for (directory, config) in configs.into_iter().rev() {
        let relative = path.strip_prefix(directory).unwrap_or(path);
        let relative = relative.to_string_lossy().replace('\\', "/");
        let mut matches = false;
        for line in config.lines().map(str::trim) {
            if let Some(section) = line.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
                let path = if section.contains('/') {
                    relative.as_str()
                } else {
                    relative.rsplit('/').next().unwrap_or(&relative)
                };
                matches = section_matches(section.trim_start_matches('/'), path);
            } else if matches {
                match property(line) {
                    Some(("indent_style", value)) => {
                        style = match value {
                            "space" => Some(true),
                            "tab" => Some(false),
                            "unset" => None,
                            _ => style,
                        }
                    }
                    Some(("indent_size", "tab" | "unset")) => size = None,
                    Some(("indent_size", value)) => size = width(value).or(size),
                    Some(("tab_width", "unset")) => tab_width = None,
                    Some(("tab_width", value)) => tab_width = width(value).or(tab_width),
                    _ => {}
                }
            }
        }
    }
    let width = size.or(tab_width).unwrap_or(4);
    let unit = if style == Some(true) {
        " ".repeat(width)
    } else {
        "\t".into()
    };
    Indentation {
        unit,
        width,
        tab_width: tab_width.or(size).unwrap_or(8),
    }
}

fn width(value: &str) -> Option<usize> {
    value.parse().ok().filter(|width| (1..=32).contains(width))
}

fn property(line: &str) -> Option<(&str, &str)> {
    let (key, value) = line.split_once('=')?;
    Some((key.trim(), value.trim()))
}

fn section_matches(section: &str, path: &str) -> bool {
    let mut pattern = String::from("^");
    let mut chars = section.chars().peekable();
    if section.starts_with("**/") {
        pattern.push_str("(?:.*/)?");
        chars.next();
        chars.next();
        chars.next();
    }
    while let Some(c) = chars.next() {
        match c {
            '*' if chars.next_if_eq(&'*').is_some() => pattern.push_str(".*"),
            '*' => pattern.push_str("[^/]*"),
            '?' => pattern.push_str("[^/]"),
            '{' => pattern.push_str("(?:"),
            '}' => pattern.push(')'),
            ',' if section.contains('{') => pattern.push('|'),
            c => pattern.push_str(&regex::escape(&c.to_string())),
        }
    }
    pattern.push('$');
    regex::Regex::new(&pattern).is_ok_and(|pattern| pattern.is_match(path))
}

fn close_for(open: char) -> Option<char> {
    Some(match open {
        '(' => ')',
        '[' => ']',
        '{' => '}',
        _ => return None,
    })
}

#[derive(Debug, PartialEq, Eq)]
struct BracketMatch {
    open: usize,
    close: usize,
    selected: usize,
}

impl BracketMatch {
    fn partner(&self) -> usize {
        if self.selected == self.open {
            self.close
        } else {
            self.open
        }
    }
}

fn matching_brackets(
    buffer: &Buffer,
    head: usize,
    language: Option<syntax::Language>,
) -> Option<BracketMatch> {
    let start = buffer.snap_down_char(head.saturating_sub(8192));
    let end = buffer.snap_down_char((head + 8192).min(buffer.len_bytes()));
    let text = buffer.slice(start, end);
    let ignored = language
        .map(|language| {
            language
                .ignored()
                .find_iter(&text)
                .map(|m| m.range())
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let bracket = text
        .get(head - start..)
        .and_then(|tail| tail.chars().next())
        .filter(|c| "()[]{}".contains(*c))
        .map(|_| head)
        .or_else(|| {
            head.checked_sub(1).filter(|offset| {
                offset
                    .checked_sub(start)
                    .and_then(|index| text.as_bytes().get(index))
                    .is_some_and(|byte| b"()[]{}".contains(byte))
            })
        })?;
    let mut stack = Vec::new();
    let mut ignored = ignored.iter().peekable();
    for (offset, ch) in text.char_indices() {
        while ignored.peek().is_some_and(|range| range.end <= offset) {
            ignored.next();
        }
        if ignored.peek().is_some_and(|range| range.contains(&offset)) {
            continue;
        }
        let offset = offset + start;
        if let Some(close) = close_for(ch) {
            stack.push((offset, close));
        } else if ")]}".contains(ch) {
            if let Some((open, expected)) = stack.pop() {
                if expected == ch && (open == bracket || offset == bracket) {
                    return Some(BracketMatch {
                        open,
                        close: offset,
                        selected: bracket,
                    });
                }
                if expected != ch {
                    stack.clear();
                }
            }
        }
    }
    None
}

#[derive(Default)]
pub(super) struct BracketHighlight {
    key: Option<(u64, u64, u64, usize, Option<syntax::Language>)>,
    pair: Option<(usize, usize)>,
}

impl Editor {
    pub(super) fn bracket_highlight(&mut self) -> Option<(usize, usize)> {
        let doc = &self.tabs.active;
        let key = (
            doc.id,
            doc.generation,
            doc.buffer.version(),
            self.primary_head(),
            self.syntax,
        );
        if self.brackets.key != Some(key) {
            self.brackets.key = Some(key);
            self.brackets.pair = self
                .syntax
                .and_then(|_| matching_brackets(&doc.buffer, key.3, self.syntax))
                .map(|pair| (pair.open, pair.close));
        }
        self.brackets.pair
    }

    pub(super) fn reload_indentation(&mut self) {
        self.tabs.active.indent = self
            .tabs
            .active
            .path
            .as_deref()
            .map(indentation)
            .unwrap_or_default();
    }

    pub(super) fn toggle_comment(&mut self) {
        use syntax::Language::*;
        let prefix = match self.syntax {
            Some(Python | Ruby | Shell | Yaml | Dockerfile | Dotenv | Config) => "#",
            Some(Rust | JavaScript | C | Go | Java | CSharp | Swift | Kotlin | Php) => "//",
            _ => {
                self.tabs.active.status_error =
                    Some("Line comments are unavailable for this file type.".into());
                return;
            }
        };
        if !self.tabs.active.read_only && self.tabs.active.buffer.toggle_line_comments(prefix) {
            self.post_edit();
        }
    }

    pub(super) fn type_code(&mut self, text: &str) {
        let buffer = &mut self.tabs.active.buffer;
        let ch = text.chars().next();
        if let Some(ch) = ch.filter(|ch| self.syntax.is_some() && ch.len_utf8() == text.len()) {
            if let Some(close) = close_for(ch) {
                if buffer.selections().iter().all(|selection| {
                    if !selection.is_caret() {
                        return true;
                    }
                    let head = selection.head;
                    let line = buffer.line_of_offset(head);
                    let (start, end) = buffer.line_content_range(line).unwrap();
                    let in_token = end - start <= MAX_SYNTAX_LINE
                        && self
                            .syntax
                            .unwrap()
                            .ignored()
                            .find_iter(&buffer.slice(start, end))
                            .any(|m| m.start() < head - start && head - start < m.end());
                    !in_token
                        && head <= end
                        && buffer
                            .rope()
                            .byte_slice(head..)
                            .chars()
                            .next()
                            .is_none_or(|next| next.is_whitespace() || ")]},;".contains(next))
                }) {
                    buffer.surround_selections(ch, close);
                    self.post_edit();
                    return;
                }
            }
            if buffer.selections().len() == 1 && ")]}".contains(ch) {
                let head = buffer.selections()[0].head;
                if buffer.selections()[0].is_caret()
                    && buffer.rope().byte_slice(head..).chars().next() == Some(ch)
                    && matching_brackets(buffer, head, self.syntax)
                        .is_some_and(|pair| pair.close == head && pair.selected == head)
                {
                    buffer.set_selection(head + 1, head + 1);
                    self.after_cursor_move();
                    return;
                }
            }
        }
        buffer.insert_str(text);
        self.post_edit();
    }

    pub(super) fn jump_to_bracket(&mut self) {
        let head = self.primary_head();
        if let Some(pair) = matching_brackets(&self.tabs.active.buffer, head, self.syntax) {
            let target = pair.partner();
            self.tabs.active.buffer.set_selection(target, target);
            self.after_cursor_move();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn project_indentation_applies_matching_nested_sections() {
        let root = tempfile::tempdir().unwrap();
        let src = root.path().join("src");
        fs::create_dir(&src).unwrap();
        fs::write(
            root.path().join(".editorconfig"),
            "root = true\n[*.{rs,go}]\nindent_style = space\nindent_size = 4\n",
        )
        .unwrap();
        fs::write(
            src.join(".editorconfig"),
            "[*.rs]\nindent_size = 2\ntab_width = 8\n",
        )
        .unwrap();
        let settings = indentation(&src.join("lib.rs"));
        assert_eq!(
            (settings.unit.as_str(), settings.width, settings.tab_width),
            ("  ", 2, 8)
        );
        assert_eq!(indentation(&src.join("main.go")).width, 4);
        assert_eq!(indentation(&src.join("notes.txt")).unit, "\t");
    }

    #[test]
    fn bracket_matching_skips_comments_and_handles_nested_pairs() {
        let text = "é([\")\"] /* ) */)";
        let buffer = Buffer::from_text(text);
        assert_eq!(
            matching_brackets(&buffer, 2, Some(syntax::Language::Rust)),
            Some(BracketMatch {
                open: 2,
                close: text.len() - 1,
                selected: 2
            })
        );
        assert_eq!(
            matching_brackets(&buffer, 3, Some(syntax::Language::Rust)),
            Some(BracketMatch {
                open: 3,
                close: 7,
                selected: 3
            })
        );
    }

    #[test]
    fn bracket_jump_moves_from_either_side_of_an_empty_pair() {
        let buffer = Buffer::from_text("()");
        for (caret, target) in [(0, 1), (1, 0), (2, 0)] {
            let pair = matching_brackets(&buffer, caret, Some(syntax::Language::Rust)).unwrap();
            assert_eq!(pair.partner(), target);
        }
    }
}
