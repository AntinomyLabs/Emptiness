//! Which ports on this computer commands may connect to: those where a server of theirs can be.
//!
//! What other programs listen on stays closed: a proxy leads to the network, a database or a debugger to the person's
//! things. The system's sandbox has no reliable way to open all ports except some, as about half of the exceptions do
//! nothing. So each port is allowed by itself, and only as long as nobody uses it. A list of all of them would take
//! seconds for every command.

use std::collections::BTreeSet;
use std::io;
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
    ANY.iter().all(|address| binds(address, port, false)) || is_kept_back(port)
}

/// Whether only the system still holds a port. It does for half a minute after a server that had connections, but gives
/// it to the next one that is ready to share, as servers are. That fails only if a program has the very same address, so
/// each one of this computer has to be tried.
fn is_kept_back(port: u16) -> bool {
    addresses().is_ok_and(|own| ANY.iter().chain(&own).all(|address| binds(address, port, true)))
}

/// An address without a port. One of IPv6 can hold for a single network, which has a number.
#[derive(Debug, Clone, Copy)]
enum Address {
    V4(libc::in_addr),
    V6(libc::in6_addr, u32),
}

/// These stand for all addresses.
const ANY: [Address; 2] =
    [Address::V4(libc::in_addr { s_addr: 0 }), Address::V6(libc::in6_addr { s6_addr: [0; 16] }, 0)];

/// The addresses of this computer.
fn addresses() -> io::Result<Vec<Address>> {
    let (mut first, mut found) = (std::ptr::null_mut(), Vec::new());
    // SAFETY: the system makes a list, whose addresses are what their family says, and which is given back at the end.
    unsafe {
        if libc::getifaddrs(&mut first) != 0 {
            return Err(io::Error::last_os_error());
        }
        let mut next = first;
        while let Some(entry) = next.as_ref() {
            match entry.ifa_addr.as_ref().map(|address| i32::from(address.sa_family)) {
                Some(libc::AF_INET) => {
                    found.push(Address::V4(entry.ifa_addr.cast::<libc::sockaddr_in>().read_unaligned().sin_addr));
                }
                Some(libc::AF_INET6) => {
                    let address = entry.ifa_addr.cast::<libc::sockaddr_in6>().read_unaligned();
                    found.push(Address::V6(address.sin6_addr, address.sin6_scope_id));
                }
                _ => {}
            }
            next = entry.ifa_next;
        }
        libc::freeifaddrs(first);
    }
    Ok(found)
}

/// Whether a socket can have this address and port, if it is ready to `share` them or not. The standard library always
/// is, and would listen as well.
fn binds(address: &Address, port: u16, share: bool) -> bool {
    // SAFETY: structures of numbers, for which zero is a value like any other.
    let (mut v4, mut v6): (libc::sockaddr_in, libc::sockaddr_in6) = unsafe { std::mem::zeroed() };
    let (family, place, size) = match *address {
        Address::V4(ip) => {
            (v4.sin_family, v4.sin_port, v4.sin_addr) = (libc::AF_INET as _, port.to_be(), ip);
            (libc::AF_INET, (&raw const v4).cast(), size_of_val(&v4))
        }
        Address::V6(ip, network) => {
            (v6.sin6_family, v6.sin6_port, v6.sin6_addr) = (libc::AF_INET6 as _, port.to_be(), ip);
            v6.sin6_scope_id = network;
            (libc::AF_INET6, (&raw const v6).cast(), size_of_val(&v6))
        }
    };
    // SAFETY: plain system calls, with the size of what they are given. The socket is closed before this returns.
    unsafe {
        let socket = libc::socket(family, libc::SOCK_STREAM, 0);
        if socket < 0 {
            // Where there is no IPv6, nothing listens on it.
            return io::Error::last_os_error().raw_os_error() == Some(libc::EAFNOSUPPORT);
        }
        let on: i32 = 1;
        let turn_on = |level, option| libc::setsockopt(socket, level, option, (&raw const on).cast(), 4);
        if family == libc::AF_INET6 {
            turn_on(libc::IPPROTO_IPV6, libc::IPV6_V6ONLY);
        }
        if share {
            turn_on(libc::SOL_SOCKET, libc::SO_REUSEADDR);
        }
        let bound = libc::bind(socket, place, size as u32) == 0;
        libc::close(socket);
        bound
    }
}

#[cfg(test)]
mod tests {
    use std::io::Read;
    use std::net::{Ipv4Addr, SocketAddr, SocketAddrV6, TcpStream};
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

    /// A server that had a connection and has ended. Returns its port.
    fn ended_server(host: &str) -> u16 {
        let server = TcpListener::bind(format!("{host}:0")).unwrap();
        let place = server.local_addr().unwrap();
        let mut client = TcpStream::connect(place).unwrap();
        // Whoever ends a connection first is the one for whom the system keeps the port.
        drop(server.accept().unwrap());
        client.read_to_end(&mut Vec::new()).unwrap();
        place.port()
    }

    #[test]
    fn the_port_of_a_server_that_has_just_ended_is_allowed() {
        let _one = ONE.lock().unwrap_or_else(PoisonError::into_inner);
        for host in ["127.0.0.1", "[::1]"] {
            let port = ended_server(host);
            assert!(!ANY.iter().all(|address| binds(address, port, false)), "the system still keeps it");
            assert!(for_command(&format!("serve --port {port}"), &[]).contains(&port), "{host}");
            let _next = TcpListener::bind(format!("{host}:{port}")).unwrap();
            assert!(!for_command(&format!("curl localhost:{port}"), &[]).contains(&port), "another program has it now");
        }
    }

    #[test]
    fn a_server_is_found_at_each_address_of_this_computer() {
        let _one = ONE.lock().unwrap_or_else(PoisonError::into_inner);
        let own = addresses().unwrap();
        assert!(own.len() > 1, "{own:?}");
        for address in own {
            let place: SocketAddr = match address {
                Address::V4(ip) => (Ipv4Addr::from(ip.s_addr.to_ne_bytes()), 0).into(),
                Address::V6(ip, network) => SocketAddrV6::new(ip.s6_addr.into(), 0, 0, network).into(),
            };
            let server = TcpListener::bind(place).unwrap();
            assert!(!is_free(server.local_addr().unwrap().port()), "{place}");
        }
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
