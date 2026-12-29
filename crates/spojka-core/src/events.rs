//! Pure state machine turning `status` snapshots into tray notifications.

use crate::ipc::{LinkStatus, Mode, Status};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkKind {
    Wifi,
    Mobile,
}

impl LinkKind {
    pub const fn id_str(self) -> &'static str {
        match self {
            Self::Wifi => "wifi",
            Self::Mobile => "mobile",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Wifi => "Wi-Fi",
            Self::Mobile => "Mobil",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Notice {
    MobileConnected,
    Failover { lost: LinkKind, remaining: LinkKind },
    LinkLost { lost: LinkKind },
    AllLinksDown,
    SamePublicIp,
}

impl Notice {
    /// (summary, body) in Czech for desktop notifications.
    pub fn text(&self) -> (&'static str, &'static str) {
        match self {
            Self::MobileConnected => ("Mobil připojen", "Chceš spojit obě linky?"),
            Self::Failover { lost, remaining } => match (lost, remaining) {
                (LinkKind::Mobile, LinkKind::Wifi) => ("Mobil odpojen", "Jedu jen přes Wi-Fi."),
                (LinkKind::Wifi, LinkKind::Mobile) => {
                    ("Wi-Fi odpojeno", "Jedu jen přes mobilní data.")
                }
                _ => ("Výpadek linky", "Jedu zbylou linkou."),
            },
            Self::LinkLost { lost } => match lost {
                LinkKind::Wifi => ("Wi-Fi odpojeno", "Linka není dostupná."),
                LinkKind::Mobile => ("Mobil odpojen", "Linka není dostupná."),
            },
            Self::AllLinksDown => ("Obě linky nedostupné", "Provoz jde systémovou cestou."),
            Self::SamePublicIp => (
                "Stejná veřejná IP",
                "Telefon nejspíš sdílí domácí Wi-Fi, vypni na něm Wi-Fi.",
            ),
        }
    }

    /// Action identifier/label for notifications that offer a button.
    pub fn action(&self) -> Option<(&'static str, &'static str)> {
        match self {
            Self::MobileConnected => Some(("spojit", "Spojit")),
            _ => None,
        }
    }
}

fn healthy(link: Option<&LinkStatus>, kind: LinkKind) -> bool {
    link.is_some_and(|l| l.id == kind.id_str() && l.healthy && l.state == "active")
}

pub fn effective_links(status: &Status) -> Vec<LinkKind> {
    if !status.enabled || !status.applied {
        return Vec::new();
    }
    let wifi = healthy(status.link("wifi"), LinkKind::Wifi);
    let mobile = healthy(status.link("mobile"), LinkKind::Mobile);
    match status.mode {
        Mode::Both => {
            let mut out = Vec::new();
            if wifi {
                out.push(LinkKind::Wifi);
            }
            if mobile {
                out.push(LinkKind::Mobile);
            }
            out
        }
        Mode::Backup => {
            if wifi {
                vec![LinkKind::Wifi]
            } else if mobile {
                vec![LinkKind::Mobile]
            } else {
                Vec::new()
            }
        }
        Mode::Wifi => {
            if wifi {
                vec![LinkKind::Wifi]
            } else {
                Vec::new()
            }
        }
        Mode::Mobile => {
            if mobile {
                vec![LinkKind::Mobile]
            } else {
                Vec::new()
            }
        }
    }
}

/// Remembers the previous snapshot and emits transition notices. The first
/// snapshot only initializes state (no notifications on tray startup).
pub struct NoticeTracker {
    initialized: bool,
    mobile_present: bool,
    prev_effective: Vec<LinkKind>,
    prev_mode: Mode,
    prev_enabled: bool,
}

impl Default for NoticeTracker {
    fn default() -> Self {
        Self::new()
    }
}

impl NoticeTracker {
    pub fn new() -> Self {
        Self {
            initialized: false,
            mobile_present: false,
            prev_effective: Vec::new(),
            prev_mode: Mode::Both,
            prev_enabled: true,
        }
    }

    pub fn update(&mut self, status: &Status) -> Vec<Notice> {
        if !status.ok {
            return Vec::new();
        }
        let mobile_present = status.link("mobile").is_some_and(|l| l.state != "absent");
        let current = effective_links(status);
        let mut notices = Vec::new();
        if !self.initialized {
            self.initialized = true;
        } else {
            if !self.mobile_present && mobile_present {
                notices.push(Notice::MobileConnected);
            }
            let user_changed = status.mode != self.prev_mode || status.enabled != self.prev_enabled;
            if !user_changed && status.enabled {
                let lost: Vec<LinkKind> = self
                    .prev_effective
                    .iter()
                    .copied()
                    .filter(|kind| !current.contains(kind))
                    .collect();
                if !lost.is_empty() {
                    let any_healthy = [LinkKind::Wifi, LinkKind::Mobile]
                        .into_iter()
                        .any(|kind| healthy(status.link(kind.id_str()), kind));
                    if current.len() == 1 && lost.len() == 1 {
                        notices.push(Notice::Failover {
                            lost: lost[0],
                            remaining: current[0],
                        });
                    } else if current.is_empty() && lost.len() >= 2 {
                        notices.push(Notice::AllLinksDown);
                    } else if current.is_empty() && any_healthy {
                        notices.push(Notice::LinkLost { lost: lost[0] });
                    } else if current.is_empty() {
                        notices.push(Notice::AllLinksDown);
                    }
                }
            }
        }
        self.mobile_present = mobile_present;
        self.prev_effective = current;
        self.prev_mode = status.mode;
        self.prev_enabled = status.enabled;
        notices
    }
}

/// Empty/failed curl outputs must never count as "same public IP".
pub fn same_public_ip(a: &str, b: &str) -> bool {
    let a = a.trim();
    let b = b.trim();
    !a.is_empty() && !b.is_empty() && a == b
}

#[cfg(test)]
mod tests {
    use super::*;

    fn link(id: &str, state: &str) -> LinkStatus {
        LinkStatus {
            id: id.into(),
            iface: Some(if state == "absent" { "x" } else { "wlan5" }.into()),
            gateway: Some("10.0.0.1".into()),
            subnet: None,
            table: 101,
            mark: "0x101".into(),
            weight: 50,
            healthy: state == "active",
            state: state.into(),
            failures: 0,
            successes: 0,
            latency_ms: None,
        }
    }

    fn status(wifi: &str, mobile: &str, mode: Mode) -> Status {
        let mut links = vec![link("wifi", wifi)];
        if mobile != "absent" {
            links.push(link("mobile", mobile));
        }
        Status {
            ok: true,
            enabled: true,
            applied: wifi == "active" || mobile == "active",
            reject_ipv6: true,
            mode,
            leave: None,
            links,
        }
    }

    #[test]
    fn mobile_connect_and_failover_notices() {
        let mut tracker = NoticeTracker::new();
        // First snapshot initializes, no startup spam.
        assert!(
            tracker
                .update(&status("active", "absent", Mode::Both))
                .is_empty()
        );

        // Mobile appears -> notification with "Spojit" action.
        let n = tracker.update(&status("active", "failed", Mode::Both));
        assert_eq!(n, vec![Notice::MobileConnected]);
        assert_eq!(n[0].action(), Some(("spojit", "Spojit")));

        // Mobile becomes healthy (no notice), then drops -> failover.
        assert!(
            tracker
                .update(&status("active", "active", Mode::Both))
                .is_empty()
        );
        let n = tracker.update(&status("active", "failed", Mode::Both));
        assert_eq!(
            n,
            vec![Notice::Failover {
                lost: LinkKind::Mobile,
                remaining: LinkKind::Wifi
            }]
        );
        assert_eq!(n[0].text().0, "Mobil odpojen");

        // Both gone -> all links down.
        let n = tracker.update(&status("failed", "failed", Mode::Both));
        assert_eq!(n, vec![Notice::AllLinksDown]);
    }

    #[test]
    fn backup_mode_ignores_mobile_drop_while_wifi_is_up() {
        let mut tracker = NoticeTracker::new();
        assert!(
            tracker
                .update(&status("active", "active", Mode::Backup))
                .is_empty()
        );
        assert!(
            tracker
                .update(&status("active", "failed", Mode::Backup))
                .is_empty()
        );
        // Wi-Fi drops in backup mode -> mobile takes over, not "all down".
        let n = tracker.update(&status("failed", "active", Mode::Backup));
        assert_eq!(
            n,
            vec![Notice::Failover {
                lost: LinkKind::Wifi,
                remaining: LinkKind::Mobile
            }]
        );
    }

    #[test]
    fn user_mode_change_or_off_does_not_trigger_failover_notice() {
        let mut tracker = NoticeTracker::new();
        assert!(
            tracker
                .update(&status("active", "active", Mode::Both))
                .is_empty()
        );
        assert!(
            tracker
                .update(&status("active", "active", Mode::Wifi))
                .is_empty()
        );
        let mut off = status("active", "active", Mode::Wifi);
        off.enabled = false;
        off.applied = false;
        assert!(tracker.update(&off).is_empty());
    }

    #[test]
    fn same_public_ip_only_for_nonempty_equal_strings() {
        assert!(same_public_ip("1.2.3.4\n", " 1.2.3.4 "));
        assert!(!same_public_ip("1.2.3.4", "1.2.3.5"));
        assert!(!same_public_ip("", ""));
    }
}
