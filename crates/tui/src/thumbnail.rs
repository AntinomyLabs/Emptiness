//! A small version of an image for the terminal: as a PNG for those that show images, and in points for all others. A
//! point is half of a character.

use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{RecvTimeoutError, channel};
use std::thread;

use emptiness_core::picture::{decode, read};
use image::imageops::{FilterType, resize};
use image::{DynamicImage, ImageFormat, ImageReader, Rgb, RgbImage};

use crate::line::{Ink, Line, Picture, Style};
use crate::motion::FRAME;

/// The columns before it.
pub const MARGIN: usize = 2;
/// The most room it takes.
const COLUMNS: usize = 64;
const ROWS: usize = 16;
/// An image with more pixels takes longer than half a second to make small, and nothing else happens meanwhile.
const MOST_PIXELS: u64 = 25_000_000;
/// The pixels of a character where the terminal does not tell.
const CHARACTER: (u32, u32) = (16, 32);

#[derive(Debug)]
pub struct Thumbnail {
    pub columns: usize,
    pub rows: usize,
    /// Empty where nothing could show it.
    pub png: Vec<u8>,
    pub points: Vec<Line>,
}

/// Two are the same when they are one: they are only compared to find out what is on the screen already.
impl PartialEq for Thumbnail {
    fn eq(&self, other: &Self) -> bool {
        std::ptr::eq(self, other)
    }
}

impl Eq for Thumbnail {}

/// Where it goes.
pub struct Place {
    pub columns: usize,
    pub rows: usize,
    /// The pixels of a character, if they are known.
    pub character: Option<(u32, u32)>,
    /// What is seen through an image that is not opaque.
    pub ground: [u8; 3],
    /// Whether the terminal can show a PNG.
    pub sharp: bool,
}

/// What takes long to make of an image, and can be made in another thread.
struct Small {
    rows: u32,
    png: Vec<u8>,
    points: RgbImage,
}

impl Small {
    fn of(file: &Path, place: &Place) -> Option<Self> {
        let bytes = read(file).ok()?;
        let (width, height) =
            ImageReader::new(Cursor::new(&bytes)).with_guessed_format().ok()?.into_dimensions().ok()?;
        if u64::from(width) * u64::from(height) > MOST_PIXELS {
            return None;
        }
        let image = decode(&bytes)?;
        let (width, height) = place.character.filter(|c| c.0 > 0 && c.1 > 0).unwrap_or(CHARACTER);
        let room = (place.columns.saturating_sub(2 * MARGIN).min(COLUMNS), (place.rows / 2).min(ROWS));
        let most = (room.0.max(1) as u32 * width, room.1.max(1) as u32 * height);
        let scale = (most.0 as f64 / image.width() as f64).min(most.1 as f64 / image.height() as f64).min(1.0);
        let count = |pixels: u32, character: u32| (pixels as f64 * scale / character as f64).ceil().max(1.0) as u32;
        let (columns, rows) = (count(image.width(), width), count(image.height(), height));

        let small = |columns, rows| opaque(&image.resize_exact(columns, rows, FilterType::Triangle), place.ground);
        if !place.sharp {
            return Some(Self { rows, png: Vec::new(), points: small(columns, 2 * rows) });
        }
        let (sharp, mut png) = (small(columns * width, rows * height), Vec::new());
        sharp.write_to(&mut Cursor::new(&mut png), ImageFormat::Png).ok()?;
        Some(Self { rows, png, points: resize(&sharp, columns, 2 * rows, FilterType::Triangle) })
    }
}

impl From<Small> for Thumbnail {
    fn from(Small { rows, png, points }: Small) -> Self {
        let lines = (0..rows).map(|row| row_of(&points, row)).collect();
        Self { columns: points.width() as usize, rows: rows as usize, png, points: lines }
    }
}

impl Thumbnail {
    /// `None` when there is no image in that file, or one that is too large.
    pub fn of(file: &Path, place: &Place) -> Option<Self> {
        Small::of(file, place).map(Self::from)
    }

