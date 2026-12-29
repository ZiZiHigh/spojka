//! Kills TCP connections belonging to a link that just failed, so apps
//! reconnect immediately through the surviving link.
//!
//! Primary path reads `/proc/net/nf_conntrack` and kills only sockets whose
//! conntrack entry carries the failed link's mark. When conntrack is not
//! readable (e.g. rootless netns tests) it falls back to killing established
//! connections to non-local destinations.
// short: fallback kills healthy-link connections too, replace when we can
// query socket routes/marks directly (topology-aware kill).

use std::net::Ipv4Addr;
use std::process::Command;

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Flow {
    src: String,
    sport: String,
    dst: String,
    dport: String,
}

fn parse_mark(raw: &str) -> Option<u32> {
    if let Ok(v) = raw.parse::<u32>() {
        return Some(v);
    }
    let hex = raw.strip_prefix("0x")?;
    u32::from_str_radix(hex, 16).ok()
}

fn parse_conntrack(text: &str, mark: u32) -> Vec<Flow> {
    let mut flows = Vec::new();
    for line in text.lines() {
        let tokens: Vec<&str> = line.split_whitespace().collect();
        let is_tcp = tokens.get(2) == Some(&"tcp");
        let mut ct_mark = 0u32;
        let (mut src, mut sport, mut dst, mut dport) = (None, None, None, None);
        for token in &tokens {
            if let Some(value) = token.strip_prefix("mark=")
                && let Some(parsed) = parse_mark(value)
            {
                ct_mark = parsed;
            }
            let Some((key, value)) = token.split_once('=') else {
                continue;
            };
            match key {
                "src" if src.is_none() => src = Some(value),
                "sport" if sport.is_none() => sport = Some(value),
                "dst" if dst.is_none() => dst = Some(value),
                "dport" if dport.is_none() => dport = Some(value),
                _ => {}
            }
        }
        let public_dst = dst
            .and_then(|value| value.parse::<Ipv4Addr>().ok())
            .is_some_and(|ip| !is_local_ip(ip));
        if is_tcp
            && ct_mark == mark
            && public_dst
            && let (Some(src), Some(sport), Some(dst), Some(dport)) = (src, sport, dst, dport)
        {
            flows.push(Flow {
                src: src.to_string(),
                sport: sport.to_string(),
                dst: dst.to_string(),
                dport: dport.to_string(),
            });
        }
    }
    flows.sort();
    flows.dedup();
    flows
}

fn is_local_ip(ip: Ipv4Addr) -> bool {
    let o = ip.octets();
    ip.is_loopback()
        || ip.is_private()
        || ip.is_link_local()
        || ip.is_multicast()
        || ip.is_unspecified()
        || o[0] >= 240
        || (o[0] == 100 && (o[1] & 0xc0) == 64)
}

fn parse_ss_established(text: &str) -> Vec<Flow> {
    let mut flows = Vec::new();
    for line in text.lines() {
        let fields: Vec<&str> = line.split_whitespace().collect();
        if fields.len() < 4 {
            continue;
        }
        let local = fields[fields.len() - 2];
        let peer = fields[fields.len() - 1];
        let (Some((lip, lport)), Some((pip, pport))) =
            (local.rsplit_once(':'), peer.rsplit_once(':'))
        else {
            continue;
        };
        let Ok(dst) = pip.parse::<Ipv4Addr>() else {
            continue;
        };
        if is_local_ip(dst) {
            continue;
        }
        flows.push(Flow {
            src: lip.to_string(),
            sport: lport.to_string(),
            dst: dst.to_string(),
            dport: pport.to_string(),
        });
    }
    flows.sort();
    flows.dedup();
    flows
}

