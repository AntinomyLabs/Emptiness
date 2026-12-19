//! What changed in a file: lines that came in green, lines that went in red.

use std::path::Path;
use std::time::Duration;

use emptiness_core::Change;
use similar::{ChangeTag, TextDiff};

use crate::format::tilde;
use crate::highlight::{Language, code};
use crate::line::{Ink, Line, Style};

/// How many unchanged lines stay around a change.
const CONTEXT: usize = 2;
/// More lines than this are only counted.
const MAX_ROWS: usize = 1000;

pub struct Diff {
    path: String,
    note: &'static str,
    added: usize,
    removed: usize,
    rows: Vec<Row>,
}

enum Row {
    /// Lines that did not change are left out here.
    Gap,
    Line {
        tag: ChangeTag,
        number: usize,
        text: String,
    },
}

impl Diff {
    pub fn of(change: &Change, cwd: &Path) -> Self {
        let path = change.path.strip_prefix(cwd).map_or_else(|_| tilde(&change.path), |p| p.display().to_string());
        let (before, after) = (change.before.as_deref(), change.after.as_deref());
        let note = match (before, after) {
            (None, _) => "NEW",
            (_, None) => "DELETED",
            _ => "",
        };
        let mut diff = Self { path, note, added: 0, removed: 0, rows: Vec::new() };
        let (before, after) = (before.unwrap_or_default(), after.unwrap_or_default());
        let texts = TextDiff::configure().timeout(Duration::from_millis(200)).diff_lines(before, after);
        for (i, group) in texts.grouped_ops(CONTEXT).iter().enumerate() {
            if i > 0 {
                diff.rows.push(Row::Gap);
            }
            for line in group.iter().flat_map(|op| texts.iter_changes(op)) {
                let tag = line.tag();
                diff.added += usize::from(tag == ChangeTag::Insert);
                diff.removed += usize::from(tag == ChangeTag::Delete);
                let number = line.new_index().or(line.old_index()).unwrap_or_default() + 1;
                // What a deleted file held is nothing to read again.
                if diff.rows.len() < MAX_ROWS && diff.note != "DELETED" {
                    diff.rows.push(Row::Line { tag, number, text: line.value().trim_end().into() });
                }
            }
        }
        diff
    }

    /// The name of the file and how much changed in it, then the changes.
    pub fn lines(&self, width: usize) -> Vec<Line> {
        let mut head = Line::of(format!("  {}", self.path), Ink::Mute);
        if !self.note.is_empty() {
            head = head.with(format!("  {}", self.note), Ink::Dim);
        }
        for (count, sign, ink) in [(self.added, "+", Ink::Added), (self.removed, "−", Ink::Removed)] {
            if count > 0 {
                head = head.with(format!("  {sign}{count}"), ink);
            }
        }
        let language = Language::of(&self.path);
        let last =
            self.rows.iter().rev().find_map(|r| if let Row::Line { number, .. } = r { Some(*number) } else { None });
        let digits = last.unwrap_or_default().to_string().len().max(3);
        let row = |row: &Row| match row {
            Row::Gap => Line::of(format!("  {:>digits$}", "⋯"), Ink::Dim),
            Row::Line { tag, number, text } => {
                let (sign, ink, ground) = match tag {
                    ChangeTag::Insert => ("+", Ink::Added, Some(Ink::AddedGround)),
                    ChangeTag::Delete => ("-", Ink::Removed, Some(Ink::RemovedGround)),
                    ChangeTag::Equal => (" ", Ink::Dim, None),
                };
                let on_ground = |ink| Style { ink, ground, ..Style::default() };
                let mut line = Line::of(
                    format!("{number:>digits$} "),
                    on_ground(if ground.is_some() { Ink::Mute } else { Ink::Dim }),
                );
                line.push(&format!("{sign} "), on_ground(ink));
                let base = if ground.is_some() { Ink::Full } else { Ink::Mute };
                line.append(code(text, language, on_ground(base)));
                let mut line = line.cut(width.saturating_sub(2));
                if ground.is_some() {
                    let left = width.saturating_sub(2 + line.width());
                    line.push(&" ".repeat(left), on_ground(Ink::Full));
                }
                let mut whole = Line::of("  ", Ink::Full);
                whole.append(line);
                whole
            }
        };
        std::iter::once(head.cut(width)).chain(self.rows.iter().map(row)).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shown(before: Option<&str>, after: Option<&str>) -> Vec<String> {
        let path = "/work/src/a.rs".into();
        let change = Change { path, before: before.map(str::to_string), after: after.map(str::to_string) };
        Diff::of(&change, Path::new("/work")).lines(40).iter().map(|l| l.text().trim_end().to_string()).collect()
    }

    #[test]
    fn what_came_and_what_went() {
        let before: String = (1..=20).map(|i| format!("line {i}\n")).collect();
        let after = before.replace("line 4\n", "line four\n").replace("line 19\n", "");
        let expected = [
            "  src/a.rs  +1  −2",
            "    2   line 2",
            "    3   line 3",
            "    4 - line 4",
            "    4 + line four",
            "    5   line 5",
            "    6   line 6",
            "    ⋯",
            "   17   line 17",
            "   18   line 18",
            "   19 - line 19",
            "   19   line 20",
        ];
        assert_eq!(shown(Some(&before), Some(&after)), expected);
        assert_eq!(shown(None, Some("fn main() {}\n")), ["  src/a.rs  NEW  +1", "    1 + fn main() {}"]);
        assert_eq!(shown(Some("a\nb\n"), None), ["  src/a.rs  DELETED  −2"]);
    }
}
