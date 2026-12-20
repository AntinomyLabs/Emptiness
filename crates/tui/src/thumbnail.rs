//! A small version of an image for the terminal: as a PNG for those that show images, and in points for all others. A
//! point is half of a character.

use std::path::Path;
use std::rc::Rc;

use emptiness_core::picture::{decode, read};
use image::imageops::FilterType;
use image::{DynamicImage, ImageFormat, Rgb, RgbImage};

use crate::line::{Ink, Line, Picture, Style};

/// The columns before it.
pub const MARGIN: usize = 2;
/// The most room it takes.
const COLUMNS: usize = 64;
const ROWS: usize = 16;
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

impl Thumbnail {
    /// `None` when there is no image in that file.
    pub fn of(file: &Path, place: &Place) -> Option<Self> {
        let image = decode(&read(file).ok()?)?;
        let (width, height) = place.character.filter(|c| c.0 > 0 && c.1 > 0).unwrap_or(CHARACTER);
        let room = (place.columns.saturating_sub(2 * MARGIN).min(COLUMNS), (place.rows / 2).min(ROWS));
        let most = (room.0.max(1) as u32 * width, room.1.max(1) as u32 * height);
        let scale = (most.0 as f64 / image.width() as f64).min(most.1 as f64 / image.height() as f64).min(1.0);
        let count = |pixels: u32, character: u32| (pixels as f64 * scale / character as f64).ceil().max(1.0) as u32;
        let (columns, rows) = (count(image.width(), width), count(image.height(), height));

        let points = opaque(&image.resize_exact(columns, 2 * rows, FilterType::Triangle), place.ground);
        let mut png = Vec::new();
        if place.sharp {
            let sharp = opaque(&image.resize_exact(columns * width, rows * height, FilterType::Triangle), place.ground);
            sharp.write_to(&mut std::io::Cursor::new(&mut png), ImageFormat::Png).ok()?;
        }
        let points = (0..rows).map(|row| row_of(&points, row)).collect();
        Some(Self { columns: columns as usize, rows: rows as usize, png, points })
    }

    /// The lines to print. Each knows which row of which image it is.
    pub fn lines(self) -> Vec<Line> {
        let image = Rc::new(self);
        let row = |i: usize| image.points[i].clone().with_picture(Picture::Row(image.clone(), i));
        (0..image.rows).map(row).collect()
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
        let lines = image.lines();
        assert_eq!(lines[0].0.last().unwrap().style.ink, Ink::Point(255, 0, 0));
        assert_eq!(lines[15].0.last().unwrap().style.ground, Some(Ink::Point(0, 0, 255)));
        assert!(lines.iter().all(|l| l.width() == 34));

        let narrow = Thumbnail::of(&file, &place(12, 40, false)).unwrap();
        assert_eq!((narrow.columns, narrow.rows, narrow.png.len()), (8, 4, 0));
        std::fs::write(&file, "text").unwrap();
        assert!(Thumbnail::of(&file, &place(80, 40, true)).is_none());
    }
}
