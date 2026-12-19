//! The first screen: a circle drawn with one brush stroke, lit and turning slowly. Now and then it falls apart into dots
//! and gathers again.
//!
//! It is drawn with braille characters, eight dots to a cell, and every cell has a shade of its own. The picture depends
//! on nothing but the time.

use std::f32::consts::TAU;

use crate::line::{Ink, Line};

/// Fewer rows than this show no circle.
const LEAST: usize = 7;
const MOST: usize = 18;
/// How thick the stroke is at its thickest, with the circle itself at radius 1.
const THICK: f32 = 0.36;
/// The part of the circle the stroke leaves open.
const GAP: f32 = 0.07;
/// It falls apart once in this many seconds, for this long.
const PERIOD: f32 = 16.0;
const DUST: f32 = 4.4;
const INTRO: f32 = 1.8;

/// The moment that is shown when nothing may move.
pub const STILL: f32 = 4.0;

fn smooth(x: f32) -> f32 {
    let x = x.clamp(0.0, 1.0);
    x * x * x * (x * (x * 6.0 - 15.0) + 10.0)
}

/// Looks random and is always the same for the same place.
fn chance(a: usize, b: usize) -> f32 {
    let mut h = (a as u32).wrapping_mul(0x9e37_79b1) ^ (b as u32).wrapping_mul(0x85eb_ca77);
    h = (h ^ (h >> 15)).wrapping_mul(0x2c1b_3c6d);
    h = (h ^ (h >> 12)).wrapping_mul(0x297a_2d39);
    (h ^ (h >> 15)) as f32 / u32::MAX as f32
}

/// How much of the circle is dust at `t`: 0 is none, 1 all of it.
fn dust(t: f32) -> f32 {
    if t < INTRO {
        return 1.0 - smooth(t / INTRO);
    }
    let since = t % PERIOD - (PERIOD - DUST);
    if since < 0.0 { 0.0 } else { (since / DUST * std::f32::consts::PI).sin().powi(2) }
}

/// The stroke's half width at `u`, from where the brush touches the paper (0) to where it leaves it (1).
fn stroke(u: f32) -> f32 {
    THICK * smooth(u / 0.05 + 0.25) * (1.0 - 0.72 * smooth((u - 0.35) / 0.65))
}

fn turn((a, b): (f32, f32), (sin, cos): (f32, f32)) -> (f32, f32) {
    (a * cos - b * sin, a * sin + b * cos)
}

/// The picture in `rows` lines, centred in `width` columns. Nothing when there is no room for it.
pub fn circle(width: usize, rows: usize, t: f32) -> Vec<Line> {
    let rows = rows.min(MOST).min(width / 2);
    if rows < LEAST {
        return Vec::new();
    }
    // Dust flies further than the circle reaches, so the stage is wider.
    let columns = (rows * 4).min(width);
    let (w, h) = (columns * 2, rows * 4);
    let scale = h as f32 / 2.0 / (1.0 + THICK * 1.3);
    let mut dots = vec![(f32::NEG_INFINITY, 0.0f32); w * h];

    let dust = dust(t);
    let spin = t * 0.22 - 2.0;
    let (tilt, swing) = ((0.62 * (t * 0.43).sin() - 0.35).sin_cos(), (0.72 * (t * 0.31 + 0.6).sin()).sin_cos());
    let along = (TAU * scale * 1.7) as usize;
    let around = (TAU * THICK * scale * 1.6) as usize;
    let sides: Vec<(f32, f32)> = (0..around).map(|k| (k as f32 / around as f32 * TAU).sin_cos()).collect();

    for i in 0..along {
        let u = i as f32 / along as f32;
        let (sin, cos) = (spin + u * (1.0 - GAP) * TAU).sin_cos();
        let thick = stroke(u);
        for (k, &(side, out)) in sides.iter().enumerate() {
            // A brush runs dry towards the end: its hairs leave streaks along the stroke.
            let hair = chance(k / 2, 7);
            if u > 0.55 && hair < (u - 0.55) * 1.15 && chance(i / 9, k / 2) < 0.8 {
                continue;
            }
            let grain = chance(i, k);
            if grain < dust * 0.72 {
                continue;
            }
            // Flat like a ribbon: less deep than wide.
            let reach = 1.0 + out * thick;
            let mut p = (cos * reach, sin * reach, side * thick * 0.62);
            let mut n = (cos * out * 0.62, sin * out * 0.62, side);
            if dust > 0.0 {
                let far = dust * (0.25 + 1.5 * chance(k, i + 1));
                let drift = chance(i + 3, k) * TAU + t * 0.4;
                p.0 += far * (cos * 0.7 + drift.cos() * 0.8);
                p.1 += far * (sin * 0.45 + drift.sin() * 0.45);
                p.2 += far * (grain - 0.5) * 1.6;
            }
            for v in [&mut p, &mut n] {
                (v.1, v.2) = turn((v.1, v.2), tilt);
                (v.0, v.2) = turn((v.0, v.2), swing);
            }
            let near = 5.0 / (5.0 - p.2);
            let x = (w as f32 / 2.0 + p.0 * scale * near).floor();
            let y = (h as f32 / 2.0 + p.1 * scale * near).floor();
            if x < 0.0 || y < 0.0 || x >= w as f32 || y >= h as f32 {
                continue;
            }
            let dot = &mut dots[y as usize * w + x as usize];
            if p.2 > dot.0 {
                *dot = (p.2, light(n) * (1.0 - 0.55 * dust) * (0.9 + 0.1 * grain));
            }
        }
    }

    let margin = (width - columns) / 2;
    (0..rows).map(|row| cells(&dots, w, row, margin)).collect()
}

