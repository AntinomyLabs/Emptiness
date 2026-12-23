//! Greys on near black, and their inverse for a light terminal, with a few quiet hues.

use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::time::{Duration, Instant};

use crate::line::Ink;

/// For a terminal that does not answer. One that is far away may take a moment.
const LONGEST_WAIT: Duration = Duration::from_secs(1);

type Rgb = (u8, u8, u8);
/// A colour, and the one of the 256 that takes its place where a terminal has no more.
type Hue = (Rgb, u8);

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Theme {
    paper: Rgb,
    ink: Rgb,
    mute: Rgb,
    dim: Rgb,
    rule: Rgb,
    /// How strong a filled block is, as a shade.
    pub block: u8,
    azure: Hue,
    ochre: Hue,
    jade: Hue,
    lotus: Hue,
    added: Hue,
    removed: Hue,
    added_ground: Hue,
    removed_ground: Hue,
    caution: Hue,
    danger: Hue,
    exact: bool,
}

impl Theme {
    pub fn dark() -> Self {
        Self {
            paper: (0x08, 0x09, 0x0a),
            ink: (0xeb, 0xec, 0xec),
            mute: (0xb6, 0xba, 0xbd),
            dim: (0x8d, 0x92, 0x96),
            rule: (0x3c, 0x3e, 0x41),
            block: 32,
            azure: ((0x86, 0xbb, 0xff), 111),
            ochre: ((0xf0, 0xb5, 0x50), 215),
            jade: ((0x5f, 0xdc, 0xa8), 79),
            lotus: ((0xd0, 0xa6, 0xff), 183),
            added: ((0x72, 0xda, 0x8a), 114),
            removed: ((0xff, 0x82, 0x82), 210),
            added_ground: ((0x10, 0x28, 0x19), 22),
            removed_ground: ((0x33, 0x17, 0x1a), 52),
            caution: ((0xf0, 0xc0, 0x4c), 221),
            danger: ((0xff, 0x5c, 0x5c), 203),
            exact: true,
        }
    }

    pub fn light() -> Self {
        Self {
            paper: (0xff, 0xff, 0xff),
            ink: (0x08, 0x09, 0x0a),
            mute: (0x4c, 0x50, 0x54),
            dim: (0x69, 0x6e, 0x72),
            rule: (0xd4, 0xd5, 0xd6),
            block: 20,
            azure: ((0x1f, 0x50, 0xbe), 25),
            ochre: ((0x92, 0x52, 0x00), 94),
            jade: ((0x00, 0x6e, 0x4a), 29),
            lotus: ((0x73, 0x3a, 0xa8), 97),
            added: ((0x1a, 0x7f, 0x37), 28),
            removed: ((0xc4, 0x2b, 0x32), 160),
            added_ground: ((0xdd, 0xf7, 0xe3), 194),
            removed_ground: ((0xfd, 0xe7, 0xe6), 224),
            caution: ((0x9a, 0x67, 0x00), 136),
            danger: ((0xd1, 0x1f, 0x2a), 160),
            exact: true,
        }
    }

    /// `EMPTINESS_THEME=light|dark`, or else what the terminal says its background is in its `answer`.
    pub fn detect(answer: &str) -> Self {
        let ground = parse(answer);
        let is_light = |(r, g, b): Rgb| r as u32 * 3 + g as u32 * 6 + b as u32 > 1280;
        let light = match std::env::var("EMPTINESS_THEME").as_deref() {
            Ok("light") => true,
            Ok("dark") => false,
            _ => ground.is_some_and(is_light),
        };
        let exact = std::env::var("COLORTERM").is_ok_and(|v| v == "truecolor" || v == "24bit");
        let theme = if light { Self::light() } else { Self::dark() };
        // Shades are mixed with the background that is there.
        Self { exact, paper: ground.filter(|g| is_light(*g) == light).unwrap_or(theme.paper), ..theme }
    }

    pub fn ground(&self) -> [u8; 3] {
        self.paper.into()
    }

    /// The rest of an SGR colour after `38;` or `48;`.
    pub fn code(&self, ink: Ink) -> String {
        let hue = |((r, g, b), index): Hue| {
            if self.exact { format!("2;{r};{g};{b}") } else { format!("5;{index}") }
        };
        let (r, g, b) = match ink {
            Ink::Azure => return hue(self.azure),
            Ink::Ochre => return hue(self.ochre),
            Ink::Jade => return hue(self.jade),
            Ink::Lotus => return hue(self.lotus),
            Ink::Added => return hue(self.added),
            Ink::Removed => return hue(self.removed),
            Ink::AddedGround => return hue(self.added_ground),
            Ink::RemovedGround => return hue(self.removed_ground),
            Ink::Caution => return hue(self.caution),
            Ink::Danger => return hue(self.danger),
            Ink::Point(r, g, b) => return hue(((r, g, b), nearest([r, g, b]))),
            Ink::Full => self.ink,
            Ink::Mute => self.mute,
            Ink::Dim => self.dim,
            Ink::Rule => self.rule,
            Ink::Shade(s) => {
                let mix = |p: u8, i: u8| (p as i32 + (i as i32 - p as i32) * s as i32 / 255) as u8;
                (mix(self.paper.0, self.ink.0), mix(self.paper.1, self.ink.1), mix(self.paper.2, self.ink.2))
            }
        };
        if self.exact {
            return format!("2;{r};{g};{b}");
        }
        // The grey ramp of the 256 colours runs from 8 to 238 in steps of 10.
        match g {
            0..=3 => "5;16".into(),
            247.. => "5;231".into(),
            _ => format!("5;{}", 232 + (g as u32).saturating_sub(3).min(235) / 10),
        }
    }
}

