//! The login keychain of macOS, through the system's own `security`.
//!
//! Not through the framework: macOS ties an item to the signature of the program that made it. One built from source
//! gets a new signature with every build, and after each the person would have to type their password to let it in.

use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::programs;

/// By its full path: one found through PATH could be anything.
const PROGRAM: &str = "/usr/bin/security";
const SERVICE: &str = "emptiness";
/// The exit code when there is no such item.
const NOT_FOUND: i32 = 44;
/// `security` reads its commands in pieces of 4096 bytes.
const MAX_COMMAND: usize = 4000;
/// How much one item takes for sure, however long the names in its command are.
pub const ROOM: usize = 1400;

/// One item in a keychain.
#[derive(Debug, Clone)]
pub struct Keychain {
    file: PathBuf,
    account: String,
}

impl Keychain {
    pub fn at(file: &Path, account: &str) -> Self {
        Self { file: file.into(), account: account.into() }
    }

    /// The person's own. `None` on other systems, and where HOME is not theirs, as in a test.
    pub fn login(account: &str) -> Option<Self> {
        let home = PathBuf::from(std::env::var_os("HOME")?);
        let file = home.join("Library/Keychains/login.keychain-db");
        (cfg!(target_os = "macos") && file.exists()).then(|| Self::at(&file, account))
    }

    /// Another item of the same person.
    pub fn beside(&self, name: &str) -> Self {
        Self { account: format!("{} {name}", self.account), ..self.clone() }
    }

    pub fn read(&self) -> io::Result<Option<String>> {
        let out = self.command("find-generic-password").arg("-w").arg(&self.file).output()?;
        match out.status.code() {
            Some(0) => decode(&out.stdout).map(Some).ok_or_else(|| io::Error::other("the Keychain item is not valid")),
            Some(NOT_FOUND) => Ok(None),
            _ => Err(io::Error::other(format!(
                "the Keychain did not answer: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            ))),
        }
    }

    /// The text goes through a pipe: the arguments of a program can be seen by every other.
    pub fn write(&self, text: &str) -> io::Result<()> {
        let hex: String = text.bytes().map(|b| format!("{b:02x}")).collect();
        let (account, file) = (quoted(&self.account), quoted(&self.file.display().to_string()));
        let line = format!("add-generic-password -U -s {SERVICE} -a {account} -l Emptiness -w {hex} {file}\n");
        if line.len() > MAX_COMMAND {
            return Err(io::Error::other("too much to keep in the Keychain"));
        }
        // Its messages can quote the text, so they are not read.
        let (quiet, quieter) = (Stdio::null(), Stdio::null());
        let mut child =
            programs::start(PROGRAM).arg("-i").stdin(Stdio::piped()).stdout(quiet).stderr(quieter).spawn()?;
        child.stdin.take().expect("it was piped").write_all(line.as_bytes())?;
        child.wait()?;
        match self.read()? {
            Some(kept) if kept == text => Ok(()),
            _ => Err(io::Error::other("the Keychain did not take it; it may be locked")),
        }
    }

    pub fn remove(&self) -> io::Result<()> {
        let out = self.command("delete-generic-password").arg(&self.file).output()?;
        match out.status.code() {
            Some(0 | NOT_FOUND) => Ok(()),
            _ => Err(io::Error::other("the Keychain did not let go of it; it may be locked")),
        }
    }

    fn command(&self, what: &str) -> Command {
        let mut command = programs::start(PROGRAM);
        command.args([what, "-s", SERVICE, "-a", &self.account]);
        command
    }
}

fn quoted(text: &str) -> String {
    format!("\"{}\"", text.replace('\\', "\\\\").replace('"', "\\\""))
}

fn decode(hex: &[u8]) -> Option<String> {
    let digits = hex.trim_ascii();
    let byte = |pair: &[u8]| u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok();
    let bytes: Option<Vec<u8>> = digits.chunks(2).map(byte).collect();
    String::from_utf8(bytes?).ok()
}
