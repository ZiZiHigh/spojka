//! Pure generation of Spojka's nftables and policy-routing rules.
//!
//! Design (see docs/ARCHITECTURE.md):
//! - Each link owns a routing table (101 = wifi, 102 = mobile) and an fwmark
//!   equal to its table number. `ip rule fwmark <table> lookup <table>` routes
//!   marked packets through that table.
//! - New connections get a connection mark (ct mark) picked by a weighted,
//!   deterministic `numgen inc` map; every packet copies ct mark into skb mark
//!   so the ip rule matches. Deterministic low-discrepancy order keeps even
//!   small batches of connections (aria2c -x4/-x8) split between both links.
//! - Packets that already carry a mark (health checks using SO_MARK) are left
//!   untouched. Health marks have their own ip rules.
//! - Incoming packets of new connections are marked by input interface so
//!   replies leave the same way.
//! - Local destinations are never marked.
//! - Until IPv6 balancing is implemented, public IPv6 output is rejected
//!   so applications fall back to IPv4.

use std::fmt;
use std::fmt::Write as _;
use std::net::Ipv4Addr;

/// Name of the nftables table managed by Spojka.
pub const NFT_TABLE: &str = "spojka";

/// `ip rule` priority for a link mark: 1000 + table (1101, 1102).
pub const LINK_RULE_PRIORITY_BASE: u32 = 1000;
/// `ip rule` priority for a health-check mark: 2000 + table (2101, 2102).
pub const HEALTH_RULE_PRIORITY_BASE: u32 = 2000;
/// Base of SO_MARK health-check marks (0x53500001, 0x53500002).
pub const HEALTH_MARK_BASE: u32 = 0x5350_0000;

/// Destinations that stay on the system routing table (main).
pub const LOCAL_V4: &[&str] = &[
    "10.0.0.0/8",
    "100.64.0.0/10",
    "127.0.0.0/8",
    "169.254.0.0/16",
    "172.16.0.0/12",
    "192.168.0.0/16",
    "224.0.0.0/4",
    "255.255.255.255",
];
pub const LOCAL_V6: &[&str] = &["::1", "fc00::/7", "fe80::/10", "ff00::/8"];

/// The two links Spojka balances between.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LinkId {
    Wifi,
    Mobile,
}

impl LinkId {
    pub const ALL: [Self; 2] = [Self::Wifi, Self::Mobile];

    /// Routing table number, also used as the packet/connection mark.
    pub const fn table(self) -> u32 {
        match self {
            Self::Wifi => 101,
            Self::Mobile => 102,
        }
    }

    pub const fn mark(self) -> u32 {
        0x100 | (self.table() - 100)
    }

    /// Mark reserved for health checks bound to this link via SO_MARK.
    pub const fn health_mark(self) -> u32 {
        HEALTH_MARK_BASE | (self.table() - 100)
    }

    pub const fn rule_priority(self) -> u32 {
        LINK_RULE_PRIORITY_BASE + self.table()
    }

    pub const fn health_rule_priority(self) -> u32 {
        HEALTH_RULE_PRIORITY_BASE + self.table()
    }

    pub const fn name(self) -> &'static str {
        match self {
            Self::Wifi => "wifi",
            Self::Mobile => "mobile",
        }
    }
}

/// IPv4 CIDR with host bits masked off.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Ipv4Net {
    network: Ipv4Addr,
    prefix: u8,
}

impl Ipv4Net {
    pub fn new(addr: Ipv4Addr, prefix: u8) -> Result<Self, PolicyError> {
        if prefix > 32 {
            return Err(PolicyError::InvalidPrefix(prefix));
        }
        let mask = if prefix == 0 {
            0
        } else {
            u32::MAX << (32 - prefix)
        };
        Ok(Self {
            network: Ipv4Addr::from(u32::from(addr) & mask),
            prefix,
        })
    }

    pub const fn addr(self) -> Ipv4Addr {
        self.network
    }

    pub const fn prefix(self) -> u8 {
        self.prefix
    }
}

