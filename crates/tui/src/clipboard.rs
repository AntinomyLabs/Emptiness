//! The clipboard of the person, also from another computer.

use std::io::{self, Write};

use emptiness_core::picture::base64;

pub fn copy(text: &str) -> io::Result<()> {
    // From another computer only the terminal can reach the clipboard of the person.
    if cfg!(target_os = "macos") && std::env::var_os("SSH_CONNECTION").is_none() {
        let mut child = std::process::Command::new("/usr/bin/pbcopy")
            .env("LC_CTYPE", "UTF-8")
            .stdin(std::process::Stdio::piped())
            .spawn()?;
        child.stdin.take().expect("it was asked for").write_all(text.as_bytes())?;
        return child.wait().map(drop);
    }
    write!(io::stdout(), "\x1b]52;c;{}\x07", base64(text.as_bytes()))?;
    io::stdout().flush()
}
