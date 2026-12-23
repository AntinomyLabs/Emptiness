//! Pictures, in what the person says and in what the model looks at.
//!
//! A picture is a file in the folder of the session, where commands can work with it too. A text names it: so it comes
//! along wherever the text goes, be it the queue, the history or another turn. The context holds only where it is, as
//! `{"type": "image", "path": ...}`. How a service wants to have it is up to its provider.

use std::fs;
use std::io::{self, Cursor};
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use image::{DynamicImage, ImageFormat};
use serde_json::{Value, json};

use crate::programs;

const BEGIN: &str = "[image ";
/// Where a session keeps them.
pub const FOLDER: &str = "images";
/// Longer sides than this are made shorter. The services would do it themselves or refuse the picture when there are
/// many, and everything would still be sent.
const MOST_PIXELS: u32 = 2000;
/// The largest file that is sent. Every provider takes one of this size.
const MOST_BYTES: usize = 3_500_000;
/// The largest file that is read at all.
const MOST_READ: u64 = 100_000_000;

/// One that is ready to be sent.
pub struct Picture {
    pub media_type: &'static str,
    /// In base64.
    pub data: String,
}

/// One that was added to a session.
pub struct Added {
    pub path: PathBuf,
    pub size: (u32, u32),
    /// The size of the original, when it was larger.
    pub from: Option<(u32, u32)>,
}

/// How a message names a picture.
pub fn name(path: &Path) -> String {
    format!("{BEGIN}{}]", path.display())
}

/// Cuts a text at the pictures it names: each piece, and the picture after it.
pub fn split(text: &str) -> Vec<(&str, Option<PathBuf>)> {
    let mut pieces = Vec::new();
    let mut start = 0;
    for (at, _) in text.match_indices(BEGIN) {
        let after = &text[at + BEGIN.len()..];
        // Anything else in brackets is only text, and so is a name whose end was cut off before the next one.
        let whole = |(path, _): &(&str, &str)| path.starts_with('/') && !path.contains(BEGIN);
        if let Some((path, next)) = after.split_once(']').filter(whole) {
            pieces.push((&text[start..at], Some(PathBuf::from(path))));
            start = text.len() - next.len();
        }
    }
    pieces.push((&text[start..], None));
    pieces
}

pub fn named_in(text: &str) -> Vec<PathBuf> {
    split(text).into_iter().filter_map(|piece| piece.1).collect()
}

/// What a picture is called where a person reads it.
pub fn label(path: &Path) -> String {
    format!("[Image {}]", path.file_stem().unwrap_or_default().to_string_lossy())
}

/// A text with its pictures called that.
pub fn shown(text: &str) -> String {
    let piece =
        |(text, path): &(&str, Option<PathBuf>)| text.to_string() + &path.as_deref().map_or(String::new(), label);
    split(text).iter().map(piece).collect()
}

/// A picture in the context.
pub fn block(path: &Path) -> Value {
    json!({"type": "image", "path": path})
}

/// The pictures a message of the person names. Only those in the folder of a session count: what is found there under
/// such a name is there because someone added it.
pub fn blocks(text: &str, sessions: &Path) -> Vec<Value> {
    let kept = |p: &PathBuf| p.starts_with(sessions) && p.parent().is_some_and(|dir| dir.ends_with(FOLDER));
    named_in(text).iter().filter(|p| kept(p) && p.is_file()).map(|p| block(p)).collect()
}

/// The pictures a command added to `folder`: those its output names, without those that were there before. The output can
/// have any name in it, such as one from a web page, and that file is nobody's business.
pub fn added(output: &str, folder: &Path, before: &[PathBuf]) -> Vec<PathBuf> {
    let is_file = |p: &PathBuf| fs::symlink_metadata(p).is_ok_and(|file| file.is_file());
    let mut paths = named_in(output);
    paths.retain(|p| p.parent() == Some(folder) && !before.contains(p) && is_file(p));
    paths
}

/// The bytes of a picture, wherever its path is from: a device or a pipe would never end.
pub fn read(file: &Path) -> io::Result<Vec<u8>> {
    let about = fs::metadata(file)?;
    match (about.is_file(), about.len() <= MOST_READ) {
        (true, true) => fs::read(file),
        (true, false) => Err(io::Error::other("This file is too large")),
        (false, _) => Err(io::Error::other("This is not a file")),
    }
}

/// Gets a picture of the context ready to be sent. `None` when it is gone, or is none.
pub fn load(path: &Path) -> Option<Picture> {
    let bytes = read(path).ok()?;
    let media_type = image::guess_format(&bytes).ok().filter(|f| SENT.contains(f))?.to_mime_type();
    Some(Picture { media_type, data: base64(&bytes) })
}

