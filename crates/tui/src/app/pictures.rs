//! The images among what is printed.

use std::cell::RefCell;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};
use std::time::{Duration, Instant};

use super::App;
use super::entry::Entry;
use crate::files::expand;
use crate::line::{INDENT, Line, Picture, Thumbnail};
use crate::motion;
use crate::thumbnail::Place;

/// A wait that is shorter is not worth a word.
const NOTICED: Duration = Duration::from_millis(100);

impl<W: Write> App<W> {
    /// Makes the images of all that is about to be printed, side by side. One after the other, a long session would take
    /// seconds to open. If it can be noticed all the same, it says how far that is.
    pub fn fetch_images(&mut self) {
        let pending = std::mem::take(&mut self.pending);
        let mut files: Vec<PathBuf> =
            pending.iter().flat_map(Entry::images).filter_map(|named| self.file(&named)).collect();
        files.sort();
        files.dedup();
        let (since, place) = (Instant::now(), self.place());
        let images = Thumbnail::all(&files, &place, |done| {
            if since.elapsed() >= NOTICED && self.last_draw.elapsed() >= motion::FRAME {
                self.fetching = Some((since, format!("{done} / {} IMAGES", files.len())));
                let _ = self.draw(); // a terminal that is gone is noticed at the next drawing
            }
        });
        let there = files.into_iter().zip(images).map(|(file, image)| (file, image.map(Rc::new)));
        (self.fetched, self.fetching) = (there.collect(), None);
        (self.pending, self.dirty) = (pending, true);
    }

    /// Puts the images in their places. Those that were `made` before stay, if they still fit: it takes long to read one,
    /// and the file may have another in it by now.
    pub(super) fn with_images(&self, lines: Vec<Line>, made: &RefCell<Vec<Weak<Thumbnail>>>) -> Vec<Line> {
        let fits = |image: &Rc<Thumbnail>| image.columns + 2 * INDENT <= self.width;
        let mut before = made.take().into_iter();
        let rows = |line: Line| match line.picture() {
            Some(Picture::In(file)) => {
                let same = before.next().and_then(|image| image.upgrade()).filter(fits);
                let image = same.or_else(|| self.image(file));
                made.borrow_mut().push(image.as_ref().map(Rc::downgrade).unwrap_or_default());
                image.map(Thumbnail::lines).unwrap_or_default()
            }
            _ => vec![line],
        };
        lines.into_iter().flat_map(rows).collect()
    }

    fn image(&self, named: &Path) -> Option<Rc<Thumbnail>> {
        let file = self.file(named)?;
        match self.fetched.get(&file) {
            Some(fetched) => fetched.clone(),
            None => Thumbnail::of(&file, &self.place()).map(Rc::new),
        }
    }

    /// The file that the model or the person named. Nothing is fetched from anywhere.
    fn file(&self, named: &Path) -> Option<PathBuf> {
        let name = named.to_str()?.trim_start_matches("file://").replace("%20", " ");
        Some(expand(&name, &self.agent.cwd))
    }

    /// Where images go.
    fn place(&self) -> Place {
        let size = crossterm::terminal::window_size().ok().filter(|s| s.columns > 0 && s.rows > 0);
        let character = size.map(|s| (u32::from(s.width / s.columns), u32::from(s.height / s.rows)));
        let (ground, sharp) = (self.screen.theme.ground(), self.screen.graphics.is_some());
        Place { columns: self.width, rows: self.height, character, ground, sharp }
    }
}
