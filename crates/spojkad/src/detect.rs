//! System observation: interfaces, addresses, gateways, USB drivers and
//! netlink change events, plus TCP health probes bound to a link.

use std::collections::BTreeMap;
use std::ffi::CStr;
use std::io;
use std::net::{Ipv4Addr, SocketAddr};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::time::{Duration, Instant};

use spojka_core::detect::Observed;
use spojka_core::rules::{Ipv4Net, RouteLink};
use tokio::io::unix::AsyncFd;
use tokio::net::TcpSocket;

/// Health targets from the assignment. A link is healthy if either connects.
pub const HEALTH_TARGETS: [SocketAddr; 2] = [
    SocketAddr::new(std::net::IpAddr::V4(Ipv4Addr::new(1, 1, 1, 1)), 443),
    SocketAddr::new(std::net::IpAddr::V4(Ipv4Addr::new(8, 8, 8, 8)), 443),
];

fn prefix_from_netmask(mask: u32) -> u8 {
    mask.count_ones() as u8
}

fn read_ipv4_addrs() -> BTreeMap<String, Observed> {
    let mut map: BTreeMap<String, Observed> = BTreeMap::new();
    unsafe {
        let mut list: *mut libc::ifaddrs = std::ptr::null_mut();
        if libc::getifaddrs(&mut list) != 0 {
            return map;
        }
        let mut cur = list;
        while !cur.is_null() {
            let ifa = &*cur;
            if !ifa.ifa_addr.is_null() && i32::from((*ifa.ifa_addr).sa_family) == libc::AF_INET {
                let flags = ifa.ifa_flags;
                let loopback = flags & (libc::IFF_LOOPBACK as u32) != 0;
                let up = flags & (libc::IFF_UP as u32) != 0;
                if !loopback && up && !ifa.ifa_name.is_null() {
                    let name = CStr::from_ptr(ifa.ifa_name).to_string_lossy().into_owned();
                    let sin = &*(ifa.ifa_addr as *const libc::sockaddr_in);
                    let addr = Ipv4Addr::from(u32::from_be(sin.sin_addr.s_addr));
                    let prefix = if ifa.ifa_netmask.is_null() {
                        32
                    } else {
                        let mask = &*(ifa.ifa_netmask as *const libc::sockaddr_in);
                        prefix_from_netmask(u32::from_be(mask.sin_addr.s_addr))
                    };
                    if let Ok(net) = Ipv4Net::new(addr, prefix) {
                        map.entry(name.clone())
                            .or_insert_with(|| Observed {
                                iface: name,
                                ..Default::default()
                            })
                            .addr = Some(net);
                    }
                }
            }
            cur = ifa.ifa_next;
        }
        libc::freeifaddrs(list);
    }
    map
}

fn read_main_gateways() -> BTreeMap<String, (Ipv4Addr, u32)> {
    let mut out: BTreeMap<String, (Ipv4Addr, u32)> = BTreeMap::new();
    let Ok(text) = std::fs::read_to_string("/proc/net/route") else {
        return out;
    };
    for line in text.lines().skip(1) {
        let fields: Vec<&str> = line.split_whitespace().collect();
        if fields.len() < 8 {
            continue;
        }
        let (iface, dest, gw, flags, metric, mask) = (
            fields[0], fields[1], fields[2], fields[3], fields[6], fields[7],
        );
        let Ok(flags) = u32::from_str_radix(flags, 16) else {
            continue;
        };
        // RTF_UP (0x1) | RTF_GATEWAY (0x2), default route in main table.
        if dest != "00000000" || mask != "00000000" || flags & 0x3 != 0x3 {
            continue;
        }
        let Ok(gw_raw) = u32::from_str_radix(gw, 16) else {
            continue;
        };
        let Ok(metric) = metric.parse::<u32>() else {
            continue;
        };
        let gateway = Ipv4Addr::from(gw_raw.swap_bytes());
        match out.get(iface) {
            Some((_, old)) if *old <= metric => {}
            _ => {
                out.insert(iface.to_string(), (gateway, metric));
            }
        }
    }
    out
}

fn read_driver(iface: &str) -> Option<String> {
    let path = format!("/sys/class/net/{iface}/device/driver");
    let link = std::fs::read_link(path).ok()?;
    link.file_name()
        .map(|name| name.to_string_lossy().into_owned())
}

/// Snapshot of the current network namespace (before iwd enrichment).
pub fn scan_observed() -> Vec<Observed> {
    let mut map = read_ipv4_addrs();
    let gateways = read_main_gateways();
    for (iface, observed) in &mut map {
        observed.driver = read_driver(iface);
        if let Some((gateway, _)) = gateways.get(iface) {
            observed.gateway = Some(*gateway);
        }
    }
    map.into_values().collect()
}