/// The one of the 256 colours that comes closest, out of the cube of six steps for each of red, green and blue.
fn nearest(colour: [u8; 3]) -> u8 {
    let step = |c: u8| if c < 48 { 0 } else { (c.max(95) - 35) / 40 };
    colour.iter().fold(0, |index, c| index * 6 + step(*c)) + 16
}

/// Asks the terminal for its background (OSC 11) and for what it can do. Every terminal answers the second question, so
/// the wait ends early when it does not know the first. Needs raw mode.
pub fn ask() -> String {
    answer().unwrap_or_default()
}

fn answer() -> Option<String> {
    let mut tty = File::options().read(true).write(true).open("/dev/tty").ok()?;
    tty.write_all(b"\x1b]11;?\x1b\\\x1b[c").ok()?;
    let (mut answer, until) = (Vec::new(), Instant::now() + LONGEST_WAIT);
    while !(answer.ends_with(b"c") && answer.windows(3).any(|w| w == b"\x1b[?")) {
        if !has_more(&tty, until.saturating_duration_since(Instant::now())) {
            break;
        }
        let mut buf = [0; 128];
        match tty.read(&mut buf) {
            Ok(n) if n > 0 => answer.extend(&buf[..n]),
            _ => break,
        }
    }
    Some(String::from_utf8_lossy(&answer).into_owned())
}

/// Whether there is something to read before the time is over. With `select`, because `poll` does not wait for `/dev/tty`
/// on macOS.
fn has_more(tty: &File, wait: Duration) -> bool {
    let mut wait = libc::timeval { tv_sec: wait.as_secs() as _, tv_usec: wait.subsec_micros() as _ };
    let (fd, null) = (tty.as_raw_fd(), std::ptr::null_mut());
    // SAFETY: an empty set is all zeros, the file is open and among the first few, and all of it outlives the call.
    unsafe {
        let mut set = std::mem::zeroed();
        libc::FD_SET(fd, &mut set);
        libc::select(fd + 1, &mut set, null, null, &mut wait) > 0
    }
}

fn parse(answer: &str) -> Option<Rgb> {
    let (_, rest) = answer.split_once("rgb:")?;
    let mut parts = rest.split('/').map(|p| {
        let hex: String = p.chars().take_while(char::is_ascii_hexdigit).take(2).collect();
        u8::from_str_radix(&hex, 16).ok()
    });
    Some((parts.next()??, parts.next()??, parts.next()??))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_background_is_read_from_the_answer() {
        assert_eq!(parse("\x1b]11;rgb:0808/0909/0a0a\x1b\\\x1b[?62c"), Some((8, 9, 10)));
        assert_eq!(parse("\x1b]11;rgb:ff/ff/fe\x07"), Some((255, 255, 254)));
        assert_eq!(parse("\x1b[?62c"), None);
    }

    /// By the measure of the web's guidelines, where 4.5 is enough for text.
    fn contrast(a: Rgb, b: Rgb) -> f32 {
        let part = |c: u8| match f32::from(c) / 255.0 {
            c if c <= 0.04045 => c / 12.92,
            c => ((c + 0.055) / 1.055).powf(2.4),
        };
        let light = |(r, g, b): Rgb| 0.2126 * part(r) + 0.7152 * part(g) + 0.0722 * part(b) + 0.05;
        light(a).max(light(b)) / light(a).min(light(b))
    }

    #[test]
    fn everything_is_easy_to_read() {
        for theme in [Theme::dark(), Theme::light()] {
            let hues = [theme.azure, theme.ochre, theme.jade, theme.lotus, theme.added, theme.removed].map(|hue| hue.0);
            let least = hues.map(|hue| contrast(hue, theme.paper)).into_iter().fold(f32::MAX, f32::min);
            assert!(least > 5.0, "{least}");
            assert!(contrast(theme.mute, theme.paper) > 7.0 && contrast(theme.dim, theme.paper) > 5.0);
        }
    }

    #[test]
    fn colours() {
        assert_eq!(Theme::dark().code(Ink::Full), "2;235;236;236");
        assert_eq!(Theme::dark().code(Ink::Shade(0)), "2;8;9;10");
        let basic = Theme { exact: false, ..Theme::dark() };
        assert_eq!(basic.code(Ink::Full), "5;255");
        assert_eq!(basic.code(Ink::Shade(0)), "5;232");
        let points = [(255, 255, 255), (0, 0, 0), (95, 0, 215), (100, 140, 250)].map(|(r, g, b)| Ink::Point(r, g, b));
        assert_eq!(points.map(|p| basic.code(p)), ["5;231", "5;16", "5;56", "5;69"]);
        assert_eq!((basic.code(Ink::Added), Theme::dark().code(Ink::Added)), ("5;114".into(), "2;114;218;138".into()));
    }
}
