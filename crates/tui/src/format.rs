//! Numbers, times and text as they are shown.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use emptiness_core::Remedy;

use crate::input::INDENT;
use crate::line::{Ink, Line};

/// Everything that is not a mark begins where the typed text does.
pub fn indent() -> Line {
    Line::of(" ".repeat(INDENT), Ink::Full)
}

/// The row that explains a list.
pub fn help(enter: &str, esc: &str) -> Line {
    indent().with(format!("↑↓ move   {enter}   {esc}"), Ink::Dim)
}

/// Text someone decides about, with the characters that would not show, or would change the order of others, spelled
/// out.
pub fn visible(text: &str) -> String {
    let hidden = |c: char| {
        ((c.is_control() || c.is_whitespace()) && !matches!(c, ' ' | '\n' | '\t'))
            || matches!(c, '\u{115f}' | '\u{1160}' | '\u{2800}' | '\u{3164}' | '\u{ffa0}')
            || matches!(c, '\u{ad}' | '\u{61c}' | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}')
            || matches!(c, '\u{2060}'..='\u{206f}' | '\u{feff}' | '\u{e0000}'..='\u{e007f}')
    };
    text.chars().flat_map(|c| if hidden(c) { c.escape_unicode().collect() } else { vec![c] }).collect()
}

/// How the person does here what would help.
pub fn advice(remedy: Remedy) -> &'static str {
    match remedy {
        Remedy::SignIn => "Type /login to sign in.",
        Remedy::Shorten => "Shorten it with /context edit, or begin a new session with /new.",
    }
}

/// A line further in than others, from both edges. If it begins with spaces, as in a list, it goes on below them.
pub fn indented(text: &str, ink: Ink, width: usize) -> Vec<Line> {
    let further = Line::of(" ".repeat(margin(text).min(MOST_MARGIN)), ink);
    let mut rest = indent();
    rest.append(further);
    Line::of(text, ink).wrap(width.saturating_sub(INDENT), &indent(), &rest)
}

const MOST_MARGIN: usize = 12;

/// How many spaces a text begins with.
pub fn margin(text: &str) -> usize {
    text.len() - text.trim_start_matches(' ').len()
}

pub fn short(n: u64) -> String {
    let scaled = |v: f64, unit: &str| format!("{v:.1}").trim_end_matches(".0").to_string() + unit;
    match n {
        0..1_000 => n.to_string(),
        1_000..999_950 => scaled(n as f64 / 1e3, "K"),
        _ => scaled(n as f64 / 1e6, "M"),
    }
}

/// Small amounts with one more digit: a round can cost less than a cent.
pub fn dollars(amount: f64) -> String {
    if (0.0005..0.1).contains(&amount) { format!("${amount:.3}") } else { format!("${amount:.2}") }
}

pub fn seconds(d: Duration) -> String {
    match d.as_secs() {
        s @ 0..60 => format!("{s}S"),
        s => format!("{}M {:02}S", s / 60, s % 60),
    }
}

pub fn tenths(d: Duration) -> String {
    if d.as_secs() < 10 { format!("{:.1}S", d.as_secs_f64()) } else { seconds(d) }
}

pub fn tilde(path: &Path) -> String {
    let home = std::env::var_os("HOME").map(PathBuf::from).filter(|h| h.is_absolute());
    match home.and_then(|h| path.strip_prefix(h).ok().map(Path::to_path_buf)) {
        Some(rest) if rest.as_os_str().is_empty() => "~".into(),
        Some(rest) => format!("~/{}", rest.display()),
        None => path.display().to_string(),
    }
}

pub fn program_name(program: &Path) -> String {
    program.file_name().unwrap_or_default().to_string_lossy().into_owned()
}

/// How many files went with something.
pub fn and_files(files: &[PathBuf]) -> String {
    match files.len() {
        0 => String::new(),
        1 => ", with 1 file".into(),
        n => format!(", with {n} files"),
    }
}

/// Files below each other, and only the first of many.
pub fn names(files: &[PathBuf]) -> String {
    const MOST: usize = 12;
    let mut names: Vec<String> = files.iter().take(MOST).map(|f| format!("  {}", f.display())).collect();
    if files.len() > MOST {
        names.push(format!("  and {} more", files.len() - MOST));
    }
    names.join("\n")
}

pub fn ago(then: SystemTime) -> String {
    let minutes = then.elapsed().unwrap_or_default().as_secs() / 60;
    match minutes {
        0 => "just now".into(),
        1..60 => format!("{minutes} min ago"),
        60..1440 => format!("{} h ago", minutes / 60),
        1440..2880 => "yesterday".into(),
        _ => format!("{} days ago", minutes / 1440),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_looks_like_a_space_and_is_none_is_spelled_out() {
        // To bash the first of these is one word, and what follows the semicolon is no comment.
        assert_eq!(visible("ls\u{a0}# a list; rm x"), "ls\\u{a0}# a list; rm x");
        for blank in ['\u{2003}', '\u{202f}', '\u{3000}', '\u{2800}', '\u{3164}', '\u{115f}', '\u{1160}', '\u{ffa0}'] {
            assert_eq!(visible(&blank.to_string()), blank.escape_unicode().to_string());
        }
        assert_eq!(visible("ls 'a b'\n\techo 好，é"), "ls 'a b'\n\techo 好，é");
    }

    #[test]
    fn numbers() {
        assert_eq!([999, 1000, 48_249, 999_949, 1_000_000].map(short), ["999", "1K", "48.2K", "999.9K", "1M"]);
        assert_eq!(seconds(Duration::from_secs(65)), "1M 05S");
        assert_eq!([0.0001, 0.0042, 0.15, 4.0].map(dollars), ["$0.00", "$0.004", "$0.15", "$4.00"]);
    }
}
