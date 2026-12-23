//! A little colour for code: keywords, strings and numbers, comments.
//!
//! Three word lists instead of a grammar for each language, which would take more memory than the rest of the program.
//! Every line is read on its own, so a mistake ends with the line it is in.

use std::path::Path;

use crate::line::{Ink, Line, Style};

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Language {
    comment: &'static str,
    quotes: &'static str,
    keywords: &'static [&'static str],
    /// The first word of a command is one to notice.
    commands: bool,
}

const PLAIN: Language = Language { comment: "", quotes: "", keywords: &[], commands: false };
const SHELL: Language = Language {
    comment: "#",
    quotes: "\"'`",
    keywords: &[
        "if", "then", "else", "elif", "fi", "for", "in", "do", "done", "while", "until", "case", "esac", "function",
        "return", "export", "local", "exit",
    ],
    commands: true,
};
const PYTHON: Language = Language {
    comment: "#",
    quotes: "\"'`",
    keywords: &[
        "and", "as", "assert", "async", "await", "begin", "break", "class", "continue", "def", "del", "elif", "else",
        "elsif", "end", "except", "False", "finally", "for", "from", "global", "if", "import", "in", "is", "lambda",
        "module", "nil", "None", "nonlocal", "not", "or", "pass", "raise", "require", "rescue", "return", "self",
        "True", "try", "unless", "while", "with", "yield",
    ],
    commands: false,
};
const C_LIKE: Language = Language {
    comment: "//",
    quotes: "\"'`",
    keywords: &[
        "as",
        "async",
        "await",
        "boolean",
        "break",
        "case",
        "catch",
        "char",
        "class",
        "const",
        "continue",
        "default",
        "defer",
        "do",
        "else",
        "enum",
        "export",
        "extends",
        "extern",
        "false",
        "final",
        "finally",
        "fn",
        "for",
        "func",
        "function",
        "go",
        "guard",
        "if",
        "impl",
        "implements",
        "import",
        "in",
        "int",
        "interface",
        "let",
        "loop",
        "match",
        "mod",
        "move",
        "mut",
        "new",
        "nil",
        "null",
        "override",
        "package",
        "private",
        "protected",
        "public",
        "pub",
        "range",
        "ref",
        "return",
        "self",
        "Self",
        "static",
        "struct",
        "super",
        "switch",
        "this",
        "throw",
        "trait",
        "true",
        "try",
        "type",
        "typeof",
        "undefined",
        "unsafe",
        "use",
        "val",
        "var",
        "void",
        "where",
        "while",
        "yield",
    ],
    commands: false,
};
/// A single quote there also begins a lifetime.
const RUST: Language = Language { quotes: "\"", ..C_LIKE };
const DATA: Language = Language { comment: "#", quotes: "\"'", keywords: &["true", "false", "null"], commands: false };
const MARKUP: Language = Language { quotes: "\"", ..PLAIN };

impl Language {
    pub fn of(path: &str) -> Self {
        let name = Path::new(path).file_name().and_then(|n| n.to_str()).unwrap_or_default();
        match name.rsplit_once('.').map_or(name, |(_, extension)| extension) {
            "sh" | "bash" | "zsh" | "Dockerfile" | "Makefile" => SHELL,
            "py" | "rb" => PYTHON,
            "rs" => RUST,
            "js" | "jsx" | "mjs" | "cjs" | "ts" | "tsx" | "go" | "c" | "h" | "cc" | "cpp" | "hpp" | "cs" | "java"
            | "kt" | "swift" | "php" | "dart" | "scala" | "zig" => C_LIKE,
            "json" | "toml" | "yaml" | "yml" | "ini" | "cfg" | "conf" => DATA,
            "html" | "xml" | "svg" | "vue" | "svelte" | "css" | "scss" => MARKUP,
            _ => PLAIN,
        }
    }

    /// Of a block of code in a text, by the name behind its fence.
    pub fn named(name: &str) -> Self {
        match name.split([',', ' ', '{']).next().unwrap_or_default().to_lowercase().as_str() {
            "shell" | "console" | "shellsession" => SHELL,
            "python" | "python3" | "ruby" => PYTHON,
            "rust" => RUST,
            "javascript" | "typescript" | "golang" | "c++" | "csharp" | "kotlin" => C_LIKE,
            "jsonc" | "json5" => DATA,
            other => Self::of(other),
        }
    }

    /// Of what follows `<<` in a line of a command: that of the file it is written to, or of the program that reads it.
    fn in_heredoc(line: &str) -> Self {
        let mut words = line.split(|c: char| c.is_whitespace() || "<>|&;\"'".contains(c)).filter(|w| !w.is_empty());
        let language = |word: &str| match word {
            "python" | "python3" | "ruby" => PYTHON,
            "node" | "deno" | "bun" => C_LIKE,
            "bash" | "sh" | "zsh" => SHELL,
            _ => Self::of(word),
        };
        words.by_ref().map(language).find(|l| *l != PLAIN).unwrap_or(PLAIN)
    }
}