/// What every provider takes as it is.
const SENT: [ImageFormat; 4] = [ImageFormat::Png, ImageFormat::Jpeg, ImageFormat::Gif, ImageFormat::WebP];

/// Copies a picture into a folder under the next free number, in a form that can be sent.
pub fn add(file: &Path, folder: &Path) -> Result<Added, String> {
    let failed = |e: io::Error| e.to_string();
    let mut bytes = read(file).map_err(failed)?;
    let known = |bytes: &[u8]| image::guess_format(bytes).ok().filter(|f| SENT.contains(f));
    if known(&bytes).is_none() {
        bytes = converted(file, folder).ok_or("This is no PNG, JPEG, GIF or WebP image")?;
    }
    let mut format = known(&bytes).unwrap_or(ImageFormat::Png);
    let picture = decode(&bytes).ok_or("This image cannot be read")?;
    let from = (picture.width(), picture.height());
    let mut size = from;
    if from.0.max(from.1) > MOST_PIXELS || bytes.len() > MOST_BYTES {
        let smaller = picture.thumbnail(MOST_PIXELS.min(from.0), MOST_PIXELS.min(from.1));
        size = (smaller.width(), smaller.height());
        (bytes, format) = encode(&smaller, format).ok_or("This image could not be made smaller")?;
    }
    let extension = format.extensions_str()[0];
    let path = next(folder, extension).map_err(failed)?;
    fs::write(&path, bytes).map_err(failed)?;
    Ok(Added { path, size, from: (size != from).then_some(from) })
}

/// The picture, the way up it is meant to be seen.
pub fn decode(bytes: &[u8]) -> Option<DynamicImage> {
    let reader = image::ImageReader::new(Cursor::new(bytes)).with_guessed_format().ok()?;
    let mut decoder = reader.into_decoder().ok()?;
    // A few bytes can claim to be a picture that no memory holds.
    image::Limits::default().reserve(image::ImageDecoder::total_bytes(&decoder)).ok()?;
    let turn = image::ImageDecoder::orientation(&mut decoder).ok();
    let mut picture = DynamicImage::from_decoder(decoder).ok()?;
    turn.into_iter().for_each(|turn| picture.apply_orientation(turn));
    Some(picture)
}

/// A PNG keeps text sharp. What is too large as one becomes a JPEG.
fn encode(picture: &DynamicImage, format: ImageFormat) -> Option<(Vec<u8>, ImageFormat)> {
    let ways = [(ImageFormat::Png, format != ImageFormat::Jpeg), (ImageFormat::Jpeg, true)];
    ways.iter().filter(|way| way.1).find_map(|&(format, _)| {
        let mut bytes = Vec::new();
        let picture = if format == ImageFormat::Jpeg { &picture.to_rgb8().into() } else { picture };
        picture.write_to(&mut Cursor::new(&mut bytes), format).ok()?;
        (bytes.len() <= MOST_BYTES).then_some((bytes, format))
    })
}

/// A kind of picture that only the system knows, such as the HEIC of a phone.
fn converted(file: &Path, folder: &Path) -> Option<Vec<u8>> {
    if cfg!(not(target_os = "macos")) {
        return None;
    }
    // As a PNG a photo would be many times as large.
    let is_photo = file.extension().is_some_and(|e| e.eq_ignore_ascii_case("heic"));
    // Where a command can write it could have left a link of that name, to be written through outside the sandbox. A
    // command that converts one itself can write nowhere else.
    let name = format!("emptiness-image-{}", std::process::id());
    let closed = private(folder, &name);
    let target = if fs::write(&closed, []).is_ok() { closed } else { std::env::temp_dir().join(name) };
    let mut sips = programs::start("/usr/bin/sips");
    sips.args(["-s", "format", if is_photo { "jpeg" } else { "png" }]).arg(file).arg("--out").arg(&target);
    let done = sips.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status();
    let bytes = fs::read(&target).ok().filter(|_| done.is_ok_and(|status| status.success()));
    let _ = fs::remove_file(target);
    // In the sandbox it can end well with half an image.
    bytes.filter(|bytes| decode(bytes).is_some())
}

/// A file beside the pictures in `folder`, where a command cannot have left a link of that name.
pub fn private(folder: &Path, name: &str) -> PathBuf {
    folder.with_file_name(".state").join(name)
}

/// The next free number in the folder, whatever kind of picture has the others.
fn next(folder: &Path, extension: &str) -> io::Result<PathBuf> {
    fs::DirBuilder::new().recursive(true).mode(0o700).create(folder)?;
    let last = in_folder(folder).iter().filter_map(|p| p.file_stem()?.to_str()?.parse::<u32>().ok()).max();
    Ok(folder.join(format!("{}.{extension}", last.unwrap_or(0) + 1)))
}

