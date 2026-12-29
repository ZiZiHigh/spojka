//! Applies and removes Spojka's kernel state (nftables, policy routing, sysctl).
//!
//! Every command uses argument arrays, never a shell. Cleanup only touches
//! Spojka-owned objects: the `inet spojka` nft table, priorities
//! 1101/1102/2101/2102, routing tables 101/102 and sysctls saved in
//! `<run_dir>/sysctl/`.

use std::fmt;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use spojka_core::rules::{LinkId, NFT_TABLE, Policy, PolicyError, RouteLink};

/// Runtime sysctls set while Spojka is active (key, value).
pub const SYSCTLS: &[(&str, &str)] = &[
    ("net.ipv4.conf.all.rp_filter", "2"),
    ("net.ipv4.conf.default.rp_filter", "2"),
    ("net.ipv4.conf.all.src_valid_mark", "1"),
];

#[derive(Debug)]
pub enum ApplyError {
    Policy(PolicyError),
    Io(std::io::Error),
    Command {
        program: &'static str,
        stderr: String,
    },
}

impl fmt::Display for ApplyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Policy(err) => write!(f, "{err}"),
            Self::Io(err) => write!(f, "{err}"),
            Self::Command { program, stderr } => write!(f, "{program} failed: {stderr}"),
        }
    }
}

impl std::error::Error for ApplyError {}

impl From<PolicyError> for ApplyError {
    fn from(err: PolicyError) -> Self {
        Self::Policy(err)
    }
}

impl From<std::io::Error> for ApplyError {
    fn from(err: std::io::Error) -> Self {
        Self::Io(err)
    }
}

fn sysctl_path(key: &str) -> PathBuf {
    PathBuf::from(format!("/proc/sys/{}", key.replace('.', "/")))
}

fn command_error(program: &'static str, out: std::process::Output) -> ApplyError {
    let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
    let stderr = if stderr.is_empty() {
        format!("exit status {:?}", out.status.code())
    } else {
        stderr
    };
    ApplyError::Command { program, stderr }
}

fn run_ip(args: &[String]) -> Result<(), ApplyError> {
    let out = Command::new("ip").args(args).output()?;
    if !out.status.success() {
        return Err(command_error("ip", out));
    }
    Ok(())
}

fn nft_apply(script: &str) -> Result<(), ApplyError> {
    let mut child = Command::new("nft")
        .args(["-f", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(script.as_bytes())?;
    }
    let out = child.wait_with_output()?;
    if !out.status.success() {
        return Err(command_error("nft", out));
    }
    Ok(())
}

/// Saves original sysctls (once) and writes Spojka values.
pub fn ensure_sysctls(run_dir: &Path) -> Result<(), ApplyError> {
    let dir = run_dir.join("sysctl");
    fs::create_dir_all(&dir)?;
    for (key, value) in SYSCTLS {
        let path = sysctl_path(key);
        let saved = dir.join(key);
        if !saved.exists() {
            let orig = fs::read_to_string(&path)?;
            fs::write(&saved, orig.trim())?;
        }
        fs::write(&path, format!("{value}\n"))?;
    }
    Ok(())
}

/// Install/replace routes in tables 101/102 for every present link.
pub fn install_routes(policy: &Policy) -> Result<(), ApplyError> {
    for args in policy.ip_route_args()? {
        run_ip(&args)?;
    }
    Ok(())
}

/// Ensure the link+health ip rules exist (idempotent; EEXIST is success).
pub fn add_link_rules(link: &RouteLink) -> Result<(), ApplyError> {
    let single = Policy {
        links: vec![link.clone()],
        reject_ipv6: false,
    };
    for args in single.ip_rule_args()? {
        let out = Command::new("ip").env("LC_ALL", "C").args(&args).output()?;
        if out.status.success() {
            continue;
        }
        let stderr = String::from_utf8_lossy(&out.stderr);
        // Another manager (systemd-networkd) may have removed our rules and
        // a concurrent reconcile may have re-added them already.
        if !stderr.contains("File exists") {
            return Err(command_error("ip", out));
        }
    }
    Ok(())
}

/// Remove link+health rules and flush the routing table of one link.
pub fn remove_link(id: LinkId) {
    for priority in [id.rule_priority(), id.health_rule_priority()] {
        let priority = priority.to_string();
        for family in ["-4", "-6"] {
            loop {
                let deleted = Command::new("ip")
                    .args([family, "rule", "del", "priority", &priority])
                    .output()
                    .map(|out| out.status.success())
                    .unwrap_or(false);
                if !deleted {
                    break;
                }
            }
        }
    }
    let table = id.table().to_string();
    for family in ["-4", "-6"] {
        let _ = Command::new("ip")
            .args([family, "route", "flush", "table", &table])
            .output();
    }
}

/// Metric for the temporary preferred default route after "leave to Wi-Fi /
/// mobile". Networkd's own routes (600/700) stay untouched; this lower-metric
/// route only wins while the chosen link is present.
pub const LEAVE_METRIC: u32 = 5;

fn leave_file(run_dir: &Path) -> PathBuf {
    run_dir.join("leave")
}

/// Add the temporary preferred route and remember it in `<run_dir>/leave`
/// (removed by `remove_leave_route`, daemon stop and `rescue.sh`).
pub fn add_leave_route(run_dir: &Path, iface: &str, gateway: &str) -> Result<(), ApplyError> {
    fs::create_dir_all(run_dir)?;
    let metric = LEAVE_METRIC.to_string();
    let args: Vec<String> = [
        "route", "replace", "default", "via", gateway, "dev", iface, "metric", &metric,
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    run_ip(&args)?;
    fs::write(leave_file(run_dir), format!("{iface} {gateway}\n"))?;
    Ok(())
}

/// Remove the temporary preferred route recorded in `<run_dir>/leave`.
pub fn remove_leave_route(run_dir: &Path) {
    let Ok(text) = fs::read_to_string(leave_file(run_dir)) else {
        return;
    };
    let fields: Vec<&str> = text.split_whitespace().collect();
    if fields.len() == 2 {
        let metric = LEAVE_METRIC.to_string();
        let _ = Command::new("ip")
            .args([
                "route", "del", "default", "via", fields[1], "dev", fields[0], "metric", &metric,
            ])
            .output();
    }
    let _ = fs::remove_file(leave_file(run_dir));
}

/// Atomically replace the Spojka nftables table.
pub fn apply_nft_script(script: &str) -> Result<(), ApplyError> {
    nft_apply(script)
}

/// Remove the Spojka nftables table if present.
pub fn delete_nft() {
    // Stop marking first so no new packets hit dying tables.
    let _ = Command::new("nft")
        .args(["delete", "table", "inet", NFT_TABLE])
        .output();
}

fn restore_sysctls(dir: &Path) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let key = entry.file_name().to_string_lossy().into_owned();
        if let Ok(value) = fs::read_to_string(entry.path()) {
            let _ = fs::write(sysctl_path(&key), format!("{}\n", value.trim()));
        }
    }
}

/// Remove all Spojka kernel state and restore saved sysctls.
/// Idempotent; safe to call when nothing is applied.
pub fn cleanup_network(run_dir: &Path) {
    delete_nft();
    for id in LinkId::ALL {
        remove_link(id);
    }
    remove_leave_route(run_dir);
    let sysctl_dir = run_dir.join("sysctl");
    restore_sysctls(&sysctl_dir);
    let _ = fs::remove_dir_all(&sysctl_dir);
}
