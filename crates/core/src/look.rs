//! `look FILE...`, a program for the model's commands: it shows images to the model.
//!
//! It puts them into the folder of the session and prints how they are named there. The harness finds the names in the
//! output and adds the images to it.

use std::path::Path;

use crate::picture;

const USAGE: &str = "usage: look IMAGE...\nThe images are shown to you with the output of this command.";

pub const NAME: &str = "look";

/// The program. Returns what it prints, or why an image cannot be shown.
pub fn run(files: &[String]) -> Result<String, String> {
    let session = std::env::var_os("EMPTINESS_SESSION");
    let folder = session.map(|dir| Path::new(&dir).join(picture::FOLDER));
    let folder = folder.ok_or("look: it only works in a command of the harness")?;
    if files.is_empty() || files[0].starts_with('-') {
        return Err(USAGE.into());
    }
    let mut lines = Vec::new();
    for file in files {
        let added = picture::add(Path::new(file), &folder).map_err(|why| format!("look: {file}: {why}"))?;
        let mut line = format!("{file}: {} {} x {}", picture::name(&added.path), added.size.0, added.size.1);
        if let Some((width, height)) = added.from {
            line += &format!(", made smaller from {width} x {height}; cut out a part to see it in full size");
        }
        lines.push(line);
    }
    Ok(lines.join("\n"))
}