impl fmt::Display for Ipv4Net {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.network, self.prefix)
    }
}

/// One active link with everything needed to build its routes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RouteLink {
    pub id: LinkId,
    pub iface: String,
    pub gateway: Ipv4Addr,
    pub subnet: Option<Ipv4Net>,
    /// Relative share of new connections (ignored when only one link is active).
    pub weight: u8,
}

/// Complete routing policy for the currently active links.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Policy {
    /// Active links, at most one per [`LinkId`].
    pub links: Vec<RouteLink>,
    /// Reject public IPv6 output (see module docs).
    pub reject_ipv6: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PolicyError {
    NoLinks,
    TooManyLinks(usize),
    DuplicateLink(LinkId),
    DuplicateIface(String),
    InvalidIface(String),
    ZeroWeights,
    InvalidPrefix(u8),
}

impl fmt::Display for PolicyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoLinks => write!(f, "at least one active link is required"),
            Self::TooManyLinks(n) => write!(f, "at most 2 links are supported, got {n}"),
            Self::DuplicateLink(id) => write!(f, "duplicate link {}", id.name()),
            Self::DuplicateIface(iface) => write!(f, "duplicate interface {iface}"),
            Self::InvalidIface(iface) => write!(f, "invalid interface name {iface:?}"),
            Self::ZeroWeights => write!(f, "both link weights are zero"),
            Self::InvalidPrefix(p) => write!(f, "invalid IPv4 prefix length {p}"),
        }
    }
}

impl std::error::Error for PolicyError {}

/// Interface names end up in nftables output, so only allow plain names.
pub fn valid_iface(iface: &str) -> bool {
    !iface.is_empty()
        && iface.len() <= 15
        && iface
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
}

impl Policy {
    /// Check invariants and return the active links in a safe order.
    pub fn validate(&self) -> Result<&[RouteLink], PolicyError> {
        let links = &self.links;
        if links.is_empty() {
            return Err(PolicyError::NoLinks);
        }
        if links.len() > 2 {
            return Err(PolicyError::TooManyLinks(links.len()));
        }
        for (i, link) in links.iter().enumerate() {
            if !valid_iface(&link.iface) {
                return Err(PolicyError::InvalidIface(link.iface.clone()));
            }
            for other in &links[i + 1..] {
                if link.id == other.id {
                    return Err(PolicyError::DuplicateLink(link.id));
                }
                if link.iface == other.iface {
                    return Err(PolicyError::DuplicateIface(link.iface.clone()));
                }
            }
        }
        if links.len() == 2 && links[0].weight == 0 && links[1].weight == 0 {
            return Err(PolicyError::ZeroWeights);
        }
        Ok(links)
    }

    /// Render the full nftables script for `nft -f -`.
    ///
    /// The leading `destroy table` makes the apply atomic and idempotent:
    /// nftables replaces the table in one netlink transaction.
    pub fn render_nft(&self) -> Result<String, PolicyError> {
        self.validate()?;
        self.render_nft_body()
    }

    /// Render nftables for only the currently healthy links.
    ///
    /// Routes and `ip rule`s are kept for all present links (so health probes
    /// can still reach a failed link); only the output marking map drops it.
    pub fn render_nft_for(&self, active: &[LinkId]) -> Result<String, PolicyError> {
        self.validate()?;
        let filtered = Policy {
            links: self
                .links
                .iter()
                .filter(|link| active.contains(&link.id))
                .cloned()
                .collect(),
            reject_ipv6: self.reject_ipv6,
        };
        filtered.validate()?;
        filtered.render_nft_body()
    }