/// A command, line by line. A script or a file inside it is read in its own language.
pub fn command(text: &str, ink: Ink) -> Vec<Line> {
    let mut inside: Option<(Language, String)> = None;
    let mut lines = Vec::new();
    for line in text.trim().lines() {
        if let Some((language, end)) = &inside {
            let ends = line.trim() == end;
            lines.push(code(line, if ends { PLAIN } else { *language }, ink.into()));
            if ends {
                inside = None;
            }
            continue;
        }
        lines.push(code(line, SHELL, ink.into()));
        // `<<EOF`, `<<'EOF'` and `<<-EOF`, but not `<<<`.
        if let Some((_, rest)) = line.split_once("<<").filter(|(_, rest)| !rest.starts_with('<')) {
            let rest = rest.trim_start_matches(['-', ' ', '"', '\'', '\\']);
            let end: String = rest.chars().take_while(|c| c.is_alphanumeric() || *c == '_').collect();
            if !end.is_empty() {
                inside = Some((Language::in_heredoc(line), end));
            }
        }
    }
    lines
}

/// One line of code, in `base` where nothing else is called for.
pub fn code(text: &str, language: Language, base: Style) -> Line {
    if language == PLAIN {
        return Line::of(text, base);
    }
    let in_ink = |ink| Style { ink, ..base };
    let in_word = |c: char| c.is_alphanumeric() || c == '_' || (language.commands && "-./".contains(c));
    let mut line = Line::new();
    let mut rest = text;
    let mut previous = ' ';
    // The next word is the name of a command.
    let mut fresh = language.commands;
    while let Some(c) = rest.chars().next() {
        let comment = !language.comment.is_empty() && previous.is_whitespace() && rest.starts_with(language.comment);
        let quoted = if language.quotes.contains(c) { string(rest, c) } else { None };
        let (length, style) = if comment {
            (rest.len(), in_ink(if base.ground.is_some() { Ink::Mute } else { Ink::Dim }))
        } else if let Some(length) = quoted {
            fresh &= previous == '=';
            (length, in_ink(Ink::Ochre))
        } else if in_word(c) {
            let length = rest.find(|c| !in_word(c)).unwrap_or(rest.len());
            let word = &rest[..length];
            if fresh && rest[length..].starts_with('=') {
                // `NAME=value` before a command.
                let value = rest[length..].find(|c: char| c.is_whitespace() || "\"'`(|&;".contains(c));
                (value.map_or(rest.len(), |i| length + i), base)
            } else {
                let keyword = language.keywords.contains(&word);
                let number = c.is_ascii_digit() && !language.commands;
                // After `then` or `do` comes a command again.
                let named = std::mem::replace(&mut fresh, language.commands && keyword);
                (
                    length,
                    if keyword || named {
                        in_ink(Ink::Azure)
                    } else if number {
                        in_ink(Ink::Ochre)
                    } else {
                        base
                    },
                )
            }
        } else {
            fresh = language.commands && ("|&;(".contains(c) || (fresh && c.is_whitespace()));
            (c.len_utf8(), base)
        };
        line.push(&rest[..length], style);
        previous = rest[..length].chars().next_back().unwrap_or(' ');
        rest = &rest[length..];
    }
    line
}

/// The length of a string that ends in the same line.
fn string(text: &str, quote: char) -> Option<usize> {
    let mut escaped = false;
    text.char_indices().skip(1).find_map(|(i, c)| {
        let ends = c == quote && !escaped;
        escaped = c == '\\' && !escaped;
        ends.then_some(i + 1)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The pieces in colour, each with the first letter of its ink.
    fn marked(line: &Line) -> Vec<String> {
        let mark = |ink| match ink {
            Ink::Azure => Some('K'),
            Ink::Ochre => Some('L'),
            Ink::Dim => Some('D'),
            _ => None,
        };
        line.spans.iter().filter_map(|s| mark(s.style.ink).map(|m| format!("{m}:{}", s.text))).collect()
    }

    #[test]
    fn keywords_strings_and_comments() {
        let show = |path: &str, text: &str| {
            let line = code(text, Language::of(path), Ink::Full.into());
            assert_eq!(line.text(), text, "nothing is lost");
            marked(&line)
        };
        assert_eq!(show("a.rs", "let x: &'a str = \"a // b\"; // 1"), ["K:let", "L:\"a // b\"", "D:// 1"]);
        assert_eq!(
            show("a.py", "if x == 10: return 'don\\'t'  # no"),
            ["K:if", "L:10", "K:return", "L:'don\\'t'", "D:# no"]
        );
        assert_eq!(show("a.json", "{\"a\": true, \"b\": 2}"), ["L:\"a\"", "K:true", "L:\"b\"", "L:2"]);
        assert_eq!(show("README.md", "It's 5 o'clock, if \"you\" ask"), [""; 0]);
    }

    #[test]
    fn a_script_inside_a_command_has_its_own_language() {
        let lines =
            command("A=1 cd x && python3 - <<'EOF' | sort\nimport os  # grep\nEOF\ngrep -n '#' a-b.txt", Ink::Mute);
        let lines: Vec<_> = lines.iter().map(marked).collect();
        assert_eq!(lines[0], ["K:cd", "K:python3", "L:'EOF'", "K:sort"]);
        assert_eq!(lines[1], ["K:import", "D:# grep"]);
        assert_eq!(lines[2], [""; 0]);
        assert_eq!(lines[3], ["K:grep", "L:'#'"]);
    }
}
