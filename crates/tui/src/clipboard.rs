//! The clipboard of the person, also from another computer.

use std::io::{self, Write};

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

    #[test]
    fn base64_as_everyone_writes_it() {
        assert_eq!(["", "f", "fo", "foo", "空"].map(|t| base64(t.as_bytes())), ["", "Zg==", "Zm8=", "Zm9v", "56m6"]);
    }
}