    fn render_nft_body(&self) -> Result<String, PolicyError> {
        let links = self.validate()?;
        let mut out = String::new();

        writeln!(out, "# generated by spojka-core, do not edit").unwrap();
        writeln!(out, "destroy table inet {NFT_TABLE}").unwrap();
        writeln!(out).unwrap();
        writeln!(out, "table inet {NFT_TABLE} {{").unwrap();

        if links.len() == 2 {
            let sequence = weighted_sequence(links[0].weight, links[1].weight);
            let elements: Vec<String> = sequence
                .iter()
                .enumerate()
                .map(|(i, &first)| {
                    let id = if first { links[0].id } else { links[1].id };
                    format!("{i} : 0x{:x}", id.mark())
                })
                .collect();
            writeln!(out, "    map marks {{").unwrap();
            writeln!(out, "        type mark : mark").unwrap();
            writeln!(out, "        elements = {{ {} }}", elements.join(", ")).unwrap();
            writeln!(out, "    }}").unwrap();
            writeln!(out).unwrap();
        }

        writeln!(out, "    chain output {{").unwrap();
        writeln!(
            out,
            "        type route hook output priority mangle; policy accept;"
        )
        .unwrap();
        writeln!(out).unwrap();
        writeln!(out, "        oifname \"lo\" return").unwrap();
        writeln!(out, "        ip daddr {{ {} }} return", LOCAL_V4.join(", ")).unwrap();
        writeln!(
            out,
            "        ip6 daddr {{ {} }} return",
            LOCAL_V6.join(", ")
        )
        .unwrap();
        if self.reject_ipv6 {
            writeln!(
                out,
                "        meta nfproto ipv6 reject with icmpx type admin-prohibited"
            )
            .unwrap();
        }
        writeln!(out, "        meta mark != 0 return").unwrap();
        if links.len() == 1 {
            writeln!(
                out,
                "        ct state new ct mark set 0x{:x}",
                links[0].id.mark()
            )
            .unwrap();
        } else {
            writeln!(
                out,
                "        ct state new ct mark set numgen inc mod 100 map @marks"
            )
            .unwrap();
        }
        writeln!(out, "        meta mark set ct mark").unwrap();
        writeln!(out, "    }}").unwrap();
        writeln!(out).unwrap();

        writeln!(out, "    chain prerouting {{").unwrap();
        writeln!(
            out,
            "        type filter hook prerouting priority mangle; policy accept;"
        )
        .unwrap();
        for link in links {
            writeln!(
                out,
                "        iifname \"{}\" ct state new ct mark set 0x{:x} meta mark set 0x{:x}",
                link.iface,
                link.id.mark(),
                link.id.mark()
            )
            .unwrap();
        }
        writeln!(out, "    }}").unwrap();
        writeln!(out).unwrap();

        writeln!(out, "    chain postrouting {{").unwrap();
        writeln!(
            out,
            "        type nat hook postrouting priority srcnat; policy accept;"
        )
        .unwrap();
        for link in links {
            writeln!(
                out,
                "        oifname \"{}\" meta mark 0x{:x} masquerade",
                link.iface,
                link.id.mark()
            )
            .unwrap();
        }
        writeln!(out, "    }}").unwrap();
        writeln!(out, "}}").unwrap();

        Ok(out)
    }

    /// Argument vectors for `ip` that install all policy rules.
    pub fn ip_rule_args(&self) -> Result<Vec<Vec<String>>, PolicyError> {
        let links = self.validate()?;
        let mut out = Vec::new();
        for link in links {
            out.push(rule_add_args(
                link.id.mark(),
                link.id.table(),
                link.id.rule_priority(),
            ));
            out.push(rule_add_args(
                link.id.health_mark(),
                link.id.table(),
                link.id.health_rule_priority(),
            ));
        }
        Ok(out)
    }

    /// Argument vectors for `ip` that install all per-link routes.
    pub fn ip_route_args(&self) -> Result<Vec<Vec<String>>, PolicyError> {
        let links = self.validate()?;
        let mut out = Vec::new();
        for link in links {
            if let Some(subnet) = link.subnet {
                out.push(route_args(&[
                    "route",
                    "replace",
                    &subnet.to_string(),
                    "dev",
                    &link.iface,
                    "scope",
                    "link",
                    "table",
                    &link.id.table().to_string(),
                ]));
            }
            out.push(route_args(&[
                "route",
                "replace",
                "default",
                "via",
                &link.gateway.to_string(),
                "dev",
                &link.iface,
                "table",
                &link.id.table().to_string(),
            ]));
        }
        Ok(out)
    }
}

