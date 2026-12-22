//! Which ports on this computer commands may connect to: those where a server of theirs can be.
//!
//! What other programs listen on stays closed: a proxy leads to the network, a database or a debugger to the person's
//! things. The system's sandbox has no reliable way to open all ports except some, as about half of the exceptions do
//! nothing. So each port is allowed by itself, and only as long as nobody uses it. A list of all of them would take
//! seconds for every command.

use std::collections::BTreeSet;
use std::net::TcpListener;
use std::ops::RangeInclusive;

use crate::programs;

/// The ports the system gives to servers that leave the choice to it, one after the other.
const GIVEN_OUT: RangeInclusive<u16> = 49152..=65535;
/// How many of those are allowed: the next ones, which a command and what it starts will get.
const NEXT: usize = 1000;
/// Where servers listen while they are developed, if nothing else is said.
const USUAL: [RangeInclusive<u16>; 14] = [
    1234..=1234,
    1313..=1313,
    3000..=3049,
    4000..=4049,
    4173..=4200,
    4321..=4321,
    5000..=5049,
    5173..=5199,
    6006..=6006,
    8000..=8099,
    8443..=8443,
    8787..=8787,
    8888..=8888,
    9000..=9049,
];

/// The ports for `command`: those it names, and others where its servers are likely to be. `own` processes are what
/// earlier commands left running.
pub fn for_command(command: &str, own: &[i32]) -> Vec<u16> {
    let named = numbers(command).filter(|port| *port >= 1024);
    let next = TcpListener::bind("127.0.0.1:0").and_then(|l| l.local_addr()).map(|a| a.port()).into_iter();
    let next = next.flat_map(|first| (first..=u16::MAX).chain(GIVEN_OUT).take(NEXT));
    let likely: BTreeSet<u16> = USUAL.into_iter().flatten().chain(next).chain(named).collect();
    likely.into_iter().filter(|port| is_free(*port)).chain(listening(own)).collect()
}

/// The numbers in a text that could be ports.
pub fn numbers(text: &str) -> impl Iterator<Item = u16> {
    text.split(|c: char| !c.is_ascii_digit()).filter_map(|n| n.parse().ok())
}

/// The ports these processes listen on.
fn listening(processes: &[i32]) -> Vec<u16> {
    if processes.is_empty() {
        return Vec::new();
    }
    let ids: Vec<String> = processes.iter().map(i32::to_string).collect();
    let mut lsof = programs::start("/usr/sbin/lsof");
    let out = lsof.args(["-nP", "-a", "-iTCP", "-sTCP:LISTEN", "-Fn", "-p", &ids.join(",")]).output();
    let text = out.map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default();
    text.lines().filter_map(|l| l.strip_prefix('n')?.rsplit(':').next()?.parse().ok()).collect()
}

/// Whether no program uses a port. The system does not say, not even through `netstat`, which lists nothing for a
/// program like this one. But it gives no port out twice, so the port is bound for a moment, which nobody notices.
fn is_free(port: u16) -> bool {
    // SAFETY: structures of numbers, for which zero is a value like any other. As an address it stands for all.
    let (mut v4, mut v6): (libc::sockaddr_in, libc::sockaddr_in6) = unsafe { std::mem::zeroed() };
    (v4.sin_family, v4.sin_port) = (libc::AF_INET as _, port.to_be());
    (v6.sin6_family, v6.sin6_port) = (libc::AF_INET6 as _, port.to_be());
    binds(libc::AF_INET, &v4) && binds(libc::AF_INET6, &v6)
}

/// Whether a socket can have this address. Not through the standard library, which asks for addresses to be shared.
fn binds<T>(family: i32, address: &T) -> bool {
    // SAFETY: plain system calls, with the size of what they are given. The socket is closed before this returns.
    unsafe {
        let socket = libc::socket(family, libc::SOCK_STREAM, 0);
        if socket < 0 {
            // Where there is no IPv6, nothing listens on it.
            return std::io::Error::last_os_error().raw_os_error() == Some(libc::EAFNOSUPPORT);
        }
        if family == libc::AF_INET6 {
            let on: i32 = 1;
            libc::setsockopt(socket, libc::IPPROTO_IPV6, libc::IPV6_V6ONLY, (&raw const on).cast(), 4);
        }
        let bound = libc::bind(socket, (&raw const *address).cast(), size_of::<T>() as u32) == 0;
        libc::close(socket);
        bound
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Mutex, PoisonError};

    use super::*;

    /// Looking whether a port is free takes it for a moment, so the tests do that one after the other.
    static ONE: Mutex<()> = Mutex::new(());

    #[test]
    fn a_port_in_use_is_never_allowed() {
        let _one = ONE.lock().unwrap_or_else(PoisonError::into_inner);
        let hosts = ["127.0.0.1", "0.0.0.0", "[::1]", "[::]"];
        let others = hosts.map(|host| TcpListener::bind(format!("{host}:0")).unwrap());
        let ports = others.each_ref().map(|l| l.local_addr().unwrap().port());
        let allowed = for_command(&format!("curl localhost:{} localhost:22 localhost:23456", ports[0]), &[]);
        assert!(ports.iter().all(|port| !allowed.contains(port)), "{ports:?}");
        assert!(allowed.contains(&23456) && !allowed.contains(&22));
        assert!(allowed.len() > NEXT && allowed.len() < 1500, "{}", allowed.len());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn the_next_servers_are_allowed() {
        let _one = ONE.lock().unwrap_or_else(PoisonError::into_inner);
        let allowed = for_command("", &[]);
        let next: Vec<TcpListener> = (0..20).map(|_| TcpListener::bind("[::]:0").unwrap()).collect();
        assert!(next.iter().all(|l| allowed.contains(&l.local_addr().unwrap().port())));
    }
}
