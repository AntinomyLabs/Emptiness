//! Keeps the sign-ins that came in environment variables away from commands.
//!
//! A command would inherit them. It could also ask the system for the variables this process was started with, which no
//! rule of the sandbox prevents, so they must not stay where the system looks for them.

use std::env;
use std::ffi::{CString, OsStr, OsString};
use std::os::unix::ffi::OsStrExt;

use crate::provider;

/// The variables that are set and belong to a provider: `ANTHROPIC_API_KEY`, and others that begin like it.
pub fn sign_ins() -> Vec<(OsString, OsString)> {
    let providers = provider::all();
    let owners: Vec<&str> = providers.iter().filter_map(|p| p.variable().strip_suffix("_API_KEY")).collect();
    env::vars_os().filter(|(name, _)| belongs(name, &owners)).collect()
}

fn belongs(name: &OsStr, owners: &[&str]) -> bool {
    let rest = |owner: &&str| name.as_bytes().strip_prefix(owner.as_bytes());
    owners.iter().filter_map(rest).any(|rest| rest.starts_with(b"_"))
}

/// Moves them to another place in memory and wipes the one they were in. They can be read as before in this process.
///
/// # Safety
///
/// No other thread may be running: it could be reading a variable.
pub unsafe fn hide_sign_ins() {
    for (name, value) in sign_ins() {
        let Ok(c_name) = CString::new(name.as_bytes()) else { continue };
        // SAFETY: the pointer is to the value in the block the process was given, which is writable and never freed.
        // Once the variable is removed, nothing else refers to it.
        unsafe {
            let old = libc::getenv(c_name.as_ptr());
            env::remove_var(&name);
            env::set_var(&name, &value);
            if !old.is_null() && old != libc::getenv(c_name.as_ptr()) {
                old.write_bytes(0, value.len());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn variables_belong_to_a_provider_by_how_they_begin() {
        let found = |name: &str| belongs(OsStr::new(name), &["ANTHROPIC", "AI_GATEWAY"]);
        assert!(found("ANTHROPIC_API_KEY") && found("ANTHROPIC_AUTH_TOKEN") && found("AI_GATEWAY_API_KEY"));
        assert!(!found("AI_KEY") && !found("ANTHROPICS_KEY") && !found("MY_ANTHROPIC_KEY") && !found("PATH"));
    }
}
