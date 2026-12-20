//! How terminals show images. There is no common way, and no way to ask that all of them answer, so it goes by their
//! names. Where a terminal has none, the image is there in coarse points, see [`crate::thumbnail`].

use std::io::Write;

use emptiness_core::picture::base64;

use crate::thumbnail::Thumbnail;

/// The largest piece of data in one sequence of kitty's.
const PIECE: usize = 4096;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Graphics {
    /// <https://sw.kovidgoyal.net/kitty/graphics-protocol/>: kitty, Ghostty, WezTerm.
    Kitty,
    /// <https://iterm2.com/documentation-images.html>: iTerm2, and the terminal of VS Code.
    Inline,
}

impl Graphics {
    /// `answer` is what the terminal says it can do.
    pub fn detect(answer: &str) -> Option<Self> {
        let name = |variable| std::env::var(variable).unwrap_or_default().to_lowercase();
        // Those that divide a window keep no track of the images in it.
        let divided = ["TMUX", "ZELLIJ"].iter().any(|name| std::env::var_os(name).is_some());
        if divided { None } else { Self::of(&name("TERM"), &name("TERM_PROGRAM"), answer) }
    }

    fn of(term: &str, program: &str, answer: &str) -> Option<Self> {
        // Only with its images turned on it says that it knows Sixel, which is number 4.
        let shows = || answer.split("\x1b[?").any(|a| a.trim_end_matches('c').split(';').any(|n| n == "4"));
        match program {
            _ if ["screen", "tmux"].iter().any(|name| term.starts_with(name)) => None,
            "ghostty" | "kitty" | "wezterm" => Some(Self::Kitty),
            "iterm.app" => Some(Self::Inline),
            "vscode" => shows().then_some(Self::Inline),
            // This one comes along to another computer.
            _ => (term.contains("kitty") || term.contains("ghostty")).then_some(Self::Kitty),
        }
    }

    /// Shows an image from the cursor on, which stays where it is. With its number it can be removed again.
    pub fn show(self, out: &mut Vec<u8>, image: &Thumbnail, number: u32) {
        let (columns, rows, data) = (image.columns, image.rows, base64(&image.png));
        match self {
            Self::Kitty => {
                let mut pieces = data.as_bytes().chunks(PIECE).peekable();
                let mut head = format!("a=T,f=100,c={columns},r={rows},i={number},C=1,");
                while let Some(piece) = pieces.next() {
                    let _ = write!(out, "\x1b_G{head}q=2,m={};", u8::from(pieces.peek().is_some()));
                    out.extend(piece);
                    out.extend(b"\x1b\\");
                    head.clear();
                }
            }
            Self::Inline => {
                let size = image.png.len();
                let _ = write!(
                    out,
                    "\x1b7\x1b]1337;File=inline=1;size={size};width={columns};height={rows};preserveAspectRatio=0;\
                     doNotMoveCursor=1:{data}\x07\x1b8"
                );
            }
        }
    }

    /// Removes what would stay when the rows under it are written again.
    pub fn remove(self, out: &mut Vec<u8>, number: u32) {
        if self == Self::Kitty {
            let _ = write!(out, "\x1b_Ga=d,d=I,i={number},q=2\x1b\\");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terminals_are_known_by_their_names() {
        let with_sixel = "\x1b]11;rgb:0808/0909/0a0a\x1b\\\x1b[?62;4;9;22c";
        assert_eq!(Graphics::of("xterm-ghostty", "ghostty", ""), Some(Graphics::Kitty));
        assert_eq!(Graphics::of("xterm-kitty", "", ""), Some(Graphics::Kitty), "from another computer");
        assert_eq!(Graphics::of("xterm-256color", "iterm.app", ""), Some(Graphics::Inline));
        assert_eq!(Graphics::of("xterm-256color", "vscode", with_sixel), Some(Graphics::Inline));
        assert_eq!(Graphics::of("xterm-256color", "vscode", "\x1b[?62;22c"), None, "it is turned off");
        assert_eq!(Graphics::of("tmux-256color", "ghostty", ""), None);
        assert_eq!(Graphics::of("xterm-256color", "apple_terminal", ""), None);
    }

    #[test]
    fn a_large_image_goes_in_pieces() {
        let image = Thumbnail { columns: 4, rows: 2, png: vec![0; 2 * PIECE], points: Vec::new() };
        let mut out = Vec::new();
        Graphics::Kitty.show(&mut out, &image, 7);
        let text = String::from_utf8(out).unwrap();
        let heads: Vec<_> = text.split("\x1b_G").skip(1).map(|p| p.split_once(';').unwrap().0).collect();
        assert_eq!(heads, ["a=T,f=100,c=4,r=2,i=7,C=1,q=2,m=1", "q=2,m=1", "q=2,m=0"]);
        let mut out = Vec::new();
        Graphics::Inline.show(&mut out, &image, 7);
        let text = String::from_utf8(out).unwrap();
        assert!(text.contains("inline=1;size=8192;width=4;height=2;"), "{}", &text[..80]);
    }
}
