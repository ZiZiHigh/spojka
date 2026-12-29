//! Parser for Spojka's simple `key = value` config file.
//!
//! A link block can be either:
//! - static: `*_iface` + `*_gateway` (optionally `*_subnet`), or
//! - auto-detected: `*_iface` and/or `*_ssid`; gateway and subnet are read
//!   from the running system (iwd D-Bus + netlink/routes).
//!
//! `mobile_*` may omit the interface entirely: USB tethering (driver name)
//! and hotspot SSID / iPhone 172.20.10.0/28 are detected automatically.

use std::fmt;
use std::net::Ipv4Addr;

use crate::rules::{Ipv4Net, LinkId, Policy, PolicyError, RouteLink, valid_iface};

pub const DEFAULT_WEIGHT: u8 = 50;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkConfig {
    pub iface: Option<String>,
    pub gateway: Option<Ipv4Addr>,
    pub subnet: Option<Ipv4Net>,
    pub weight: u8,
    pub ssid: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Config {
    pub wifi: Option<LinkConfig>,
    pub mobile: Option<LinkConfig>,
    pub reject_ipv6: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigError {
    Parse { line: usize, message: String },
    UnknownKey { line: usize, key: String },
    DuplicateKey { line: usize, key: String },
    Pair { detail: &'static str },
    Policy(PolicyError),
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Parse { line, message } => write!(f, "line {line}: {message}"),
            Self::UnknownKey { line, key } => write!(f, "line {line}: unknown key {key:?}"),
            Self::DuplicateKey { line, key } => write!(f, "line {line}: duplicate key {key:?}"),
            Self::Pair { detail } => write!(f, "{detail}"),
            Self::Policy(err) => write!(f, "{err}"),
        }
    }
}

impl std::error::Error for ConfigError {}

impl From<PolicyError> for ConfigError {
    fn from(err: PolicyError) -> Self {
        Self::Policy(err)
    }
}

fn parse_err(line: usize, message: impl Into<String>) -> ConfigError {
    ConfigError::Parse {
        line,
        message: message.into(),
    }
}

fn parse_cidr(line: usize, value: &str) -> Result<Ipv4Net, ConfigError> {
    let (addr, prefix) = value.split_once('/').ok_or_else(|| {
        parse_err(
            line,
            format!("invalid subnet {value:?}, expected a.b.c.d/n"),
        )
    })?;
    let addr: Ipv4Addr = addr
        .parse()
        .map_err(|_| parse_err(line, format!("invalid subnet address in {value:?}")))?;
    let prefix: u8 = prefix
        .parse()
        .map_err(|_| parse_err(line, format!("invalid prefix length in {value:?}")))?;
    Ipv4Net::new(addr, prefix).map_err(ConfigError::Policy)
}

#[derive(Default)]
struct RawLink {
    iface: Option<String>,
    gateway: Option<Ipv4Addr>,
    subnet: Option<Ipv4Net>,
    weight: Option<u8>,
    ssid: Option<String>,
}

impl RawLink {
    fn into_config(
        self,
        name: &'static str,
        allow_driver_only: bool,
    ) -> Result<Option<LinkConfig>, ConfigError> {
        if self.iface.is_none() && self.ssid.is_none() {
            if self.gateway.is_some() || self.subnet.is_some() {
                return Err(ConfigError::Pair { detail: name });
            }
            if self.weight.is_some() {
                // `mobile_weight = N` alone enables driver/subnet auto-detection
                // (USB tethering, iPhone subnet); Wi-Fi still needs an identity.
                if allow_driver_only {
                    return Ok(Some(LinkConfig {
                        iface: None,
                        gateway: None,
                        subnet: None,
                        weight: self.weight.unwrap_or(DEFAULT_WEIGHT),
                        ssid: None,
                    }));
                }
                return Err(ConfigError::Pair { detail: name });
            }
            return Ok(None);
        }
        if self.gateway.is_some() && self.iface.is_none() {
            return Err(ConfigError::Pair {
                detail: "gateway set without interface",
            });
        }
        if self.subnet.is_some() && self.iface.is_none() {
            return Err(ConfigError::Pair {
                detail: "subnet set without interface",
            });
        }
        if let Some(iface) = &self.iface
            && !valid_iface(iface)
        {
            return Err(ConfigError::Policy(PolicyError::InvalidIface(
                iface.clone(),
            )));
        }
        Ok(Some(LinkConfig {
            iface: self.iface,
            gateway: self.gateway,
            subnet: self.subnet,
            weight: self.weight.unwrap_or(DEFAULT_WEIGHT),
            ssid: self.ssid,
        }))
    }
}

impl Config {
    pub fn parse(text: &str) -> Result<Self, ConfigError> {
        let mut wifi = RawLink::default();
        let mut mobile = RawLink::default();
        let mut reject_ipv6: Option<bool> = None;
        let mut seen: Vec<String> = Vec::new();

        for (idx, raw) in text.lines().enumerate() {
            let line_no = idx + 1;
            let stripped = raw.split('#').next().unwrap_or("").trim();
            if stripped.is_empty() {
                continue;
            }
            let (key, value) = stripped
                .split_once('=')
                .ok_or_else(|| parse_err(line_no, "expected key = value"))?;
            let key = key.trim();
            let value = value.trim();
            if key.is_empty() || value.is_empty() {
                return Err(parse_err(line_no, "empty key or value"));
            }
            if seen.iter().any(|k| k == key) {
                return Err(ConfigError::DuplicateKey {
                    line: line_no,
                    key: key.to_string(),
                });
            }
            seen.push(key.to_string());

            let link = match key {
                k if k.starts_with("wifi_") => Some((&mut wifi, "wifi")),
                k if k.starts_with("mobile_") => Some((&mut mobile, "mobile")),
                _ => None,
            };

            if let Some((link, prefix)) = link {
                match &key[prefix.len() + 1..] {
                    "iface" => link.iface = Some(value.to_string()),
                    "gateway" => {
                        let gw: Ipv4Addr = value.parse().map_err(|_| {
                            parse_err(line_no, format!("invalid IPv4 gateway {value:?}"))
                        })?;
                        link.gateway = Some(gw);
                    }
                    "subnet" => link.subnet = Some(parse_cidr(line_no, value)?),
                    "weight" => {
                        let w: u8 = value
                            .parse()
                            .map_err(|_| parse_err(line_no, format!("invalid weight {value:?}")))?;
                        link.weight = Some(w);
                    }
                    "ssid" => link.ssid = Some(value.to_string()),
                    _ => {
                        return Err(ConfigError::UnknownKey {
                            line: line_no,
                            key: key.to_string(),
                        });
                    }
                }
            } else if key == "reject_ipv6" {
                let flag = match value {
                    "true" => true,
                    "false" => false,
                    _ => return Err(parse_err(line_no, "reject_ipv6 must be true or false")),
                };
                reject_ipv6 = Some(flag);
            } else {
                return Err(ConfigError::UnknownKey {
                    line: line_no,
                    key: key.to_string(),
                });
            }
        }

        let wifi = wifi.into_config("wifi settings set without interface or ssid", false)?;
        let mobile = mobile.into_config("mobile settings set without interface or ssid", true)?;
        let config = Self {
            wifi,
            mobile,
            reject_ipv6: reject_ipv6.unwrap_or(true),
        };
        let policy = config.to_policy();
        if policy.links.is_empty() {
            if config.wifi.is_none() && config.mobile.is_none() {
                policy.validate()?;
            }
        } else {
            policy.validate()?;
        }
        Ok(config)
    }

    /// Policy built only from links that have static iface+gateway.
    /// Auto-detected links are resolved by the daemon at runtime.
    pub fn to_policy(&self) -> Policy {
        let mut links = Vec::new();
        let mut push = |id: LinkId, link: &Option<LinkConfig>| {
            if let Some(link) = link
                && let (Some(iface), Some(gateway)) = (&link.iface, link.gateway)
            {
                links.push(RouteLink {
                    id,
                    iface: iface.clone(),
                    gateway,
                    subnet: link.subnet,
                    weight: link.weight,
                });
            }
        };
        push(LinkId::Wifi, &self.wifi);
        push(LinkId::Mobile, &self.mobile);
        Policy {
            links,
            reject_ipv6: self.reject_ipv6,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "\
# Spojka config
wifi_iface = wlan5
wifi_gateway = 192.168.88.1
wifi_subnet = 192.168.88.19/24
wifi_weight = 70

mobile_iface = usb0   # mobil
mobile_gateway = 192.168.42.129
mobile_subnet = 192.168.42.100/24

reject_ipv6 = false
";

    #[test]
    fn parses_full_config() {
        let config = Config::parse(SAMPLE).unwrap();
        let wifi = config.wifi.as_ref().unwrap();
        assert_eq!(wifi.iface.as_deref(), Some("wlan5"));
        assert_eq!(
            wifi.gateway,
            Some("192.168.88.1".parse::<Ipv4Addr>().unwrap())
        );
        assert_eq!(wifi.subnet.unwrap().to_string(), "192.168.88.0/24");
        assert_eq!(wifi.weight, 70);
        let mobile = config.mobile.as_ref().unwrap();
        assert_eq!(mobile.iface.as_deref(), Some("usb0"));
        assert_eq!(mobile.weight, DEFAULT_WEIGHT);
        assert!(!config.reject_ipv6);

        let policy = config.to_policy();
        assert_eq!(policy.links.len(), 2);
        assert_eq!(policy.links[0].id, LinkId::Wifi);
        assert_eq!(policy.links[1].id, LinkId::Mobile);
        assert!(!policy.reject_ipv6);
        assert!(policy.render_nft().is_ok());
    }

    #[test]
    fn parses_auto_detected_links() {
        let config = Config::parse(
            "wifi_iface = wlan5\nwifi_ssid = Domaci\nwifi_weight = 70\n\
             mobile_ssid = Mobilni\n",
        )
        .unwrap();
        let wifi = config.wifi.as_ref().unwrap();
        assert_eq!(wifi.iface.as_deref(), Some("wlan5"));
        assert_eq!(wifi.gateway, None);
        assert_eq!(wifi.ssid.as_deref(), Some("Domaci"));
        let mobile = config.mobile.as_ref().unwrap();
        assert_eq!(mobile.iface, None);
        assert_eq!(mobile.ssid.as_deref(), Some("Mobilni"));
        assert_eq!(mobile.weight, DEFAULT_WEIGHT);
        // No static link, but auto-detected blocks are valid.
        assert!(config.to_policy().links.is_empty());
    }

    #[test]
    fn static_and_auto_blocks_can_be_mixed() {
        let config = Config::parse(
            "wifi_iface = wlan5\nwifi_gateway = 192.168.88.1\n\
             mobile_iface = wlan6\n",
        )
        .unwrap();
        assert_eq!(config.to_policy().links.len(), 1);
        assert_eq!(config.to_policy().links[0].id, LinkId::Wifi);
        assert!(config.mobile.as_ref().unwrap().gateway.is_none());
    }

    #[test]
    fn rejects_bad_configs() {
        assert_eq!(
            Config::parse("bogus = 1\n"),
            Err(ConfigError::UnknownKey {
                line: 1,
                key: "bogus".into()
            })
        );
        assert_eq!(
            Config::parse("wifi_iface = wlan5\nwifi_iface = wlan6\n"),
            Err(ConfigError::DuplicateKey {
                line: 2,
                key: "wifi_iface".into()
            })
        );
        assert!(matches!(
            Config::parse("wifi_gateway = 1.2.3.4\n"),
            Err(ConfigError::Pair { .. })
        ));
        assert!(matches!(
            Config::parse("mobile_gateway = 1.2.3.4\n"),
            Err(ConfigError::Pair { .. })
        ));
        assert!(matches!(
            Config::parse("wifi_iface = wlan5\nwifi_gateway = nope\n"),
            Err(ConfigError::Parse { line: 2, .. })
        ));
        assert!(matches!(
            Config::parse("wifi_iface = wlan5\nwifi_gateway = 1.2.3.4\nwifi_weight = 300\n"),
            Err(ConfigError::Parse { line: 3, .. })
        ));
        assert!(matches!(
            Config::parse("wifi_iface = wlan5\nwifi_gateway = 1.2.3.4\nwifi_subnet = 1.2.3.4/33\n"),
            Err(ConfigError::Policy(PolicyError::InvalidPrefix(33)))
        ));
        assert!(matches!(
            Config::parse("wifi_iface = wlan 5\nwifi_gateway = 1.2.3.4\n"),
            Err(ConfigError::Policy(PolicyError::InvalidIface(_)))
        ));
        assert!(matches!(
            Config::parse("wifi_subnet = 10.0.0.0/8\n"),
            Err(ConfigError::Pair { .. })
        ));
        assert!(matches!(
            Config::parse("wifi_weight = 10\n"),
            Err(ConfigError::Pair { .. })
        ));
        assert!(matches!(
            Config::parse("wifi_iface = wlan5\nwifi_gateway = 1.2.3.4\nreject_ipv6 = maybe\n"),
            Err(ConfigError::Parse { line: 3, .. })
        ));
        assert!(matches!(
            Config::parse("wifi_ssid = Domaci\nwifi_subnet = 10.0.0.0/8\n"),
            Err(ConfigError::Pair { .. })
        ));
        assert_eq!(
            Config::parse("# empty\n"),
            Err(ConfigError::Policy(PolicyError::NoLinks))
        );
        // zero weights on both links are rejected by policy validation
        assert!(matches!(
            Config::parse(
                "wifi_iface = wlan5\nwifi_gateway = 1.1.1.1\nwifi_weight = 0\n\
                 mobile_iface = usb0\nmobile_gateway = 2.2.2.2\nmobile_weight = 0\n"
            ),
            Err(ConfigError::Policy(PolicyError::ZeroWeights))
        ));
    }

    #[test]
    fn single_link_config_works() {
        let config = Config::parse("wifi_iface = wlan5\nwifi_gateway = 192.168.88.1\n").unwrap();
        assert!(config.mobile.is_none());
        assert!(config.reject_ipv6);
        let policy = config.to_policy();
        assert_eq!(policy.links.len(), 1);
        assert!(policy.render_nft().is_ok());
    }

    #[test]
    fn driver_only_mobile_block_and_example_config_parse() {
        let config = Config::parse("mobile_weight = 70\n").unwrap();
        let mobile = config.mobile.as_ref().unwrap();
        assert_eq!(mobile.iface, None);
        assert_eq!(mobile.ssid, None);
        assert_eq!(mobile.weight, 70);

        let example = Config::parse(include_str!("../../../examples/spojka.conf")).unwrap();
        assert!(example.wifi.is_some());
        assert!(example.mobile.is_some());

        let packaged = Config::parse(include_str!("../../../packaging/spojka.conf")).unwrap();
        assert!(packaged.wifi.is_some());
        assert!(packaged.mobile.is_some());
    }
}