fn rule_add_args(mark: u32, table: u32, priority: u32) -> Vec<String> {
    vec![
        "rule".into(),
        "add".into(),
        "fwmark".into(),
        format!("0x{mark:x}"),
        "lookup".into(),
        table.to_string(),
        "priority".into(),
        priority.to_string(),
    ]
}

fn route_args(args: &[&str]) -> Vec<String> {
    args.iter().map(|s| (*s).to_string()).collect()
}

/// Share of 0..100 slots assigned to the first link according to relative
/// weights (always 1..=99 so both links stay usable).
fn weighted_split(first: u8, second: u8) -> u32 {
    let total = u32::from(first) + u32::from(second);
    let share = (u32::from(first) * 100 + total / 2) / total;
    share.clamp(1, 99)
}

/// Deterministic 100-slot sequence (true = first link) from Bresenham
/// rounding: every prefix stays within one slot of the weighted share, so
/// consecutive connections alternate instead of arriving in long runs.
fn weighted_sequence(first: u8, second: u8) -> Vec<bool> {
    let share = weighted_split(first, second);
    let mut prev = 0u32;
    (1..=100u32)
        .map(|k| {
            let cur = (k * share + 50) / 100;
            let pick_first = cur > prev;
            prev = cur;
            pick_first
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn link(id: LinkId, iface: &str, weight: u8) -> RouteLink {
        RouteLink {
            id,
            iface: iface.into(),
            gateway: "192.168.88.1".parse().unwrap(),
            subnet: Some(Ipv4Net::new("192.168.88.19".parse().unwrap(), 24).unwrap()),
            weight,
        }
    }

    fn one_link() -> Policy {
        Policy {
            links: vec![link(LinkId::Wifi, "wlan5", 50)],
            reject_ipv6: true,
        }
    }

    fn two_links(wa: u8, wb: u8) -> Policy {
        Policy {
            links: vec![
                link(LinkId::Wifi, "wlan5", wa),
                link(LinkId::Mobile, "usb0", wb),
            ],
            reject_ipv6: true,
        }
    }

    #[test]
    fn link_constants_are_stable() {
        assert_eq!(LinkId::Wifi.table(), 101);
        assert_eq!(LinkId::Mobile.table(), 102);
        assert_eq!(LinkId::Wifi.mark(), 0x101);
        assert_eq!(LinkId::Mobile.mark(), 0x102);
        assert_eq!(LinkId::Wifi.health_mark(), 0x5350_0001);
        assert_eq!(LinkId::Mobile.health_mark(), 0x5350_0002);
        assert_ne!(LinkId::Wifi.mark(), LinkId::Wifi.health_mark());
        assert_eq!(LinkId::Wifi.rule_priority(), 1101);
        assert_eq!(LinkId::Mobile.rule_priority(), 1102);
        assert_eq!(LinkId::Wifi.health_rule_priority(), 2101);
        assert_eq!(LinkId::Mobile.health_rule_priority(), 2102);
    }

    #[test]
    fn ipv4_net_masks_host_bits() {
        let net = Ipv4Net::new("192.168.88.19".parse().unwrap(), 24).unwrap();
        assert_eq!(net.to_string(), "192.168.88.0/24");
        let host = Ipv4Net::new("10.1.2.3".parse().unwrap(), 32).unwrap();
        assert_eq!(host.to_string(), "10.1.2.3/32");
        let all = Ipv4Net::new("1.2.3.4".parse().unwrap(), 0).unwrap();
        assert_eq!(all.to_string(), "0.0.0.0/0");
        assert_eq!(
            Ipv4Net::new("1.2.3.4".parse().unwrap(), 33),
            Err(PolicyError::InvalidPrefix(33))
        );
    }

    #[test]
    fn single_link_uses_constant_mark_and_no_map() {
        let nft = one_link().render_nft().unwrap();
        assert!(
            nft.starts_with("# generated by spojka-core, do not edit\ndestroy table inet spojka\n")
        );
        assert!(nft.contains("ct state new ct mark set 0x101\n"));
        assert!(!nft.contains("numgen"));
        assert!(!nft.contains("map marks"));
        assert!(
            nft.contains("iifname \"wlan5\" ct state new ct mark set 0x101 meta mark set 0x101")
        );
        assert!(nft.contains("oifname \"wlan5\" meta mark 0x101 masquerade"));
        // health check marks are never overwritten
        assert!(nft.contains("meta mark != 0 return"));
    }

    #[test]
    fn two_links_render_weighted_map() {
        let nft = two_links(50, 50).render_nft().unwrap();
        assert!(nft.contains("elements = { 0 : 0x101, 1 : 0x102, 2 : 0x101, 3 : 0x102"));
        assert!(nft.contains("ct state new ct mark set numgen inc mod 100 map @marks"));
        assert!(nft.contains("iifname \"wlan5\""));
        assert!(
            nft.contains("iifname \"usb0\" ct state new ct mark set 0x102 meta mark set 0x102")
        );
        assert!(nft.contains("oifname \"usb0\" meta mark 0x102 masquerade"));
    }

    #[test]
    fn weight_ranges_are_normalized_and_never_empty() {
        assert_eq!(weighted_split(50, 50), 50);
        assert_eq!(weighted_split(70, 30), 70);
        assert_eq!(weighted_split(1, 254), 1);
        assert_eq!(weighted_split(254, 1), 99);
        assert_eq!(weighted_split(0, 1), 1);
        assert_eq!(weighted_split(1, 0), 99);
        let nft = two_links(70, 30).render_nft().unwrap();
        assert_eq!(nft.matches(" : 0x101").count(), 70);
        assert_eq!(nft.matches(" : 0x102").count(), 30);
    }

    #[test]
    fn weighted_sequence_alternates_even_for_small_batches() {
        let even = weighted_sequence(50, 50);
        assert_eq!(even.len(), 100);
        assert_eq!(even.iter().filter(|&&first| first).count(), 50);
        // Every consecutive pair contains one connection per link.
        for pair in even.chunks(2) {
            assert_ne!(pair[0], pair[1]);
        }
        let weighted = weighted_sequence(70, 30);
        assert_eq!(weighted.iter().filter(|&&first| first).count(), 70);
        let first_ten = weighted[..10].iter().filter(|&&first| first).count();
        assert_eq!(first_ten, 7);
        // Any 8-connection batch starts balanced (4/4 or 5/3 for 70/30).
        let wifi = weighted[..8].iter().filter(|&&first| first).count();
        assert!((5..=6).contains(&wifi));
    }

    #[test]
    fn render_nft_for_drops_failed_link_but_keeps_map_for_both() {
        let policy = two_links(50, 50);
        let only_wifi = policy.render_nft_for(&[LinkId::Wifi]).unwrap();
        assert!(!only_wifi.contains("numgen"));
        assert!(!only_wifi.contains("map marks"));
        assert!(only_wifi.contains("ct state new ct mark set 0x101"));
        assert!(only_wifi.contains("oifname \"wlan5\" meta mark 0x101 masquerade"));
        assert!(!only_wifi.contains("wlan6"));
        assert_eq!(policy.render_nft_for(&[]), Err(PolicyError::NoLinks));
        assert_eq!(
            policy.render_nft_for(&[LinkId::Mobile]),
            Policy {
                links: vec![link(LinkId::Mobile, "usb0", 50)],
                reject_ipv6: true,
            }
            .render_nft()
        );
    }

    #[test]
    fn ipv6_reject_is_optional() {
        assert!(
            one_link()
                .render_nft()
                .unwrap()
                .contains("meta nfproto ipv6 reject")
        );
        let mut policy = one_link();
        policy.reject_ipv6 = false;
        assert!(!policy.render_nft().unwrap().contains("reject"));
    }

    #[test]
    fn local_destinations_are_skipped() {
        let nft = one_link().render_nft().unwrap();
        for net in ["127.0.0.0/8", "10.0.0.0/8", "192.168.0.0/16", "224.0.0.0/4"] {
            assert!(nft.contains(net));
        }
        assert!(nft.contains("oifname \"lo\" return"));
        assert!(nft.contains("fe80::/10"));
        let local_pos = nft.find("192.168.0.0/16").unwrap();
        let mark_pos = nft.find("meta mark != 0 return").unwrap();
        assert!(local_pos < mark_pos);
    }

    #[test]
    fn ip_rules_cover_link_and_health_marks() {
        let rules = two_links(50, 50).ip_rule_args().unwrap();
        assert_eq!(
            rules,
            vec![
                vec![
                    "rule", "add", "fwmark", "0x101", "lookup", "101", "priority", "1101"
                ],
                vec![
                    "rule",
                    "add",
                    "fwmark",
                    "0x53500001",
                    "lookup",
                    "101",
                    "priority",
                    "2101"
                ],
                vec![
                    "rule", "add", "fwmark", "0x102", "lookup", "102", "priority", "1102"
                ],
                vec![
                    "rule",
                    "add",
                    "fwmark",
                    "0x53500002",
                    "lookup",
                    "102",
                    "priority",
                    "2102"
                ],
            ]
            .into_iter()
            .map(|v| v.into_iter().map(String::from).collect())
            .collect::<Vec<Vec<String>>>()
        );
    }

    #[test]
    fn routes_install_subnet_and_default_in_link_table() {
        let routes = one_link().ip_route_args().unwrap();
        assert_eq!(
            routes,
            vec![
                vec![
                    "route",
                    "replace",
                    "192.168.88.0/24",
                    "dev",
                    "wlan5",
                    "scope",
                    "link",
                    "table",
                    "101"
                ],
                vec![
                    "route",
                    "replace",
                    "default",
                    "via",
                    "192.168.88.1",
                    "dev",
                    "wlan5",
                    "table",
                    "101"
                ],
            ]
            .into_iter()
            .map(|v| v.into_iter().map(String::from).collect())
            .collect::<Vec<Vec<String>>>()
        );
        let mut policy = one_link();
        policy.links[0].subnet = None;
        assert_eq!(policy.ip_route_args().unwrap().len(), 1);
    }

    #[test]
    fn validation_rejects_bad_policies() {
        let mut policy = one_link();
        policy.links.clear();
        assert_eq!(policy.render_nft(), Err(PolicyError::NoLinks));

        let mut policy = one_link();
        policy.links.push(link(LinkId::Mobile, "usb0", 50));
        policy.links.push(link(LinkId::Wifi, "usb1", 50));
        assert_eq!(policy.render_nft(), Err(PolicyError::TooManyLinks(3)));

        let mut policy = two_links(50, 50);
        policy.links[1].id = LinkId::Wifi;
        assert_eq!(
            policy.render_nft(),
            Err(PolicyError::DuplicateLink(LinkId::Wifi))
        );

        let mut policy = two_links(50, 50);
        policy.links[1].iface = "wlan5".into();
        assert_eq!(
            policy.render_nft(),
            Err(PolicyError::DuplicateIface("wlan5".into()))
        );

        let policy = two_links(0, 0);
        assert_eq!(policy.render_nft(), Err(PolicyError::ZeroWeights));

        for bad in [
            "",
            "wlan 5",
            "wlan\"5",
            "wlan5\n",
            "wlan/5",
            "aaaaaaaaaaaaaaaa",
        ] {
            let mut policy = one_link();
            policy.links[0].iface = bad.into();
            assert_eq!(
                policy.render_nft(),
                Err(PolicyError::InvalidIface(bad.into())),
                "iface {bad:?} should be rejected"
            );
            assert!(policy.ip_rule_args().is_err());
            assert!(policy.ip_route_args().is_err());
        }
    }
}
