//! Validates generated nftables scripts with `nft -c` inside a user+net namespace.
//! Skipped when unprivileged user namespaces or nft are unavailable.

use std::io::Write;
use std::net::Ipv4Addr;
use std::process::{Command, Stdio};

use spojka_core::rules::{Ipv4Net, LinkId, Policy, RouteLink};

fn netns_available() -> bool {
    Command::new("unshare")
        .args(["-rn", "true"])
        .status()
        .is_ok_and(|s| s.success())
}

fn run_nft_check(script: &str) -> Result<std::process::Output, std::io::Error> {
    let mut child = Command::new("unshare")
        .args(["-rn", "nft", "-c", "-f", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    child.stdin.as_mut().unwrap().write_all(script.as_bytes())?;
    child.wait_with_output()
}

fn sample_links() -> Vec<RouteLink> {
    vec![
        RouteLink {
            id: LinkId::Wifi,
            iface: "wlan5".into(),
            gateway: "192.168.88.1".parse().unwrap(),
            subnet: Some(Ipv4Net::new("192.168.88.19".parse().unwrap(), 24).unwrap()),
            weight: 60,
        },
        RouteLink {
            id: LinkId::Mobile,
            iface: "usb0".into(),
            gateway: "192.168.42.129".parse().unwrap(),
            subnet: Some(Ipv4Net::new("192.168.42.100".parse().unwrap(), 24).unwrap()),
            weight: 40,
        },
    ]
}

#[test]
fn generated_rulesets_pass_nft_syntax_check() {
    if !netns_available() {
        eprintln!("skipping: unprivileged user+net namespaces are not available");
        return;
    }

    let cases = [
        Policy {
            links: sample_links(),
            reject_ipv6: true,
        },
        Policy {
            links: vec![sample_links().remove(0)],
            reject_ipv6: false,
        },
        Policy {
            links: vec![
                RouteLink {
                    weight: 1,
                    ..sample_links().remove(0)
                },
                RouteLink {
                    weight: 254,
                    ..sample_links().remove(1)
                },
            ],
            reject_ipv6: true,
        },
    ];

    for policy in cases {
        let script = policy.render_nft().unwrap();
        let out = run_nft_check(&script).expect("spawn unshare/nft");
        assert!(
            out.status.success(),
            "nft rejected generated ruleset:\n{script}\n--- stderr ---\n{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

#[test]
fn ruleset_only_uses_valid_gateways() {
    // Guard against accidental gateway-like strings sneaking into rendered nft.
    let policy = Policy {
        links: sample_links(),
        reject_ipv6: true,
    };
    let nft = policy.render_nft().unwrap();
    assert!(!nft.contains(&Ipv4Addr::new(192, 168, 88, 1).to_string()));
}