pub fn in_folder(folder: &Path) -> Vec<PathBuf> {
    fs::read_dir(folder).into_iter().flatten().flatten().map(|f| f.path()).collect()
}

pub fn base64(bytes: &[u8]) -> String {
    const SIGNS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let group = |three: &[u8]| {
        let n = (0..3).fold(0, |n, i| n << 8 | u32::from(three.get(i).copied().unwrap_or(0)));
        let sign = |i: usize| if i > three.len() { '=' } else { SIGNS[(n >> (18 - 6 * i)) as usize & 63] as char };
        [sign(0), sign(1), sign(2), sign(3)]
    };
    bytes.chunks(3).flat_map(group).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("emptiness-picture-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn base64_as_everyone_writes_it() {
        assert_eq!(["", "f", "fo", "foo", "空"].map(|t| base64(t.as_bytes())), ["", "Zg==", "Zm8=", "Zm9v", "56m6"]);
    }

    #[test]
    fn only_pictures_of_sessions_are_shown() {
        let sessions = folder("named");
        let images = sessions.join("s1").join(FOLDER);
        fs::create_dir_all(&images).unwrap();
        let (mine, gone, elsewhere) = (images.join("1.png"), images.join("2.png"), sessions.join("s1/3.png"));
        fs::write(&mine, "").unwrap();
        fs::write(&elsewhere, "").unwrap();

        let said = format!("a[0] {} b {} {} [image of a cat]", name(&mine), name(&gone), name(&elsewhere));
        assert_eq!(blocks(&said, &sessions), [block(&mine)]);
        assert_eq!(shown(&said), "a[0] [Image 1] b [Image 2] [Image 3] [image of a cat]");
        assert_eq!((named_in(&said).len(), named_in("see [image of a cat]").len()), (3, 0));
        let said = format!("the [image of a cat] and the [image {}", name(&mine));
        assert_eq!(
            (blocks(&said, &sessions), shown(&said)),
            (vec![block(&mine)], "the [image of a cat] and the [image [Image 1]".into())
        );
        let cut_off = format!("see [image /tmp/1.p\nand {}", name(&mine));
        assert_eq!((named_in(&cut_off), shown(&cut_off)), (vec![mine], "see [image /tmp/1.p\nand [Image 1]".into()));
    }

    #[test]
    fn a_command_shows_only_what_it_added() {
        let dir = folder("added");
        let (old, new, link) = (dir.join("1.png"), dir.join("2.png"), dir.join("3.png"));
        let elsewhere = std::env::temp_dir().join(format!("emptiness-elsewhere-{}.png", std::process::id()));
        [&old, &new, &elsewhere].iter().for_each(|file| fs::write(file, "").unwrap());
        std::os::unix::fs::symlink(&elsewhere, &link).unwrap();
        let output = [&old, &new, &link, &elsewhere, &dir.join("4.png")].map(|file| name(file)).join("\n");
        assert_eq!(added(&output, &dir, std::slice::from_ref(&old)), [new]);
    }

    #[test]
    fn what_never_ends_is_not_read() {
        assert!(read(Path::new("/dev/zero")).is_err() && read(&std::env::temp_dir()).is_err());
        assert!(load(Path::new("/dev/zero")).is_none());
        // A PNG of 100,000 x 2,147,483,647 pixels, by its own account.
        let huge =
            b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR\0\x01\x86\xa0\x7f\xff\xff\xff\x08\x06\0\0\0\xe9\x81\x2e\x6e\0\0\0\x08IDAT";
        assert!(decode(huge).is_none());
    }

    #[test]
    fn a_picture_is_kept_in_a_form_that_can_be_sent() {
        let dir = folder("add");
        let (large, small, text) = (dir.join("large.png"), dir.join("small.jpg"), dir.join("text.png"));
        DynamicImage::new_rgba8(4000, 1000).save(&large).unwrap();
        DynamicImage::new_rgb8(30, 20).save(&small).unwrap();
        fs::write(&text, "only text").unwrap();

        let images = dir.join(FOLDER);
        let first = add(&large, &images).unwrap();
        assert_eq!((first.path, first.size, first.from), (images.join("1.png"), (2000, 500), Some((4000, 1000))));
        let second = add(&small, &images).unwrap();
        assert_eq!((&second.path, second.size, second.from), (&images.join("2.jpg"), (30, 20), None));
        assert_eq!(fs::read(&second.path).unwrap(), fs::read(&small).unwrap(), "what fits stays as it is");
        assert!(add(&text, &images).err().unwrap().contains("no PNG"));
        assert_eq!(in_folder(&images).len(), 2);

        let sent = load(&second.path).unwrap();
        assert_eq!((sent.media_type, sent.data), ("image/jpeg", base64(&fs::read(&small).unwrap())));
        assert!(load(&text).is_none() && load(&images.join("9.png")).is_none());
    }
}
