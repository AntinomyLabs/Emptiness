//! The programs of this harness for the model's commands. All of them are this one, which goes by the name it is called
//! with.

use std::fs;
use std::io;
use std::path::Path;

use crate::{edit, look, search};

type Run = fn(&[String]) -> Result<String, String>;

const ALL: [(&str, Run); 3] = [(edit::NAME, edit::run), (look::NAME, look::run), (search::NAME, search::run)];

/// The one that this process was started as.
pub fn called(name: &str) -> Option<Run> {
    ALL.iter().find(|helper| Path::new(name).ends_with(helper.0)).map(|helper| helper.1)
}

/// Puts them where commands find them: links to this program.
pub fn install(home: &Path) -> io::Result<()> {
    let program = std::env::current_exe()?;
    for (name, _) in ALL {
        let link = home.join("bin").join(name);
        if fs::read_link(&link).is_ok_and(|to| to == program) {
            continue;
        }
        fs::create_dir_all(home.join("bin"))?;
        let new = link.with_extension(std::process::id().to_string());
        std::os::unix::fs::symlink(&program, &new)?;
        fs::rename(new, link)?;
    }
    Ok(())
}
