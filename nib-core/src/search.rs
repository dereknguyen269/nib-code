//! Find/replace matching: literal (case-sensitive fast path, ASCII
//! case-insensitive fast path) or regex, with optional whole-word filtering.
//!
//! All matching is **per line** in v1: a pattern containing `\n` will never
//! match across lines (documented limitation). Offsets are absolute byte
//! offsets into the buffer, always on char boundaries.
//!
//! Case, whole-word and regex are the three toggles a find bar exposes;
//! `Matcher::new` compiles them once, then `find_in` scans line slices.

use regex::{Regex, RegexBuilder};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SearchOptions {
    pub case_sensitive: bool,
    pub whole_word: bool,
    pub regex: bool,
}

impl Default for SearchOptions {
    fn default() -> Self {
        Self {
            case_sensitive: true,
            whole_word: false,
            regex: false,
        }
    }
}

/// One match: `[start, end)` byte offsets into the buffer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Match {
    pub start: usize,
    pub end: usize,
}

impl Match {
    pub fn len(&self) -> usize {
        self.end - self.start
    }
    pub fn is_empty(&self) -> bool {
        self.start == self.end
    }
}

pub fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

#[derive(Clone)]
enum Engine {
    Literal(String),
    /// Needle lowercased; lines are ASCII-lowercased before searching.
    LiteralAsciiInsensitive(String),
    Pattern(Regex),
}

#[derive(Clone)]
pub struct Matcher {
    engine: Engine,
    whole_word: bool,
}

impl Matcher {
    pub fn new(query: &str, opts: SearchOptions) -> Result<Self, String> {
        if query.is_empty() {
            return Err("empty search".to_string());
        }
        let engine = if opts.regex {
            Engine::Pattern(
                RegexBuilder::new(query)
                    .case_insensitive(!opts.case_sensitive)
                    .build()
                    .map_err(|e| e.to_string())?,
            )
        } else if opts.case_sensitive {
            Engine::Literal(query.to_string())
        } else if query.is_ascii() {
            Engine::LiteralAsciiInsensitive(query.to_ascii_lowercase())
        } else {
            // Non-ASCII case folding goes through regex.
            Engine::Pattern(
                RegexBuilder::new(&regex::escape(query))
                    .case_insensitive(true)
                    .build()
                    .map_err(|e| e.to_string())?,
            )
        };
        Ok(Self {
            engine,
            whole_word: opts.whole_word,
        })
    }

    fn boundary_ok(text: &str, start: usize, end: usize) -> bool {
        let before = text[..start].chars().next_back();
        let after = text[end..].chars().next();
        !before.is_some_and(is_word_char) && !after.is_some_and(is_word_char)
    }

    /// Call `f` with every non-overlapping match in `text`, offsetting by
    /// `base` (the absolute byte offset of `text` in the buffer). Allocation
    /// free so whole-document scans can count without collecting.
    pub fn for_each_in(&self, text: &str, base: usize, f: &mut impl FnMut(Match)) {
        self.for_each_in_while(text, base, |m| {
            f(m);
            true
        });
    }

    /// Like for_each_in, but a visitor can stop a cancelled background scan.
    pub fn for_each_in_while(&self, text: &str, base: usize, mut f: impl FnMut(Match) -> bool) {
        let mut push = |start: usize, end: usize| {
            if start >= end || (self.whole_word && !Self::boundary_ok(text, start, end)) {
                return true;
            }
            f(Match {
                start: base + start,
                end: base + end,
            })
        };
        match &self.engine {
            Engine::Literal(needle) => {
                let mut pos = 0;
                while let Some(i) = text[pos..].find(needle.as_str()) {
                    let s = pos + i;
                    let e = s + needle.len();
                    if !push(s, e) {
                        break;
                    }
                    pos = e;
                }
            }
            Engine::LiteralAsciiInsensitive(needle) => {
                let lowered = text.to_ascii_lowercase();
                let mut pos = 0;
                while let Some(i) = lowered[pos..].find(needle.as_str()) {
                    let s = pos + i;
                    let e = s + needle.len();
                    if !push(s, e) {
                        break;
                    }
                    pos = e;
                }
            }
            Engine::Pattern(re) => {
                for m in re.find_iter(text) {
                    if !push(m.start(), m.end()) {
                        break;
                    }
                }
            }
        }
    }

    /// Append every non-overlapping match in `text` to `out`.
    pub fn find_in(&self, text: &str, base: usize, out: &mut Vec<Match>) {
        self.for_each_in(text, base, &mut |m| out.push(m));
    }