/// How bright a surface facing `n` is: a lamp at the upper left, a weak one behind, and a gleam.
fn light(n: (f32, f32, f32)) -> f32 {
    let length = (n.0 * n.0 + n.1 * n.1 + n.2 * n.2).sqrt().max(1e-6);
    let n = (n.0 / length, n.1 / length, n.2 / length);
    let lamp = (-0.45 * n.0 - 0.58 * n.1 + 0.68 * n.2).max(0.0);
    let edge = (1.0 - n.2.abs()).powi(2) * (0.8 * n.0 + 0.3 * n.1).max(0.0);
    let gleam = (-0.25 * n.0 - 0.33 * n.1 + 0.91 * n.2).max(0.0).powi(16);
    (0.16 + 0.62 * lamp + 0.3 * edge + 0.38 * gleam).min(1.0)
}

fn cells(dots: &[(f32, f32)], w: usize, row: usize, margin: usize) -> Line {
    // The bits of a braille character, left column first in every one of its four rows.
    const BITS: [u32; 8] = [0x01, 0x08, 0x02, 0x10, 0x04, 0x20, 0x40, 0x80];
    let mut line = Line::new();
    let mut blank = margin;
    for column in 0..w / 2 {
        let (mut bits, mut sum, mut count) = (0, 0.0, 0);
        for (i, bit) in BITS.iter().enumerate() {
            let dot = dots[(row * 4 + i / 2) * w + column * 2 + i % 2];
            if dot.0.is_finite() {
                (bits, sum, count) = (bits | bit, sum + dot.1, count + 1);
            }
        }
        if count == 0 {
            blank += 1;
            continue;
        }
        line.push(&" ".repeat(std::mem::take(&mut blank)), Ink::Full.into());
        // In steps, so that neighbours share a colour and the terminal has less to read.
        let shade = (sum / count as f32 * 21.0).round() * 12.0;
        let dot = char::from_u32(0x2800 + bits).unwrap_or(' ');
        line.push(dot.encode_utf8(&mut [0; 4]), Ink::Shade(shade.clamp(24.0, 252.0) as u8).into());
    }
    line
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_circle_fits_every_size_and_is_dense() {
        for width in [0, 1, 13, 14, 40, 58, 117, 300] {
            for rows in [0, 6, 7, 12, 30] {
                for t in [0.0, 0.5, STILL, 13.8, 100.0] {
                    let lines = circle(width, rows, t);
                    assert!(lines.len() <= rows.min(MOST) && lines.iter().all(|l| l.width() <= width));
                }
            }
        }
        assert!(circle(58, 6, STILL).is_empty() && circle(12, 20, STILL).is_empty());

        let dots = |t: f32| -> Vec<u32> {
            let text: String = circle(80, 16, t).iter().map(Line::text).collect();
            text.chars().filter(|c| *c != ' ').map(|c| (c as u32 - 0x2800).count_ones()).collect()
        };
        let solid = dots(STILL);
        let full = solid.iter().filter(|n| **n == 8).count();
        assert!(full * 2 > solid.len(), "most cells are full: {full} of {}", solid.len());
        let dusty = dots(PERIOD - DUST / 2.0);
        assert!(dusty.iter().filter(|n| **n == 8).count() * 10 < dusty.len(), "dust is not");
        assert_eq!(circle(80, 16, 3.0), circle(80, 16, 3.0));
    }
}
