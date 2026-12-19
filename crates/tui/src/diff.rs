//! What changed in a file: lines that came in green, lines that went in red.

use std::path::Path;

use emptiness_core::changes::{Change, Kind};

use crate::format::tilde;
use crate::highlight::{Language, code};
use crate::line::{Ink, Line, Style};

/// More lines than this are only counted.
const MAX_ROWS: usize = 1000;

pub struct Diff {
    path: String,
    kind: Kind,
    added: usize,
    removed: usize,
    rows: Vec<Row>,
}

enum Row {
    /// Lines that did not change are left out here.
    Gap,
    /// `sign` is that of the patch: `+`, `-` or a space.
    Line { sign: char, number: usize, text: String },
}

impl Diff {
    pub fn of(change: &Change, cwd: &Path) -> Self {
        let path = change.path.strip_prefix(cwd).map_or_else(|_| tilde(&change.path), |p| p.display().to_string());
        let mut diff = Self { path, kind: change.kind, added: 0, removed: 0, rows: Vec::new() };
        let (mut old, mut new) = (0, 0);
        for line in change.patch.lines() {
            if let Some(hunk) = line.strip_prefix("@@ ") {
                (old, new) = starts(hunk);
                if !diff.rows.is_empty() {
                    diff.rows.push(Row::Gap);
                }
                continue;
            }
            let Some(sign) = line.chars().next().filter(|c| "+- ".contains(*c)) else { continue };
            let number = if sign == '-' { old } else { new };
            old += usize::from(sign != '+');
            new += usize::from(sign != '-');
            diff.added += usize::from(sign == '+');
            diff.removed += usize::from(sign == '-');
            // What a deleted file held is nothing to read again.
            if diff.rows.len() < MAX_ROWS && diff.kind != Kind::Deleted {
                diff.rows.push(Row::Line { sign, number, text: line[1..].trim_end().into() });
            }
        }
        diff
    }

    /// The name of the file and how much changed in it, then the changes.
    pub fn lines(&self, width: usize) -> Vec<Line> {
        let mut head = Line::of(format!("  {}", self.path), Ink::Mute);
        let note = match self.kind {
            Kind::Created => "  NEW",
            Kind::Edited => "",
            Kind::Deleted => "  DELETED",
        };
        head = head.with(note, Ink::Dim);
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
            Row::Line { sign, number, text } => {
                let (ink, ground) = match sign {
                    '+' => (Ink::Added, Some(Ink::AddedGround)),
                    '-' => (Ink::Removed, Some(Ink::RemovedGround)),
                    _ => (Ink::Dim, None),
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

/// Where a hunk begins in the old file and in the new one, from `-3,7 +3,8 @@`.
fn starts(hunk: &str) -> (usize, usize) {
    let start = |part: &str| part.trim_start_matches(['-', '+']).split(',').next().and_then(|n| n.parse().ok());
    let mut parts = hunk.split(' ').map(|p| start(p).unwrap_or(1));
    (parts.next().unwrap_or(1), parts.next().unwrap_or(1))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shown(kind: Kind, patch: &str) -> Vec<String> {
        let change = Change { path: "/work/src/a.rs".into(), kind, patch: patch.into() };
        Diff::of(&change, Path::new("/work")).lines(40).iter().map(|l| l.text().trim_end().to_string()).collect()
    }

    #[test]
    fn what_came_and_what_went() {
        let patch = "@@ -2,4 +2,4 @@\n line 2\n line 3\n-line 4\n+line four\n line 5\n@@ -18,3 +18,2 @@\n line 18\n\
                     -line 19\n line 20\n";
        let expected = [
            "  src/a.rs  +1  −2",
            "    2   line 2",
            "    3   line 3",
            "    4 - line 4",
            "    4 + line four",
            "    5   line 5",
            "    ⋯",
            "   18   line 18",
            "   19 - line 19",
            "   19   line 20",
        ];
        assert_eq!(shown(Kind::Edited, patch), expected);
        let new = ["  src/a.rs  NEW  +1", "    1 + fn main() {}"];
        assert_eq!(shown(Kind::Created, "@@ -0,0 +1 @@\n+fn main() {}\n"), new);
        assert_eq!(shown(Kind::Deleted, "@@ -1,2 +0,0 @@\n-a\n-b\n"), ["  src/a.rs  DELETED  −2"]);
    }
}