    /// Expand `$0`/`$1`… capture references for regex searches; literal
    /// searches return the replacement verbatim.
    pub fn expand_replacement(&self, matched: &str, replacement: &str) -> String {
        match &self.engine {
            Engine::Pattern(re) => re.replace(matched, replacement).into_owned(),
            _ => replacement.to_string(),
        }
    }
}

/// Preserve the matched text's case shape in a literal replacement:
/// ALL-CAPS → upper, Capitalized → capitalized, lower → lower, mixed → as-is.
pub fn preserve_case(replacement: &str, matched: &str) -> String {
    let alpha: Vec<char> = matched.chars().filter(|c| c.is_alphabetic()).collect();
    if alpha.is_empty() {
        return replacement.to_string();
    }
    let all_upper = alpha.iter().all(|c| c.is_uppercase());
    let all_lower = alpha.iter().all(|c| c.is_lowercase());
    let first_upper = alpha[0].is_uppercase();
    let rest_lower = alpha[1..].iter().all(|c| c.is_lowercase());
    if all_upper {
        return replacement.to_uppercase();
    }
    if all_lower {
        return replacement.to_lowercase();
    }
    if first_upper && rest_lower {
        let mut out = String::with_capacity(replacement.len());
        let mut done = false;
        for c in replacement.chars() {
            if !done && c.is_alphabetic() {
                out.extend(c.to_uppercase());
                done = true;
            } else {
                out.push(c);
            }
        }
        return out;
    }
    replacement.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn opts(case_sensitive: bool, whole_word: bool, regex: bool) -> SearchOptions {
        SearchOptions {
            case_sensitive,
            whole_word,
            regex,
        }
    }

    fn find(query: &str, o: SearchOptions, text: &str) -> Vec<(usize, usize)> {
        let m = Matcher::new(query, o).unwrap();
        let mut out = Vec::new();
        m.find_in(text, 0, &mut out);
        out.into_iter().map(|m| (m.start, m.end)).collect()
    }

    #[test]
    fn literal_case_sensitive_and_insensitive() {
        assert_eq!(
            find("foo", opts(true, false, false), "foo Foo FOO foo"),
            vec![(0, 3), (12, 15)]
        );
        assert_eq!(
            find("foo", opts(false, false, false), "foo Foo FOO foo"),
            vec![(0, 3), (4, 7), (8, 11), (12, 15)]
        );
        // Non-ASCII case-insensitive goes through regex.
        assert_eq!(
            find("đường", opts(false, false, false), "Đường và ĐƯỜNG đường"),
            vec![(0, 9), (14, 23), (24, 33)]
        );
        // Non-overlapping semantics.
        assert_eq!(
            find("aa", opts(true, false, false), "aaaa"),
            vec![(0, 2), (2, 4)]
        );
    }

    #[test]
    fn whole_word_filtering() {
        let o = opts(true, true, false);
        assert_eq!(
            find("foo", o, "foo foo_1 xfoo foo!"),
            vec![(0, 3), (15, 18)]
        );
        // Word chars include digits and underscore.
        assert_eq!(find("foo", o, "foo1"), vec![]);
        assert_eq!(
            find("foo", opts(false, true, false), "FOO foo"),
            vec![(0, 3), (4, 7)]
        );
    }

    #[test]
    fn regex_search_and_bad_pattern() {
        assert_eq!(
            find(r"\d+", opts(true, false, true), "a1 bb22 c333"),
            vec![(1, 2), (5, 7), (9, 12)]
        );
        assert_eq!(
            find(r"(?i)foo", opts(true, true, true), "FOO xfoo"),
            vec![(0, 3)]
        );
        // Invalid pattern surfaces an error instead of panicking.
        assert!(Matcher::new("(", opts(true, false, true)).is_err());
        // Empty query is rejected.
        assert!(Matcher::new("", SearchOptions::default()).is_err());
        // Zero-width regex matches are skipped.
        assert_eq!(find(r"x*", opts(true, false, true), "abc"), vec![]);
    }

    #[test]
    fn replacement_expansion_and_preserve_case() {
        let lit = Matcher::new("foo", opts(true, false, false)).unwrap();
        assert_eq!(lit.expand_replacement("foo", "bar"), "bar");

        let re = Matcher::new(r"(\w+)@(\w+)", opts(true, false, true)).unwrap();
        assert_eq!(re.expand_replacement("user@host", "$2/$1"), "host/user");

        assert_eq!(preserve_case("bar", "FOO"), "BAR");
        assert_eq!(preserve_case("BAR", "foo"), "bar");
        assert_eq!(preserve_case("bar", "Foo"), "Bar");
        assert_eq!(preserve_case("bAr", "fOo"), "bAr");
        assert_eq!(preserve_case("x1", "123"), "x1");
    }
}