fn ss_kill(flow: &Flow) {
    let filter = format!(
        "src {} sport = :{} dst {} dport = :{}",
        flow.src, flow.sport, flow.dst, flow.dport
    );
    match Command::new("ss")
        .args(["-K", "-t", "state", "established", &filter])
        .output()
    {
        Ok(out) if !out.status.success() => {
            eprintln!(
                "spojkad: ss -K failed: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            );
        }
        Err(err) => eprintln!("spojkad: cannot run ss: {err}"),
        _ => {}
    }
}

fn fallback_flows() -> Vec<Flow> {
    let Ok(out) = Command::new("ss")
        .args(["-Htn", "state", "established"])
        .output()
    else {
        return Vec::new();
    };
    parse_ss_established(&String::from_utf8_lossy(&out.stdout))
}

/// Kill TCP connections marked with `mark` (the failed link's mark).
pub fn kill_link_connections(mark: u32) {
    let flows = match std::fs::read_to_string("/proc/net/nf_conntrack") {
        Ok(text) => parse_conntrack(&text, mark),
        Err(_) => fallback_flows(),
    };
    if flows.is_empty() {
        return;
    }
    eprintln!(
        "spojkad: killing {} connection(s) on failed link mark 0x{mark:x}",
        flows.len()
    );
    for flow in &flows {
        ss_kill(flow);
    }
}

/// Kill public TCP connections without a Spojka mark. They were opened while
/// no nft table was active and would otherwise stay on the system default
/// route (one link) forever; killing them makes apps reconnect and get marked.
pub fn kill_unmarked_connections() {
    let flows = match std::fs::read_to_string("/proc/net/nf_conntrack") {
        Ok(text) => parse_conntrack(&text, 0),
        Err(_) => fallback_flows(),
    };
    if flows.is_empty() {
        return;
    }
    eprintln!(
        "spojkad: killing {} unmarked connection(s) so they reconnect via both links",
        flows.len()
    );
    for flow in &flows {
        ss_kill(flow);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_marked_tcp_conntrack_entries() {
        let text = "\
ipv4     2 tcp      6 431999 ESTABLISHED src=10.10.1.2 dst=1.1.1.1 sport=40000 dport=443 src=1.1.1.1 dst=10.10.1.2 sport=443 dport=40000 mark=257 zone=0 use=1
ipv4     2 tcp      6 100 ESTABLISHED src=10.10.2.2 dst=8.8.8.8 sport=40001 dport=443 src=8.8.8.8 dst=10.10.2.2 sport=443 dport=40001 mark=258 zone=0 use=1
ipv4     2 udp      17 20 src=10.10.2.2 dst=8.8.8.8 sport=5353 dport=53 src=8.8.8.8 dst=10.10.2.2 sport=53 dport=5353 mark=258
";
        assert_eq!(
            parse_conntrack(text, 257),
            vec![Flow {
                src: "10.10.1.2".into(),
                sport: "40000".into(),
                dst: "1.1.1.1".into(),
                dport: "443".into(),
            }]
        );
        assert_eq!(
            parse_conntrack(text, 258),
            vec![Flow {
                src: "10.10.2.2".into(),
                sport: "40001".into(),
                dst: "8.8.8.8".into(),
                dport: "443".into(),
            }]
        );
        assert!(parse_conntrack("garbage line", 257).is_empty());
    }

    #[test]
    fn unmarked_parser_matches_zero_mark_and_skips_local_destinations() {
        let text = "\
ipv4     2 tcp      6 431999 ESTABLISHED src=192.168.88.19 dst=1.1.1.1 sport=40000 dport=443 src=1.1.1.1 dst=192.168.88.19 sport=443 dport=40000 mark=0 use=1
ipv4     2 tcp      6 431999 ESTABLISHED src=192.168.88.19 dst=192.168.88.10 sport=40001 dport=22 src=192.168.88.10 dst=192.168.88.19 sport=22 dport=40001 mark=0 use=1
ipv4     2 tcp      6 100 ESTABLISHED src=10.10.2.2 dst=8.8.8.8 sport=40002 dport=443 src=8.8.8.8 dst=10.10.2.2 sport=443 dport=40002 mark=258 use=1
";
        assert_eq!(
            parse_conntrack(text, 0),
            vec![Flow {
                src: "192.168.88.19".into(),
                sport: "40000".into(),
                dst: "1.1.1.1".into(),
                dport: "443".into(),
            }]
        );
    }

    #[test]
    fn parses_ss_output_and_skips_local_destinations() {
        let text = "\
0 0 10.10.2.2:40000 1.1.1.1:443
0 0 10.10.1.2:40001 192.168.88.10:22
0 0 10.10.1.2:40002 100.64.1.5:80
";
        assert_eq!(
            parse_ss_established(text),
            vec![Flow {
                src: "10.10.2.2".into(),
                sport: "40000".into(),
                dst: "1.1.1.1".into(),
                dport: "443".into(),
            }]
        );
    }
}
