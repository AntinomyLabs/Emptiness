//! What moves while the model is at work: a small circle that is drawn and let go again, a light that passes over a word,
//! and the words themselves.
//!
//! All of it depends on nothing but the time, so a frame that is left out does no harm.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::line::{Ink, Line, Style};

/// How long between two frames.
pub const FRAME: Duration = Duration::from_millis(40);

/// The circle, dot by dot, and back to nothing.
const CIRCLE: [&str; 12] = ["⠂", "⠒", "⠲", "⢲", "⣲", "⣶", "⣴", "⣤", "⣄", "⡄", "⠄", " "];
const STEP: u128 = 150;

/// The light crosses a word in this time, in milliseconds, about as long as a breath, and is so many characters wide to
/// each side.
const PASS: u128 = 4200;
const REACH: f32 = 8.0;
/// Darker than this no character gets, as a shade.
const BASE: f32 = 150.0;

/// A word stays this long.
const WORD: u64 = 12;

/// For the time in which there is only thinking: what goes on in a temple in the mountains. Each is something one can see
/// or hear, so that nobody has to know a story to understand it.
pub const WORDS: [&str; 30] = [
    "MEDITATING",
    "FOLLOWING THE BREATH",
    "GAZING AT THE MOON",
    "LISTENING TO RAIN",
    "LISTENING TO THE PINES",
    "LISTENING TO THE BELL",
    "WATCHING CLOUDS",
    "WATCHING SNOW FALL",
    "WATCHING THE KOI",
    "WATCHING CRANES",
    "WATCHING THE STREAM",
    "WAITING FOR DAWN",
    "SWEEPING LEAVES",
    "RAKING THE SAND",
    "WATERING THE MOSS",
    "GATHERING HERBS",
    "DRAWING WATER",
    "CHOPPING WOOD",
    "BREWING TEA",
    "SIPPING TEA",
    "LIGHTING INCENSE",
    "LIGHTING A LAMP",
    "GRINDING INK",
    "COPYING A SUTRA",
    "READING BY LAMPLIGHT",
    "PLAYING THE GUQIN",
    "ARRANGING FLOWERS",
    "WALKING IN THE BAMBOO",
    "CLIMBING A MISTY PATH",
    "RESTING UNDER A PINE",
];

/// The circle after this time.
pub fn circle(time: Duration) -> Line {
    let step = time.as_millis() / STEP;
    Line::of(CIRCLE[(step % CIRCLE.len() as u128) as usize], Ink::Ochre)
}

/// What is under way, in a word beside the circle. `moves` is for someone who looks at it.
pub fn heading(word: &str, time: Duration, moves: bool) -> Line {
    if !moves {
        return Line::of("■ ", Ink::Ochre).with(word, Ink::Full);
    }
    let mut line = circle(time).with(" ", Ink::Full);
    line.append(lit(word, time));
    line
}

/// A word with the light where it is after this time.
pub fn lit(word: &str, time: Duration) -> Line {
    let way = word.chars().count() as f32 + 4.0 * REACH;
    let light = (time.as_millis() % PASS) as f32 / PASS as f32 * way - 2.0 * REACH;
    let mut line = Line::new();
    for (i, c) in word.chars().enumerate() {
        let near = (1.0 - (i as f32 - light).abs() / REACH).max(0.0);
        // Gentle at both ends.
        let near = near * near * (3.0 - 2.0 * near);
        let shade = Ink::Shade((BASE + (255.0 - BASE) * near) as u8);
        line.push(c.encode_utf8(&mut [0; 4]), Style::from(shade));
    }
    line
}

/// How much more to show of what has arrived of a text, in bytes: the more there is, the more at once, so that it never
/// falls behind.
pub fn pace(coming: &str) -> usize {
    let count = (coming.chars().count() / 8).max(3);
    coming.char_indices().nth(count).map_or(coming.len(), |(i, _)| i)
}

/// Another number each time, from the clock.
pub fn seed() -> usize {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().subsec_millis() as usize
}

/// The word for this time. `seed` makes it another one each time.
pub fn word(seed: usize, time: Duration) -> &'static str {
    // The step has no divisor in common with the number of words, so each comes before one comes again.
    WORDS[(seed + (time.as_secs() / WORD) as usize * 7) % WORDS.len()]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_light_passes_from_one_end_to_the_other() {
        let brightest = |ms: u64| {
            let line = lit("SWEEPING LEAVES", Duration::from_millis(ms));
            assert_eq!(line.text(), "SWEEPING LEAVES");
            let shade = |s: &crate::line::Span| if let Ink::Shade(s) = s.style.ink { s } else { 0 };
            let most = line.spans.iter().map(shade).max().unwrap();
            let before: usize = line.spans.iter().take_while(|s| shade(s) < most).map(|s| s.text.len()).sum();
            (most > 200).then_some(before)
        };
        let seen: Vec<usize> = (0..PASS as u64).step_by(40).filter_map(brightest).collect();
        assert!(seen.is_sorted() && seen.first() == Some(&0) && seen.last() == Some(&14), "{seen:?}");
    }

    #[test]
    fn every_word_has_its_turn() {
        let mut words: Vec<_> = (0..WORDS.len() as u64).map(|i| word(3, Duration::from_secs(i * WORD))).collect();
        words.sort();
        words.dedup();
        assert_eq!(words.len(), WORDS.len());
    }
}
