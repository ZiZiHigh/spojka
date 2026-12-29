//! Pure link matching: config + observed system state -> `RouteLink`.
//!
//! Observations (addresses, routes, iwd SSID, USB driver) are collected by
//! the daemon; this module only decides which observed interface belongs to
//! the configured `wifi` / `mobile` link and whether it is ready to route.

use std::net::Ipv4Addr;

use crate::config::LinkConfig;
use crate::rules::{Ipv4Net, LinkId, RouteLink};

const TETHER_DRIVERS: &[&str] = &["rndis_host", "cdc_ncm", "cdc_ether", "ipheth"];

/// One interface as seen in the current network namespace.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Observed {
    pub iface: String,
    pub addr: Option<Ipv4Net>,
    pub gateway: Option<Ipv4Addr>,
    pub driver: Option<String>,
    /// True if iwd reported this interface as a station (even disconnected).
    pub iwd_managed: bool,
    pub ssid: Option<String>,
}

pub fn is_tether_driver(driver: &str) -> bool {
    TETHER_DRIVERS.contains(&driver)
}

/// iPhone USB tethering / personal hotspot subnet 172.20.10.0/28.
pub fn is_iphone_subnet(addr: Ipv4Net) -> bool {
    u32::from(addr.addr()) & 0xffff_fff0 == u32::from(Ipv4Addr::new(172, 20, 10, 0))
}

/// Matching score for one observed interface; lower wins, `None` = no match.
///
/// Kernel interface names (`wlan5`, `wlan6`) are not stable across reboots or
/// USB re-plugs. The configured `iface` is therefore only a preference: the
/// link can also be identified by its SSID (home Wi-Fi / hotspot) or by its
/// configured gateway (static mode, gateway is tied to the network, not to
/// the interface name). This keeps Spojka working when wlan5 and wlan6 swap.
fn match_score(id: LinkId, cfg: &LinkConfig, o: &Observed) -> Option<u8> {
    // iwd reports a managed station without SSID when it is disconnected.
    if o.iwd_managed && o.ssid.is_none() {
        return None;
    }
    let iface_eq = cfg.iface.as_ref().is_some_and(|iface| o.iface == *iface);
    let ssid_eq = cfg
        .ssid
        .as_ref()
        .is_some_and(|want| o.ssid.as_ref() == Some(want));
    let gw_eq = cfg.gateway.is_some_and(|gw| o.gateway == Some(gw));
    let tether = o.driver.as_deref().is_some_and(is_tether_driver);
    let iphone = o.addr.is_some_and(is_iphone_subnet);

    if cfg.iface.is_none() {
        let ok = match id {
            LinkId::Wifi => ssid_eq,
            LinkId::Mobile => ssid_eq || tether || iphone,
        };
        if !ok {
            return None;
        }
        // Prefer USB tethering, then a matching hotspot SSID, then iPhone subnet.
        return Some(if id == LinkId::Mobile {
            if tether {
                0
            } else if ssid_eq {
                1
            } else {
                2
            }
        } else {
            0
        });
    }

    if iface_eq {
        if let Some(want) = &cfg.ssid {
            // If iwd is available but reports another SSID, reject this
            // interface. If iwd is unavailable (not managed), trust the iface.
            match &o.ssid {
                Some(ssid) if ssid == want => {}
                None if !o.iwd_managed => {}
                _ => return None,
            }
        }
        // A configured iface with a different observed gateway is weaker than
        // another interface that actually has the configured gateway.
        return Some(if cfg.gateway.is_some() && !gw_eq {
            2
        } else {
            0
        });
    }

    // Different interface name than configured: only accept a stable identity.
    if cfg.ssid.is_some() && ssid_eq {
        return Some(1);
    }
    if cfg.gateway.is_some() && gw_eq {
        return Some(1);
    }
    None
}