    /// Those of several files, made side by side. Meanwhile `wait` is told again and again how many are done.
    pub fn all(files: &[PathBuf], place: &Place, mut wait: impl FnMut(usize)) -> Vec<Option<Self>> {
        let mut all: Vec<_> = files.iter().map(|_| None).collect();
        let (next, (send, made)) = (AtomicUsize::new(0), channel());
        thread::scope(|scope| {
            for _ in 0..thread::available_parallelism().map_or(1, usize::from).min(files.len()) {
                let (next, send) = (&next, send.clone());
                scope.spawn(move || {
                    let mine = || Some(next.fetch_add(1, Ordering::Relaxed)).filter(|i| *i < files.len());
                    while let Some(i) = mine() {
                        let _ = send.send((i, Small::of(&files[i], place)));
                    }
                });
            }
            drop(send);
            let mut done = 0;
            loop {
                match made.recv_timeout(FRAME) {
                    Ok((i, small)) => (all[i], done) = (small.map(Self::from), done + 1),
                    Err(RecvTimeoutError::Timeout) => {}
                    Err(RecvTimeoutError::Disconnected) => break,
                }
                wait(done);
            }
        });
        all
    }

    /// The lines to print. Each knows which row of which image it is.
    pub fn lines(self: Rc<Self>) -> Vec<Line> {
        let row = |i: usize| self.points[i].clone().with_picture(Picture::Row(self.clone(), i));
        (0..self.rows).map(row).collect()
    }
}

fn opaque(image: &DynamicImage, ground: [u8; 3]) -> RgbImage {
    let rgba = image.to_rgba8();
    RgbImage::from_fn(rgba.width(), rgba.height(), |x, y| {
        let [r, g, b, a] = rgba.get_pixel(x, y).0;
        let mix = |c: u8, under: u8| ((c as u32 * a as u32 + under as u32 * (255 - a as u32)) / 255) as u8;
        Rgb([mix(r, ground[0]), mix(g, ground[1]), mix(b, ground[2])])
    })
}

/// The upper point of a character is its colour, the lower one what is behind it.
fn row_of(points: &RgbImage, row: u32) -> Line {
    let colour = |x, y| {
        let [r, g, b] = points.get_pixel(x, y).0;
        Ink::Point(r, g, b)
    };
    (0..points.width()).fold(Line::of(" ".repeat(MARGIN), Ink::Full), |line, x| {
        let ground = Some(colour(x, 2 * row + 1));
        line.with("▀", Style { ink: colour(x, 2 * row), ground, ..Style::default() })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_image_fits_into_its_place() {
        let file = std::env::temp_dir().join(format!("emptiness-thumbnail-{}.png", std::process::id()));
        let halves = RgbImage::from_fn(400, 400, |_, y| Rgb(if y < 200 { [255, 0, 0] } else { [0, 0, 255] }));
        halves.save(&file).unwrap();
        let place = |columns, rows, sharp| Place { columns, rows, character: Some((10, 20)), ground: [0; 3], sharp };
        let image = Thumbnail::of(&file, &place(80, 40, true)).unwrap();
        assert_eq!((image.columns, image.rows), (32, 16));
        let png = image::load_from_memory(&image.png).unwrap();
        assert_eq!((png.width(), png.height()), (320, 320), "as many pixels as the characters have");
        let lines = Rc::new(image).lines();
        assert_eq!(lines[0].spans.last().unwrap().style.ink, Ink::Point(255, 0, 0));
        assert_eq!(lines[15].spans.last().unwrap().style.ground, Some(Ink::Point(0, 0, 255)));
        assert!(lines.iter().all(|l| l.width() == 34));

        let narrow = Thumbnail::of(&file, &place(12, 40, false)).unwrap();
        assert_eq!((narrow.columns, narrow.rows, narrow.png.len()), (8, 4, 0));
        std::fs::write(&file, "text").unwrap();
        assert!(Thumbnail::of(&file, &place(80, 40, true)).is_none());
        // A few bytes that say they are 12,000 pixels wide and high.
        let mut huge = b"GIF89a\xe0\x2e\xe0\x2e\x80\0\0\0\0\0\xff\xff\xff,\0\0\0\0\x01\0\x01\0\0".to_vec();
        huge.extend(b"\x02\x02\x44\x01\0;");
        std::fs::write(&file, huge).unwrap();
        assert!(Thumbnail::of(&file, &place(80, 40, true)).is_none());
        std::fs::remove_file(file).unwrap();
    }
}
