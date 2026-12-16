//! Address management of the container networks, as Docker's default IPAM driver does it: every
//! network has a subnet (given or taken from the default pools), a gateway, and each running
//! container gets an address from it.

use std::fmt;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

/// A subnet, or an address with its prefix length.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cidr {
    pub addr: IpAddr,
    pub prefix: u8,
}

fn bits(a: IpAddr) -> u128 {
    match a {
        IpAddr::V4(a) => u128::from(u32::from(a)),
        IpAddr::V6(a) => u128::from(a),
    }
}

impl Cidr {
    pub fn parse(s: &str) -> Option<Cidr> {
        let (a, p) = s.split_once('/')?;
        let addr: IpAddr = a.parse().ok()?;
        let prefix: u8 = p.parse().ok()?;
        (prefix <= if addr.is_ipv4() { 32 } else { 128 }).then_some(Cidr { addr, prefix })
    }

    fn width(self) -> u32 {
        if self.addr.is_ipv4() { 32 } else { 128 }
    }

    /// The host bits.
    fn host_mask(self) -> u128 {
        let n = self.width() - u32::from(self.prefix);
        1u128.checked_shl(n).map_or(u128::MAX, |x| x - 1)
    }

    fn base(self) -> u128 {
        bits(self.addr) & !self.host_mask()
    }

    fn of(self, value: u128) -> IpAddr {
        if self.addr.is_ipv4() {
            IpAddr::V4(Ipv4Addr::from(value as u32))
        } else {
            IpAddr::V6(Ipv6Addr::from(value))
        }
    }

    pub fn contains(self, a: IpAddr) -> bool {
        a.is_ipv4() == self.addr.is_ipv4() && bits(a) & !self.host_mask() == self.base()
    }

    pub fn overlaps(self, other: Cidr) -> bool {
        self.contains(other.of(other.base())) || other.contains(self.of(self.base()))
    }

    /// The network's own address.
    pub fn network(self) -> IpAddr {
        self.of(self.base())
    }

    /// The first host address: the gateway, unless another is given.
    pub fn first(self) -> IpAddr {
        self.of(self.base() + 1)
    }

    /// The lowest host address not in `used`: neither the network's own address nor, for
    /// IPv4, the broadcast one.
    pub fn free(self, used: &[IpAddr]) -> Option<IpAddr> {
        let last = self.base() | self.host_mask();
        let last = if self.addr.is_ipv4() {
            last.saturating_sub(1)
        } else {
            last
        };
        // There are at most `used.len()` taken addresses to skip.
        (self.base() + 1..=last)
            .take(used.len() + 1)
            .map(|v| self.of(v))
            .find(|a| !used.contains(a))
    }
}

impl fmt::Display for Cidr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.addr, self.prefix)
    }
}

/// The subnet of the default bridge network.
pub const BRIDGE: &str = "172.17.0.0/16";

/// The first of Docker's default pools (`172.17-31/16`, then `192.168.0.0/20`s) that overlaps
/// no subnet in `used`.
pub fn pool(used: &[Cidr]) -> Option<Cidr> {
    let wide = (18..=31).map(|b| (Ipv4Addr::new(172, b, 0, 0), 16));
    let narrow = (0..16).map(|n| (Ipv4Addr::new(192, 168, n * 16, 0), 20));
    wide.chain(narrow)
        .map(|(a, prefix)| Cidr {
            addr: IpAddr::V4(a),
            prefix,
        })
        .find(|c| !used.iter().any(|u| u.overlaps(*c)))
}

/// A unique local /64 for a network that asks for IPv6 without giving a subnet.
pub fn ula(seed: u64) -> Cidr {
    let s = seed.to_be_bytes();
    let a = Ipv6Addr::from([
        0xfd, s[0], s[1], s[2], s[3], s[4], s[5], s[6], 0, 0, 0, 0, 0, 0, 0, 0,
    ]);
    Cidr {
        addr: IpAddr::V6(a),
        prefix: 64,
    }
}

/// The link-local address an interface with this MAC has.
pub fn link_local(mac: [u8; 6]) -> Ipv6Addr {
    Ipv6Addr::from([
        0xfe,
        0x80,
        0,
        0,
        0,
        0,
        0,
        0,
        mac[0] ^ 2,
        mac[1],
        mac[2],
        0xff,
        0xfe,
        mac[3],
        mac[4],
        mac[5],
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn c(s: &str) -> Cidr {
        Cidr::parse(s).expect("subnet")
    }

    #[test]
    fn subnets() {
        assert!(c("172.18.0.0/16").contains("172.18.9.1".parse().unwrap()));
        assert!(!c("172.18.0.0/16").contains("172.19.0.1".parse().unwrap()));
        assert!(c("10.0.0.0/8").overlaps(c("10.5.0.0/24")));
        assert_eq!(c("10.5.0.0/30").first().to_string(), "10.5.0.1");
        let used = ["10.5.0.1".parse().unwrap()];
        assert_eq!(
            c("10.5.0.0/30").free(&used).unwrap().to_string(),
            "10.5.0.2"
        );
        let full = ["10.5.0.1".parse().unwrap(), "10.5.0.2".parse().unwrap()];
        assert_eq!(c("10.5.0.0/30").free(&full), None);
        assert_eq!(c("fd00::/64").free(&[]).unwrap().to_string(), "fd00::1");
        assert_eq!(pool(&[]).unwrap().to_string(), "172.18.0.0/16");
        assert_eq!(
            pool(&[c("172.18.0.0/16")]).unwrap().to_string(),
            "172.19.0.0/16"
        );
        assert!(Cidr::parse("10.0.0.0/33").is_none());
    }
}