/// Add iwd's view (managed interfaces and connected SSID).
pub fn apply_iwd(observed: &mut [Observed], stations: &[(String, Option<String>)]) {
    for (iface, ssid) in stations {
        if let Some(observed) = observed.iter_mut().find(|o| o.iface == *iface) {
            observed.iwd_managed = true;
            observed.ssid = ssid.clone();
        }
    }
}

async fn probe_target(link: &RouteLink, target: SocketAddr, timeout: Duration) -> Option<u32> {
    let fut = async {
        let socket = TcpSocket::new_v4().ok()?;
        socket.bind_device(Some(link.iface.as_bytes())).ok()?;
        let mark: u32 = link.id.health_mark();
        let rc = unsafe {
            libc::setsockopt(
                socket.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_MARK,
                (&mark as *const u32).cast(),
                std::mem::size_of::<u32>() as libc::socklen_t,
            )
        };
        if rc != 0 {
            return None;
        }
        let started = Instant::now();
        let stream = socket.connect(target).await.ok()?;
        let ms = started.elapsed().as_millis().min(u32::MAX as u128) as u32;
        drop(stream);
        Some(ms)
    };
    tokio::time::timeout(timeout, fut).await.ok().flatten()
}

/// Healthy when at least one of the two TCP targets accepts a connection;
/// returns the faster successful connect time in milliseconds.
pub async fn probe_link(link: &RouteLink, timeout: Duration) -> Option<u32> {
    let (a, b) = tokio::join!(
        probe_target(link, HEALTH_TARGETS[0], timeout),
        probe_target(link, HEALTH_TARGETS[1], timeout)
    );
    match (a, b) {
        (Some(x), Some(y)) => Some(x.min(y)),
        (Some(x), None) | (None, Some(x)) => Some(x),
        (None, None) => None,
    }
}

/// Netlink route socket subscribed to link, IPv4 address and IPv4 route
/// multicast groups. Any event means "rescan links".
pub struct NetlinkWatcher {
    fd: AsyncFd<OwnedFd>,
}

impl NetlinkWatcher {
    pub fn new() -> Option<Self> {
        unsafe {
            let fd = libc::socket(
                libc::AF_NETLINK,
                libc::SOCK_RAW | libc::SOCK_CLOEXEC | libc::SOCK_NONBLOCK,
                libc::NETLINK_ROUTE,
            );
            if fd < 0 {
                return None;
            }
            let mut addr: libc::sockaddr_nl = std::mem::zeroed();
            addr.nl_family = libc::AF_NETLINK as u16;
            addr.nl_groups = (libc::RTMGRP_LINK
                | libc::RTMGRP_IPV4_IFADDR
                | libc::RTMGRP_IPV4_ROUTE
                | libc::RTMGRP_IPV4_RULE) as u32;
            let rc = libc::bind(
                fd,
                (&addr as *const libc::sockaddr_nl).cast(),
                std::mem::size_of::<libc::sockaddr_nl>() as libc::socklen_t,
            );
            if rc != 0 {
                libc::close(fd);
                return None;
            }
            let owned = OwnedFd::from_raw_fd(fd);
            AsyncFd::register(owned).ok().map(|fd| Self { fd })
        }
    }

    /// Wait until at least one netlink message arrives, then drain the socket.
    pub async fn changed(&self) -> io::Result<()> {
        loop {
            let mut guard = self.fd.readable().await?;
            let result = guard.try_io(|inner| {
                let raw = inner.get_ref().as_raw_fd();
                let mut buf = [0u8; 8192];
                let mut got = false;
                loop {
                    let n = unsafe {
                        libc::recv(raw, buf.as_mut_ptr().cast(), buf.len(), libc::MSG_DONTWAIT)
                    };
                    if n > 0 {
                        got = true;
                        continue;
                    }
                    if n == 0 {
                        break;
                    }
                    let err = io::Error::last_os_error();
                    if err.kind() == io::ErrorKind::WouldBlock {
                        break;
                    }
                    return Err(err);
                }
                if got {
                    Ok(())
                } else {
                    Err(io::Error::from(io::ErrorKind::WouldBlock))
                }
            });
            match result {
                Ok(Ok(())) => return Ok(()),
                Ok(Err(err)) => return Err(err),
                Err(_would_block) => continue,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn netmask_prefix() {
        assert_eq!(prefix_from_netmask(0xffff_ff00), 24);
        assert_eq!(prefix_from_netmask(0xffff_ffff), 32);
        assert_eq!(prefix_from_netmask(0), 0);
    }

    #[test]
    fn gateway_hex_is_little_endian() {
        let raw = u32::from_str_radix("0101A8C0", 16).unwrap();
        assert_eq!(
            Ipv4Addr::from(raw.swap_bytes()),
            Ipv4Addr::new(192, 168, 1, 1)
        );
    }
}