/// Pick the observed interface for a configured link, if it is ready.
pub fn match_link(id: LinkId, cfg: &LinkConfig, observed: &[Observed]) -> Option<RouteLink> {
    let mut candidates: Vec<(u8, &Observed)> = observed
        .iter()
        .filter_map(|o| match_score(id, cfg, o).map(|score| (score, o)))
        .collect();
    // Stable sort: equal scores keep observation order.
    candidates.sort_by_key(|(score, _)| *score);

    for (_, observed) in candidates {
        let Some(gateway) = cfg.gateway.or(observed.gateway) else {
            continue;
        };
        return Some(RouteLink {
            id,
            iface: observed.iface.clone(),
            gateway,
            subnet: cfg.subnet.or(observed.addr),
            weight: cfg.weight,
        });
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_cfg(iface: Option<&str>, gateway: Option<&str>, ssid: Option<&str>) -> LinkConfig {
        LinkConfig {
            iface: iface.map(str::to_string),
            gateway: gateway.map(|g| g.parse().unwrap()),
            subnet: None,
            weight: 50,
            ssid: ssid.map(str::to_string),
        }
    }

    fn obs(iface: &str, addr: &str, gw: &str) -> Observed {
        Observed {
            iface: iface.into(),
            addr: Some(Ipv4Net::new(addr.parse().unwrap(), 24).unwrap()),
            gateway: Some(gw.parse().unwrap()),
            ..Default::default()
        }
    }

    #[test]
    fn tether_drivers_and_iphone_subnet() {
        for d in ["rndis_host", "cdc_ncm", "cdc_ether", "ipheth"] {
            assert!(is_tether_driver(d));
        }
        for d in ["r8152", "ax88179_178a", "ath9k_htc", ""] {
            assert!(!is_tether_driver(d));
        }
        let iphone = Ipv4Net::new("172.20.10.5".parse().unwrap(), 28).unwrap();
        assert!(is_iphone_subnet(iphone));
        let other = Ipv4Net::new("172.20.11.5".parse().unwrap(), 28).unwrap();
        assert!(!is_iphone_subnet(other));
    }

    #[test]
    fn static_config_uses_configured_gateway() {
        let observed = vec![obs("wlan5", "10.10.1.2", "10.10.1.1")];
        let link = match_link(
            LinkId::Wifi,
            &mk_cfg(Some("wlan5"), Some("10.10.1.1"), None),
            &observed,
        )
        .unwrap();
        assert_eq!(link.iface, "wlan5");
        assert_eq!(link.gateway.to_string(), "10.10.1.1");
        assert_eq!(link.subnet.unwrap().to_string(), "10.10.1.0/24");
        assert!(
            match_link(
                LinkId::Mobile,
                &mk_cfg(Some("wlan6"), Some("10.10.2.1"), None),
                &observed
            )
            .is_none()
        );
    }

    #[test]
    fn auto_gateway_requires_default_route() {
        let mut observed = vec![obs("wlan5", "192.168.88.19", "192.168.88.1")];
        let link_cfg = mk_cfg(Some("wlan5"), None, None);
        assert!(match_link(LinkId::Wifi, &link_cfg, &observed).is_some());
        observed[0].gateway = None;
        assert!(match_link(LinkId::Wifi, &link_cfg, &observed).is_none());
    }

    #[test]
    fn ssid_matching_and_iwd_disconnected_rejection() {
        let mut wifi = obs("wlan5", "192.168.88.19", "192.168.88.1");
        wifi.iwd_managed = true;
        wifi.ssid = Some("DomaciWiFi".into());
        let mut observed = vec![wifi];
        let link_cfg = mk_cfg(Some("wlan5"), None, Some("DomaciWiFi"));
        assert!(match_link(LinkId::Wifi, &link_cfg, &observed).is_some());

        // Different SSID on the home interface -> not the home link.
        let wrong = mk_cfg(Some("wlan5"), None, Some("Jina"));
        assert!(match_link(LinkId::Wifi, &wrong, &observed).is_none());

        // iwd reports the station disconnected (no SSID) -> absent.
        observed[0].ssid = None;
        let no_ssid_cfg = mk_cfg(Some("wlan5"), None, None);
        assert!(match_link(LinkId::Wifi, &no_ssid_cfg, &observed).is_none());

        // iwd unavailable (not managed) -> trust configured interface.
        observed[0].iwd_managed = false;
        assert!(match_link(LinkId::Wifi, &link_cfg, &observed).is_some());
    }

    #[test]
    fn wifi_follows_ssid_when_wlan_number_changes() {
        let mut moved = obs("wlan7", "192.168.88.19", "192.168.88.1");
        moved.iwd_managed = true;
        moved.ssid = Some("Domaci".into());
        let observed = vec![moved];
        let cfg = mk_cfg(Some("wlan5"), None, Some("Domaci"));
        let link = match_link(LinkId::Wifi, &cfg, &observed).unwrap();
        assert_eq!(link.iface, "wlan7");

        // Configured wlan5 is now a different adapter on another SSID; the
        // old number must not steal the home link from wlan7.
        let mut other = obs("wlan5", "10.42.0.5", "10.42.0.1");
        other.iwd_managed = true;
        other.ssid = Some("JinyHotspot".into());
        let mut moved = obs("wlan7", "192.168.88.19", "192.168.88.1");
        moved.iwd_managed = true;
        moved.ssid = Some("Domaci".into());
        let observed = vec![other, moved];
        let link = match_link(LinkId::Wifi, &cfg, &observed).unwrap();
        assert_eq!(link.iface, "wlan7");

        // Two adapters on the same SSID: the configured iface still wins.
        let mut a = obs("wlan5", "192.168.88.19", "192.168.88.1");
        a.iwd_managed = true;
        a.ssid = Some("Domaci".into());
        let mut b = obs("wlan7", "192.168.88.20", "192.168.88.1");
        b.iwd_managed = true;
        b.ssid = Some("Domaci".into());
        let link = match_link(LinkId::Wifi, &cfg, &[b, a]).unwrap();
        assert_eq!(link.iface, "wlan5");
    }

    #[test]
    fn static_gateway_follows_network_when_wlan_number_changes() {
        // Static config says wlan5 + 10.10.1.1; after a reboot the home
        // adapter is wlan7 while wlan5 got the mobile network.
        let observed = vec![
            obs("wlan5", "10.10.2.2", "10.10.2.1"),
            obs("wlan7", "10.10.1.2", "10.10.1.1"),
        ];
        let cfg = mk_cfg(Some("wlan5"), Some("10.10.1.1"), None);
        let link = match_link(LinkId::Wifi, &cfg, &observed).unwrap();
        assert_eq!(link.iface, "wlan7");
        assert_eq!(link.gateway.to_string(), "10.10.1.1");

        // If no interface has the configured gateway, keep trusting the
        // configured interface (old static behaviour).
        let only_other = vec![obs("wlan5", "10.10.2.2", "10.10.2.1")];
        let link = match_link(LinkId::Wifi, &cfg, &only_other).unwrap();
        assert_eq!(link.iface, "wlan5");
    }

    #[test]
    fn mobile_hotspot_follows_ssid_when_wlan_number_changes() {
        let mut hotspot = obs("wlan8", "10.42.0.5", "10.42.0.1");
        hotspot.iwd_managed = true;
        hotspot.ssid = Some("MujHotspot".into());
        let cfg = mk_cfg(Some("wlan6"), None, Some("MujHotspot"));
        let link = match_link(LinkId::Mobile, &cfg, &[hotspot]).unwrap();
        assert_eq!(link.iface, "wlan8");
    }

    #[test]
    fn mobile_auto_detects_tether_hotspot_and_iphone() {
        let mut usb = obs("usb0", "192.168.42.100", "192.168.42.129");
        usb.driver = Some("rndis_host".into());
        let observed = vec![usb];
        let link = match_link(LinkId::Mobile, &mk_cfg(None, None, None), &observed).unwrap();
        assert_eq!(link.iface, "usb0");

        let mut hotspot = obs("wlan6", "10.42.0.5", "10.42.0.1");
        hotspot.iwd_managed = true;
        hotspot.ssid = Some("MujHotspot".into());
        let observed = vec![hotspot];
        let link = match_link(
            LinkId::Mobile,
            &mk_cfg(None, None, Some("MujHotspot")),
            &observed,
        )
        .unwrap();
        assert_eq!(link.iface, "wlan6");

        let mut iphone = obs("usb1", "172.20.10.2", "172.20.10.1");
        iphone.driver = Some("ipheth".into());
        let observed = vec![iphone];
        assert!(match_link(LinkId::Mobile, &mk_cfg(None, None, None), &observed).is_some());

        // Ordinary Wi-Fi station is never mistaken for the mobile link.
        let ordinary = vec![obs("wlan6", "192.168.1.5", "192.168.1.1")];
        assert!(match_link(LinkId::Mobile, &mk_cfg(None, None, None), &ordinary).is_none());
    }
}
