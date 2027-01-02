//! Where a main switchboard finds this machine: only what was seen to lead here, never a guess from its name.

use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use nix::net::if_::InterfaceFlags;

use super::wire::{Address, DEFAULT_PORT};
use crate::net;

/// IP addresses shown at most, next to a name.
const MOST: usize = 2;
const MDNS: (Ipv4Addr, u16) = (Ipv4Addr::new(224, 0, 0, 251), 5353);
const MDNS_WAIT: Duration = Duration::from_millis(700);

/// Addresses that only make sense on the network this computer is on.
pub fn on_local_network(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(ip) => ip.is_private() || ip.is_link_local(),
        IpAddr::V6(ip) => ip.is_unicast_link_local() || ip.is_unique_local(),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Interface {
    name: String,
    ip: IpAddr,
    /// Wi-Fi and Ethernet, other than a VPN.
    broadcast: bool,
}

/// Networks that exist only inside this computer.
fn is_virtual(name: &str) -> bool {
    let inside = [
        "docker", "br-", "veth", "virbr", "bridge", "vmnet", "vnet", "lxc", "lxd", "podman", "cni",
    ];
    inside.iter().any(|start| name.starts_with(start))
}

fn interfaces() -> std::io::Result<Vec<Interface>> {
    let all = nix::ifaddrs::getifaddrs()?;
    let up = InterfaceFlags::IFF_UP;
    Ok(all
        .filter(|i| i.flags.contains(up) && !i.flags.contains(InterfaceFlags::IFF_LOOPBACK))
        .filter_map(|i| {
            let address = i.address?;
            let v4 = address.as_sockaddr_in().map(|a| a.ip().into());
            Some(Interface {
                ip: v4.or_else(|| address.as_sockaddr_in6().map(|a| a.ip().into()))?,
                broadcast: i.flags.contains(InterfaceFlags::IFF_BROADCAST),
                name: i.interface_name,
            })
        })
        .collect())
}

/// The address this computer has towards the rest of the world. Nothing is sent.
fn outward() -> Option<IpAddr> {
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).ok()?;
    socket.connect((Ipv4Addr::new(192, 0, 2, 1), 9)).ok()?;
    Some(socket.local_addr().ok()?.ip())
}

/// Those another computer can use, the likeliest first. `v6` when this machine listens there too.
fn usable(interfaces: &[Interface], outward: Option<IpAddr>, v6: bool) -> Vec<IpAddr> {
    let real = || interfaces.iter().filter(|i| !is_virtual(&i.name));
    let v4 = |i: &&Interface| matches!(i.ip, IpAddr::V4(ip) if !ip.is_link_local());
    let global = |i: &&Interface| matches!(i.ip, IpAddr::V6(ip) if !ip.is_unicast_link_local());
    let mut found: Vec<IpAddr> = real()
        .filter(v4)
        .filter(|i| i.broadcast)
        .map(|i| i.ip)
        .collect();
    if found.is_empty() {
        found = real().filter(v4).map(|i| i.ip).collect();
    }
    if found.is_empty() && v6 {
        found = real().filter(global).map(|i| i.ip).collect();
    }
    found.sort_by_key(|ip| Some(*ip) != outward);
    found.truncate(MOST);
    found
}

