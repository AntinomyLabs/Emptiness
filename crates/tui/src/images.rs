//! Pictures for a message: from the clipboard, or from a file whose path was pasted or dropped.

use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use emptiness_core::{picture, programs};

const NONE: &str = "There is no image in the clipboard";

/// Adds the picture in the clipboard to the session. `path` is where programs are looked for.
pub fn from_clipboard(folder: &Path, path: &OsStr) -> Result<PathBuf, String> {
    // Beside the pictures, where a command cannot have left a link of that name.
    let target = folder.with_file_name(".state").join("clipboard.png");
    let found = clipboard(&target, "", path);
    // It can be a file that was copied, and not what is in it.
    let added = if is_picture(&found) { from_file(&found, folder) } else { Err(NONE.into()) };
    let _ = fs::remove_file(target);
    added
}

pub fn from_file(file: &Path, folder: &Path) -> Result<PathBuf, String> {
    picture::add(file, folder).map(|added| added.path)
}

/// The picture whose path a pasted text is, as terminals write it when a file is dropped on them.
pub fn dropped(text: &str) -> Option<PathBuf> {
    let text = text.trim();
    if text.is_empty() || text.contains('\n') {
        return None;
    }
    let bare = text.strip_prefix('\'').and_then(|t| t.strip_suffix('\'')).map(str::to_string);
    let mut escaped = false;
    let unescape = |c: &char| {
        escaped = *c == '\\' && !escaped;
        !escaped
    };
    let path = PathBuf::from(bare.unwrap_or_else(|| text.chars().filter(unescape).collect()));
    (path.is_absolute() && is_picture(&path) && path.is_file()).then_some(path)
}

fn is_picture(path: &Path) -> bool {
    let names = ["png", "jpg", "jpeg", "gif", "webp", "heic", "tiff", "bmp"];
    path.extension().is_some_and(|e| names.contains(&e.to_string_lossy().to_lowercase().as_str()))
}

/// Writes the picture in the clipboard to `target` and returns that, or the path of a file that was copied. `name` is
/// another clipboard than the one everybody uses, for the test.
#[cfg(target_os = "macos")]
fn clipboard(target: &Path, name: &str, _path: &OsStr) -> PathBuf {
    const SCRIPT: &str = "
        ObjC.import('AppKit');
        function run([target, name]) {
            const board = name ? $.NSPasteboard.pasteboardWithName(name) : $.NSPasteboard.generalPasteboard;
            const file = board.stringForType('public.file-url');
            if (!file.isNil()) return $.NSURL.URLWithString(file).path.js;
            let data = board.dataForType('public.png');
            if (data.isNil()) {
                const other = board.dataForType('public.tiff');
                if (other.isNil()) return '';
                const png = $.NSBitmapImageFileTypePNG;
                data = $.NSBitmapImageRep.imageRepWithData(other).representationUsingTypeProperties(png, $());
            }
            return data.writeToFileAtomically(target, true) ? target : '';
        }";
    let mut command = programs::start("/usr/bin/osascript");
    command.args(["-l", "JavaScript", "-e", SCRIPT]).arg(target).arg(name);
    let out = command.stdin(Stdio::null()).stderr(Stdio::null()).output();
    out.map(|out| String::from_utf8_lossy(&out.stdout).trim_end().into()).unwrap_or_default()
}

#[cfg(not(target_os = "macos"))]
fn clipboard(target: &Path, _name: &str, path: &OsStr) -> PathBuf {
    let ways: [&[&str]; 2] =
        [&["wl-paste", "--type", "image/png"], &["xclip", "-selection", "clipboard", "-t", "image/png", "-o"]];
    let read = |way: &&[&str]| {
        let mut command = programs::start(way[0]);
        command.env("PATH", path);
        let out = command.args(&way[1..]).stdin(Stdio::null()).stderr(Stdio::null()).output().ok()?;
        (!out.stdout.is_empty()).then(|| fs::write(target, out.stdout).ok())?
    };
    if ways.iter().find_map(read).is_some() { target.to_path_buf() } else { PathBuf::new() }
}

#[cfg(test)]
mod tests {
    #[cfg(target_os = "macos")]
    use std::process::Command;

    use super::*;

    fn save(file: &Path) {
        image::RgbImage::new(3, 2).save(file).unwrap();
    }

    fn folder(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("emptiness-images-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_dropped_file_becomes_a_picture_of_the_session() {
        let dir = folder("file");
        let (shot, notes) = (dir.join("my shot.PNG"), dir.join("notes.png"));
        save(&shot);
        fs::write(&notes, "only text").unwrap();
        let written = shot.display().to_string();
        assert_eq!(dropped(&format!("{} ", written.replace(' ', "\\ "))), Some(shot.clone()));
        assert_eq!(dropped(&format!("'{written}'")), Some(shot.clone()));
        assert!(
            dropped("look at /tmp/a.png").is_none() && dropped("/not/there.png").is_none() && dropped("").is_none()
        );

        let images = dir.join("images");
        assert_eq!(from_file(&shot, &images).unwrap(), images.join("1.png"));
        assert_eq!(from_file(&shot, &images).unwrap(), images.join("2.png"));
        assert!(from_file(&notes, &images).unwrap_err().contains("no PNG"));
        assert_eq!(fs::read_dir(&images).unwrap().count(), 2, "nothing is left of what cannot be sent");
    }

    /// In a clipboard of its own: the one of the person is left alone.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_picture_comes_out_of_the_clipboard() {
        let dir = folder("clipboard");
        let name = format!("emptiness-test-{}", std::process::id());
        let (shot, target) = (dir.join("shot.png"), dir.join("1.png"));
        save(&shot);
        let put = |script: &str| {
            let script = format!(
                "ObjC.import('AppKit'); function run([name, file]) {{ const board = $.NSPasteboard.pasteboardWithName(name); \
                 board.clearContents; {script} }}"
            );
            let args = ["-l", "JavaScript", "-e", &script, &name, &shot.display().to_string()];
            assert!(Command::new("/usr/bin/osascript").args(args).status().unwrap().success());
        };
        put("");
        assert_eq!(clipboard(&target, &name, OsStr::new("")), PathBuf::new());
        put("board.setDataForType($.NSData.dataWithContentsOfFile(file), 'public.png')");
        assert_eq!(clipboard(&target, &name, OsStr::new("")), target);
        assert!(image::open(&target).is_ok());
        put("board.setStringForType($.NSURL.fileURLWithPath(file).absoluteString, 'public.file-url')");
        assert_eq!(clipboard(&target, &name, OsStr::new("")), shot);
    }
}
