//! The end of what a command printed, as text without the codes that move a cursor or change a colour.

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;

/// No more than this is read of an output.
const MOST: u64 = 256 * 1024;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Tail {
    pub lines: Vec<String>,
    /// How many lines come before them.
    pub earlier: usize,
    /// There are more than that: the file is so long that only its end was read.
    pub cut: bool,
}

impl Tail {
    /// The last `rows` lines of a file. Nothing if it cannot be read.
    pub fn of(file: &Path, rows: usize) -> Self {
        let (bytes, cut) = read(file).unwrap_or_default();
        Self { cut, ..Self::from(&bytes, rows) }
    }

    fn from(bytes: &[u8], rows: usize) -> Self {
        let text = String::from_utf8_lossy(bytes);
        let mut lines: Vec<String> = text.lines().map(plain).collect();
        while lines.last().is_some_and(|line| line.trim().is_empty()) {
            lines.pop();
        }
        let earlier = lines.len().saturating_sub(rows);
        Self { lines: lines.split_off(earlier), earlier, cut: false }
    }
}

/// The end of a file, and whether there is more before it.
fn read(path: &Path) -> io::Result<(Vec<u8>, bool)> {
    let mut file = File::open(path)?;
    let from = file.metadata()?.len().saturating_sub(MOST);
    file.seek(SeekFrom::Start(from))?;
    let mut bytes = Vec::new();
    file.take(MOST).read_to_end(&mut bytes)?;
    if from > 0 {
        // The first line is not whole.
        let whole = bytes.iter().position(|b| *b == b'\n').map_or(0, |i| i + 1);
        bytes.drain(..whole);
    }
    Ok((bytes, from > 0))
}

/// A line as a terminal would leave it: what a progress bar wrote over is gone, and so are the codes.
fn plain(line: &str) -> String {
    let line = line.trim_end_matches('\r').rsplit('\r').next().unwrap_or_default();
    let mut text = String::with_capacity(line.len());
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        if c != '\x1b' {
            text.push(c);
            continue;
        }
        match chars.next() {
            // Up to its last letter.
            Some('[') => drop(chars.find(|c| ('@'..='~').contains(c))),
            // Up to the bell, or to `ESC \`.
            Some(']') => {
                while let Some(c) = chars.next() {
                    if c == '\x07' || (c == '\x1b' && chars.next().is_some()) {
                        break;
                    }
                }
            }
            _ => {}
        }
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_end_without_codes() {
        let tail = Tail::from(b"one\ntwo\n\x1b[1;32mthree\x1b[0m\n10%\r55%\r100%\r\n\n\n", 2);
        assert_eq!(tail, Tail { lines: vec!["three".into(), "100%".into()], earlier: 2, cut: false });
        assert_eq!(plain("\x1b]8;;https://x.y\x1b\\link\x1b]8;;\x07 end"), "link end");
        assert_eq!(Tail::from(b"", 5), Tail::default());
        assert_eq!(Tail::of(Path::new("/nonexistent"), 5), Tail::default());
    }
}