/// The name Bonjour answers to, which is not always the host name.
fn bonjour_name() -> Option<String> {
    let asked = Command::new("/usr/sbin/scutil")
        .args(["--get", "LocalHostName"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    let name = String::from_utf8(asked.stdout).ok()?;
    let name = name.trim();
    (asked.status.success() && !name.is_empty()).then(|| format!("{name}.local"))
}

/// A question for the IPv4 address of `name`, as RFC 6762 has one who does not serve names ask it.
fn question(id: u16, name: &str) -> Option<Vec<u8>> {
    let mut packet = Vec::from(id.to_be_bytes());
    packet.extend([0, 0, 0, 1, 0, 0, 0, 0, 0, 0]);
    for label in name.split('.') {
        let length = u8::try_from(label.len())
            .ok()
            .filter(|n| (1..64).contains(n))?;
        packet.push(length);
        packet.extend(label.as_bytes());
    }
    packet.extend([0, 0, 1, 0, 1]);
    Some(packet)
}

/// The IPv4 addresses in an answer to the question `id`.
fn answers(id: u16, packet: &[u8]) -> Option<Vec<Ipv4Addr>> {
    let number = |at: usize| {
        let bytes = packet.get(at..at + 2)?;
        Some(u16::from_be_bytes(bytes.try_into().ok()?))
    };
    // To the end of a name, which may point to an earlier one.
    let after_name = |mut at: usize| loop {
        match *packet.get(at)? {
            0 => return Some(at + 1),
            n if n >= 0xc0 => return Some(at + 2),
            n => at += usize::from(n) + 1,
        }
    };
    if number(0)? != id || packet.get(2)? & 0x80 == 0 {
        return None;
    }
    let mut at = 12;
    for _ in 0..number(4)? {
        at = after_name(at)? + 4;
    }
    let mut found = Vec::new();
    for _ in 0..number(6)? {
        at = after_name(at)?;
        let (kind, length) = (number(at)?, usize::from(number(at + 8)?));
        let data = packet.get(at + 10..at + 10 + length)?;
        if let (1, Ok(ip)) = (kind, <[u8; 4]>::try_from(data)) {
            found.push(ip.into());
        }
        at += 10 + length;
    }
    Some(found)
}

/// Whether other computers find this one by `name`: whoever serves `.local` names here answers with an address
/// that is its own. A service that keeps quiet to its own computer counts as none.
fn is_served(name: &str) -> bool {
    let ask = || {
        let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).ok()?;
        let id = u16::from_be_bytes(super::pair::random().ok()?);
        let own = net::own_addresses().ok()?;
        socket.send_to(&question(id, name)?, MDNS).ok()?;
        let until = Instant::now() + MDNS_WAIT;
        let mut packet = [0; 1500];
        loop {
            let left = until.checked_duration_since(Instant::now())?;
            socket
                .set_read_timeout(Some(left.max(Duration::from_millis(1))))
                .ok()?;
            let (length, _) = socket.recv_from(&mut packet).ok()?;
            let found = answers(id, &packet[..length]).unwrap_or_default();
            if let Some(ip) = found.first() {
                return Some(own.contains(&IpAddr::V4(*ip)));
            }
        }
    };
    ask().unwrap_or(false)
}

fn local_name() -> Option<String> {
    if cfg!(target_os = "macos") {
        return bonjour_name();
    }
    let uname = rustix::system::uname();
    let host = uname.nodename().to_str().ok()?.split('.').next()?;
    let name = format!("{host}.local");
    is_served(&name).then_some(name)
}

/// What to type on the other machine, the best first and without the port; empty when nothing leads here. Takes
/// up to a second.
pub fn hosts(configured: Option<&str>, listen: IpAddr) -> Vec<String> {
    if let Some(address) = configured {
        return vec![address.to_owned()];
    }
    if !listen.is_unspecified() {
        return vec![listen.to_string()];
    }
    let found = interfaces().unwrap_or_default();
    let ips = usable(&found, outward(), listen.is_ipv6());
    // A name needs a network just as well.
    let name = (!ips.is_empty()).then(local_name).flatten();
    name.into_iter()
        .chain(ips.iter().map(IpAddr::to_string))
        .collect()
}

/// The same with the port, unless that is the usual one or the config says another.
pub fn with_port(host: &str, listen: SocketAddr) -> String {
    match Address::parse(host) {
        Some(address) if address.port == DEFAULT_PORT && !host.ends_with(":8788") => Address {
            port: listen.port(),
            ..address
        }
        .to_string(),
        _ => host.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const EVERYWHERE: IpAddr = IpAddr::V4(Ipv4Addr::UNSPECIFIED);

    fn interface(name: &str, ip: &str, broadcast: bool) -> Interface {
        Interface {
            name: name.into(),
            ip: ip.parse().unwrap(),
            broadcast,
        }
    }

    fn ips(all: &[&str]) -> Vec<IpAddr> {
        all.iter().map(|ip| ip.parse().unwrap()).collect()
    }

    #[test]
    fn shows_what_another_computer_can_use() {
        let mut all = vec![
            interface("docker0", "172.17.0.1", true),
            interface("utun4", "100.64.0.7", false),
            interface("en5", "169.254.1.2", true),
            interface("en0", "fe80::1", true),
            interface("en0", "2001:db8::7", true),
        ];
        let out = Some("192.0.2.7".parse().unwrap());
        assert_eq!(usable(&all, out, true), ips(&["100.64.0.7"]));
        assert_eq!(usable(&all[2..], out, true), ips(&["2001:db8::7"]));
        assert!(usable(&all[2..], out, false).is_empty());
        all.push(interface("en1", "198.51.100.7", true));
        all.push(interface("en0", "192.0.2.7", true));
        all.push(interface("en9", "203.0.113.7", true));
        assert_eq!(usable(&all, out, true), ips(&["192.0.2.7", "198.51.100.7"]));
    }

    #[test]
    fn the_address_shown_is_one_that_answers() {
        let at = |text: &str| text.parse::<SocketAddr>().unwrap();
        assert_eq!(
            hosts(Some("mini.example.com"), EVERYWHERE),
            ["mini.example.com"]
        );
        assert_eq!(hosts(None, at("127.0.0.1:1").ip()), ["127.0.0.1"]);
        assert_eq!(hosts(None, at("[::1]:1").ip()), ["::1"]);
        for (host, listen, shown) in [
            ("mini.local", "0.0.0.0:8788", "mini.local"),
            ("mini.local", "0.0.0.0:8790", "mini.local:8790"),
            // A tunnel may lead here, so what the config says counts.
            (
                "mini.example.com:443",
                "127.0.0.1:8790",
                "mini.example.com:443",
            ),
            ("mini.local:8788", "0.0.0.0:8790", "mini.local:8788"),
            ("192.0.2.7", "0.0.0.0:8790", "192.0.2.7:8790"),
            ("2001:db8::7", "[::]:8790", "[2001:db8::7]:8790"),
            ("127.0.0.1", "127.0.0.1:8788", "127.0.0.1"),
        ] {
            assert_eq!(with_port(host, at(listen)), shown);
        }
        // Whatever this computer has: only its own addresses and a name that is really served.
        let own = net::own_addresses().unwrap();
        for host in hosts(None, EVERYWHERE) {
            match host.parse::<IpAddr>() {
                Ok(ip) => assert!(own.contains(&ip), "{host}"),
                Err(_) => assert!(host.ends_with(".local"), "{host}"),
            }
        }
    }

    #[test]
    fn reads_an_answer_of_a_name_service() {
        let asked = question(7, "mini.local").unwrap();
        assert!(question(7, "mini..local").is_none());
        assert_eq!(answers(7, &asked), None, "a question is no answer");
        let mut answer = asked.clone();
        answer[2] = 0x84;
        answer[7] = 2;
        // Another kind of record first, then the address; both names point to the one in the question.
        answer.extend([0xc0, 12, 0, 16, 0, 1, 0, 0, 0, 10, 0, 2, 1, b'x']);
        answer.extend([0xc0, 12, 0, 1, 0, 1, 0, 0, 0, 10, 0, 4, 192, 0, 2, 7]);
        let ip = Ipv4Addr::new(192, 0, 2, 7);
        assert_eq!(answers(7, &answer), Some(vec![ip]));
        assert_eq!(answers(8, &answer), None);
        for end in 0..answer.len() {
            assert_ne!(answers(7, &answer[..end]), Some(vec![ip]));
        }
    }
}
