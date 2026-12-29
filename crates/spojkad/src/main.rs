//! spojkad: Spojka daemon.
//!
//! Runs on a current_thread tokio runtime, detects links (iwd D-Bus, netlink,
//! sysfs, routes), health-checks them every 3 s and fails over atomically via
//! nftables. Accepts a fixed command set over a Unix socket for the `spojka`
//! group. `--test N` restores everything and exits after N seconds;
//! `--cleanup` removes leftovers (usable as systemd ExecStopPost).

mod apply;
mod connections;
mod detect;
mod iwd;

use std::fs;
use std::future::pending;
use std::io;
use std::os::unix::fs::{PermissionsExt, chown};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::time::Duration;

use spojka_core::config::{Config, LinkConfig};
use spojka_core::ipc::{
    Command, DEFAULT_CONFIG, DEFAULT_RUN_DIR, LeaveTarget, LinkStatus, Mode, Reply, Status,
};
use spojka_core::rules::{LinkId, Policy, RouteLink};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{UnixListener, UnixStream};
use tokio::signal::unix::{SignalKind, signal};
use tokio::time::Sleep;

const USAGE: &str = "\
Usage: spojkad [OPTIONS]

Options:
  --config PATH      config file (default: /etc/spojka/spojka.conf)
  --run-dir PATH     runtime directory (default: /run/spojka)
  --socket PATH      socket path (default: <run-dir>/spojka.sock)
  --test SECONDS     apply, then restore everything and exit after SECONDS
  --cleanup          remove leftover rules/sysctls and exit
  -h, --help         show this help";

const FAIL_LIMIT: u8 = 3;
const OK_LIMIT: u8 = 5;
const DEFAULT_HEALTH_MS: u64 = 3000;

#[derive(Debug, Clone)]
struct Options {
    config: PathBuf,
    run_dir: PathBuf,
    socket: Option<PathBuf>,
    test_secs: Option<u64>,
    cleanup: bool,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            config: PathBuf::from(DEFAULT_CONFIG),
            run_dir: PathBuf::from(DEFAULT_RUN_DIR),
            socket: None,
            test_secs: None,
            cleanup: false,
        }
    }
}

impl Options {
    fn parse<I: Iterator<Item = String>>(mut args: I) -> Result<Self, String> {
        let mut opts = Self::default();
        while let Some(arg) = args.next() {
            match arg.as_str() {
                "-h" | "--help" => return Err(USAGE.to_string()),
                "--cleanup" => opts.cleanup = true,
                "--config" => {
                    opts.config = PathBuf::from(next_value(&mut args, "--config")?);
                }
                "--run-dir" => {
                    opts.run_dir = PathBuf::from(next_value(&mut args, "--run-dir")?);
                }
                "--socket" => {
                    opts.socket = Some(PathBuf::from(next_value(&mut args, "--socket")?));
                }
                "--test" => {
                    let raw = next_value(&mut args, "--test")?;
                    let secs: u64 = raw
                        .parse()
                        .map_err(|_| format!("invalid --test value {raw:?}"))?;
                    if secs == 0 {
                        return Err("--test requires at least 1 second".into());
                    }
                    opts.test_secs = Some(secs);
                }
                other => return Err(format!("unknown argument {other:?}\n\n{USAGE}")),
            }
        }
        Ok(opts)
    }

    fn socket_path(&self) -> PathBuf {
        self.socket
            .clone()
            .unwrap_or_else(|| self.run_dir.join("spojka.sock"))
    }
}

fn next_value<I: Iterator<Item = String>>(args: &mut I, flag: &str) -> Result<String, String> {
    args.next()
        .ok_or_else(|| format!("missing value for {flag}"))
}

/// Health interval. Production is fixed at 3 s; tests shorten it via env.
fn health_interval() -> Duration {
    let ms = std::env::var("SPOJKA_HEALTH_INTERVAL_MS")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(DEFAULT_HEALTH_MS)
        .clamp(50, 60_000);
    Duration::from_millis(ms)
}

fn group_gid(name: &str) -> Option<u32> {
    let text = fs::read_to_string("/etc/group").ok()?;
    text.lines().find_map(|line| {
        let mut fields = line.split(':');
        (fields.next()? == name)
            .then(|| fields.nth(1)?.parse().ok())
            .flatten()
    })
}

fn prepare_run_dir(run_dir: &Path) -> io::Result<()> {
    fs::create_dir_all(run_dir)?;
    let _ = fs::set_permissions(run_dir, fs::Permissions::from_mode(0o755));
    if let Some(gid) = group_gid("spojka") {
        // Group-writable setgid dir lets the socket inherit the spojka group.
        let _ = chown(run_dir, Some(0), Some(gid));
        let _ = fs::set_permissions(run_dir, fs::Permissions::from_mode(0o2775));
    }
    Ok(())
}

#[derive(Debug)]
struct LinkState {
    id: LinkId,
    cfg: LinkConfig,
    present: Option<RouteLink>,
    healthy: bool,
    fails: u8,
    oks: u8,
    latency_ms: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct LeaveRoute {
    id: LinkId,
    iface: String,
    gateway: String,
}

struct Daemon {
    run_dir: PathBuf,
    states: Vec<LinkState>,
    reject_ipv6: bool,
    needs_iwd: bool,
    iwd_warned: bool,
    active_mode: bool,
    mode: Mode,
    leave: Option<LeaveRoute>,
    installed: bool,
    present_ids: Vec<LinkId>,
    nft_active: Option<Vec<LinkId>>,
    probe_timeout: Duration,
}

impl Daemon {
    fn new(run_dir: PathBuf, config: &Config, interval: Duration) -> Self {
        let mut states = Vec::new();
        let mut push = |id: LinkId, link: &Option<LinkConfig>| {
            if let Some(cfg) = link {
                states.push(LinkState {
                    id,
                    cfg: cfg.clone(),
                    present: None,
                    healthy: false,
                    fails: 0,
                    oks: 0,
                    latency_ms: None,
                });
            }
        };
        push(LinkId::Wifi, &config.wifi);
        push(LinkId::Mobile, &config.mobile);
        let needs_iwd = [&config.wifi, &config.mobile]
            .into_iter()
            .flatten()
            .any(|cfg| cfg.ssid.is_some() || cfg.iface.is_none());
        Self {
            run_dir,
            states,
            reject_ipv6: config.reject_ipv6,
            needs_iwd,
            iwd_warned: false,
            active_mode: true,
            mode: Mode::Both,
            leave: None,
            installed: false,
            present_ids: Vec::new(),
            nft_active: None,
            // Under load a lost SYN is retried after ~1 s; a 1 s timeout
            // declared busy links dead and killed all their connections.
            probe_timeout: interval.min(Duration::from_millis(2500)),
        }
    }

    fn present_links(&self) -> Vec<RouteLink> {
        self.states
            .iter()
            .filter_map(|state| state.present.clone())
            .collect()
    }

    fn detect(&mut self, stations: &[(String, Option<String>)], initial: bool) -> bool {
        let mut observed = detect::scan_observed();
        if self.needs_iwd {
            detect::apply_iwd(&mut observed, stations);
        }
        let mut changed = false;
        for state in &mut self.states {
            let matched = spojka_core::detect::match_link(state.id, &state.cfg, &observed);
            if matched == state.present {
                continue;
            }
            changed = true;
            match matched {
                Some(link) => {
                    eprintln!(
                        "spojkad: link {} detected on {} via {}",
                        state.id.name(),
                        link.iface,
                        link.gateway
                    );
                    state.present = Some(link);
                    state.healthy = initial;
                    state.latency_ms = None;
                    if !state.healthy {
                        state.fails = 0;
                        state.oks = 0;
                    }
                }
                None => {
                    if state.present.take().is_some() {
                        eprintln!("spojkad: link {} disappeared", state.id.name());
                    }
                    state.healthy = false;
                    state.fails = 0;
                    state.oks = 0;
                    state.latency_ms = None;
                }
            }
        }
        changed
    }

    fn reconcile(&mut self) -> Result<(), String> {
        let before_active = self.nft_active.clone().unwrap_or_default();
        if let Err(err) = self.reconcile_inner() {
            eprintln!("spojkad: reconcile failed: {err}; cleaning up");
            apply::cleanup_network(&self.run_dir);
            self.installed = false;
            self.present_ids.clear();
            self.nft_active = None;
            return Err(err);
        }
        let after_active = self.nft_active.clone().unwrap_or_default();
        let became_active = before_active.is_empty() && !after_active.is_empty();
        for id in before_active {
            if !after_active.contains(&id) {
                connections::kill_link_connections(id.mark());
            }
        }
        if became_active {
            connections::kill_unmarked_connections();
        }
        Ok(())
    }

    fn reconcile_inner(&mut self) -> Result<(), String> {
        let present = self.present_links();
        let present_ids: Vec<LinkId> = present.iter().map(|link| link.id).collect();
        if present.is_empty() {
            if self.installed {
                apply::cleanup_network(&self.run_dir);
                self.installed = false;
                self.present_ids.clear();
            }
            self.nft_active = None;
            return Ok(());
        }

        let policy = Policy {
            links: present.clone(),
            reject_ipv6: self.reject_ipv6,
        };
        policy.validate().map_err(|err| err.to_string())?;
        let healthy_ids: Vec<LinkId> = self
            .states
            .iter()
            .filter(|state| state.present.is_some() && state.healthy)
            .map(|state| state.id)
            .collect();
        let active_ids: Vec<LinkId> = match self.mode {
            Mode::Both => healthy_ids,
            Mode::Backup => {
                if healthy_ids.contains(&LinkId::Wifi) {
                    vec![LinkId::Wifi]
                } else {
                    healthy_ids
                        .into_iter()
                        .filter(|id| *id == LinkId::Mobile)
                        .collect()
                }
            }
            Mode::Wifi => healthy_ids
                .into_iter()
                .filter(|id| *id == LinkId::Wifi)
                .collect(),
            Mode::Mobile => healthy_ids
                .into_iter()
                .filter(|id| *id == LinkId::Mobile)
                .collect(),
        };

        if !self.installed {
            // Clear leftovers from a crash or a previous off before a fresh apply.
            apply::cleanup_network(&self.run_dir);
            apply::ensure_sysctls(&self.run_dir).map_err(|err| err.to_string())?;
            apply::install_routes(&policy).map_err(|err| err.to_string())?;
            for link in &policy.links {
                apply::add_link_rules(link).map_err(|err| err.to_string())?;
            }
            self.installed = true;
        } else {
            for id in self.present_ids.clone() {
                if !present_ids.contains(&id) {
                    apply::remove_link(id);
                }
            }
            apply::install_routes(&policy).map_err(|err| err.to_string())?;
            // Re-assert rules for every present link on each reconcile:
            // systemd-networkd drops foreign policy rules on link reconfig.
            for link in &policy.links {
                apply::add_link_rules(link).map_err(|err| err.to_string())?;
            }
        }
        self.present_ids = present_ids;

        if active_ids.is_empty() {
            if self.nft_active.is_some() {
                apply::delete_nft();
                self.nft_active = None;
            }
        } else if self.nft_active.as_ref() != Some(&active_ids) {
            let script = policy
                .render_nft_for(&active_ids)
                .map_err(|err| err.to_string())?;
            apply::apply_nft_script(&script).map_err(|err| err.to_string())?;
            self.nft_active = Some(active_ids);
        }
        Ok(())
    }

    async fn detect_reconcile(&mut self, initial: bool) -> Result<(), String> {
        let stations = if self.needs_iwd {
            match iwd::stations().await {
                Ok(stations) => {
                    self.iwd_warned = false;
                    stations
                }
                Err(err) => {
                    if !self.iwd_warned {
                        eprintln!("spojkad: iwd unavailable: {err}");
                        self.iwd_warned = true;
                    }
                    Vec::new()
                }
            }
        } else {
            Vec::new()
        };
        self.detect(&stations, initial);
        if self.active_mode {
            self.reconcile()?;
        } else {
            self.reconcile_leave();
        }
        Ok(())
    }

    /// Keep the temporary "leave on Wi-Fi/mobile" route in sync with the
    /// chosen link: follow iface/gateway changes, drop it when the link is gone.
    fn reconcile_leave(&mut self) {
        let Some(leave) = self.leave.clone() else {
            return;
        };
        let present = self
            .states
            .iter()
            .find(|state| state.id == leave.id)
            .and_then(|state| state.present.clone());
        match present {
            Some(link)
                if link.iface == leave.iface && link.gateway.to_string() == leave.gateway => {}
            Some(link) => {
                apply::remove_leave_route(&self.run_dir);
                let gateway = link.gateway.to_string();
                match apply::add_leave_route(&self.run_dir, &link.iface, &gateway) {
                    Ok(()) => {
                        eprintln!(
                            "spojkad: preferred link {} moved to {} via {}",
                            leave.id.name(),
                            link.iface,
                            gateway
                        );
                        self.leave = Some(LeaveRoute {
                            id: leave.id,
                            iface: link.iface,
                            gateway,
                        });
                    }
                    Err(err) => {
                        eprintln!("spojkad: cannot update preferred route: {err}");
                        self.leave = None;
                    }
                }
            }
            None => {
                apply::remove_leave_route(&self.run_dir);
                eprintln!(
                    "spojkad: preferred link {} disappeared, back to system routing",
                    leave.id.name()
                );
                self.leave = None;
            }
        }
    }

    async fn startup(&mut self) -> Result<(), String> {
        self.detect_reconcile(true).await?;
        if self.present_links().is_empty() {
            eprintln!("spojkad: no link present yet, waiting");
        }
        Ok(())
    }

    async fn tick(&mut self) {
        if let Err(err) = self.detect_reconcile(false).await {
            eprintln!("spojkad: {err}");
        }
        if !self.active_mode {
            return;
        }
        let links: Vec<RouteLink> = self.present_links();
        if links.is_empty() {
            return;
        }
        let timeout = self.probe_timeout;
        let mut set = tokio::task::JoinSet::new();
        for link in links {
            set.spawn(async move { (link.id, detect::probe_link(&link, timeout).await) });
        }
        let mut health_changed = false;
        while let Some(joined) = set.join_next().await {
            let Ok((id, latency)) = joined else {
                continue;
            };
            let Some(state) = self.states.iter_mut().find(|state| state.id == id) else {
                continue;
            };
            if state.present.is_none() {
                continue;
            }
            if let Some(ms) = latency {
                state.latency_ms = Some(ms);
                state.fails = 0;
                if !state.healthy {
                    state.oks = state.oks.saturating_add(1);
                    if state.oks >= OK_LIMIT {
                        state.healthy = true;
                        state.oks = 0;
                        health_changed = true;
                        eprintln!("spojkad: link {} is back", state.id.name());
                    }
                } else {
                    state.oks = 0;
                }
            } else {
                state.latency_ms = None;
                state.oks = 0;
                if state.healthy {
                    state.fails = state.fails.saturating_add(1);
                    if state.fails >= FAIL_LIMIT {
                        state.healthy = false;
                        state.fails = 0;
                        health_changed = true;
                        eprintln!("spojkad: link {} failed health checks", state.id.name());
                    }
                }
            }
        }
        if health_changed && let Err(err) = self.reconcile() {
            eprintln!("spojkad: {err}");
        }
    }

    fn activate(&mut self, mode: Mode) -> Result<(), String> {
        self.mode = mode;
        self.active_mode = true;
        self.leave = None;
        for state in &mut self.states {
            state.fails = 0;
            state.oks = 0;
            state.latency_ms = None;
            state.healthy = state.present.is_some();
        }
        self.reconcile()
    }

    fn set_off(&mut self) {
        self.active_mode = false;
        self.leave = None;
        apply::cleanup_network(&self.run_dir);
        self.installed = false;
        self.present_ids.clear();
        self.nft_active = None;
    }

    /// "Odpojit" cleanup, then optionally give the chosen link a temporary
    /// lowest-metric default route in `main`. If it disappears, the tick
    /// removes the route and falls back to system routing.
    fn leave_to(&mut self, target: LeaveTarget) -> Result<String, String> {
        self.set_off();
        let Some(id) = (match target {
            LeaveTarget::System => None,
            LeaveTarget::Wifi => Some(LinkId::Wifi),
            LeaveTarget::Mobile => Some(LinkId::Mobile),
        }) else {
            return Ok("left to system".into());
        };
        let present = self
            .states
            .iter()
            .find(|state| state.id == id)
            .and_then(|state| state.present.clone());
        let Some(link) = present else {
            return Ok(format!("{} not present, left to system", id.name()));
        };
        let gateway = link.gateway.to_string();
        apply::add_leave_route(&self.run_dir, &link.iface, &gateway)
            .map_err(|err| err.to_string())?;
        eprintln!(
            "spojkad: left on {} (iface {}, gateway {})",
            id.name(),
            link.iface,
            gateway
        );
        self.leave = Some(LeaveRoute {
            id,
            iface: link.iface,
            gateway,
        });
        Ok(format!("left on {}", id.name()))
    }

    fn status_response(&self) -> String {
        let links: Vec<LinkStatus> = self
            .states
            .iter()
            .map(|state| {
                let state_name = match (&state.present, state.healthy) {
                    (None, _) => "absent",
                    (Some(_), true) => "active",
                    (Some(_), false) => "failed",
                };
                LinkStatus {
                    id: state.id.name().into(),
                    iface: state.present.as_ref().map(|link| link.iface.clone()),
                    gateway: state.present.as_ref().map(|link| link.gateway.to_string()),
                    subnet: state
                        .present
                        .as_ref()
                        .and_then(|link| link.subnet.map(|net| net.to_string())),
                    table: state.id.table(),
                    mark: format!("0x{:x}", state.id.mark()),
                    weight: state.cfg.weight,
                    healthy: state.present.is_some() && state.healthy,
                    state: state_name.into(),
                    failures: state.fails,
                    successes: state.oks,
                    latency_ms: state.present.as_ref().and(state.latency_ms),
                }
            })
            .collect();
        let status = Status {
            ok: true,
            enabled: self.active_mode,
            applied: self.nft_active.is_some(),
            reject_ipv6: self.reject_ipv6,
            mode: self.mode,
            leave: self.leave.as_ref().map(|leave| leave.id.name().to_string()),
            links,
        };
        serde_json::to_string(&status).unwrap_or_else(|_| "{\"ok\":false}".into())
    }
}

fn ok_response(result: &str) -> String {
    serde_json::to_string(&Reply {
        ok: true,
        result: Some(result.into()),
        error: None,
    })
    .unwrap_or_else(|_| "{\"ok\":true}".into())
}

fn error_response(error: &str) -> String {
    serde_json::to_string(&Reply {
        ok: false,
        result: None,
        error: Some(error.into()),
    })
    .unwrap_or_else(|_| "{\"ok\":false}".into())
}

async fn handle_connection(mut stream: UnixStream, daemon: &mut Daemon) {
    let mut buf = [0u8; 256];
    let n = match tokio::time::timeout(Duration::from_secs(2), stream.read(&mut buf)).await {
        Ok(Ok(n)) => n,
        _ => return,
    };
    let text = String::from_utf8_lossy(&buf[..n]);
    let line = text.lines().next().unwrap_or("");

    let response = match Command::parse(line) {
        Some(Command::Status) => daemon.status_response(),
        Some(Command::On) => {
            if daemon.active_mode {
                ok_response("already on")
            } else {
                match daemon.activate(Mode::Both) {
                    Ok(()) => ok_response("on"),
                    Err(err) => {
                        eprintln!("spojkad: on failed: {err}");
                        daemon.active_mode = false;
                        error_response(&err)
                    }
                }
            }
        }
        Some(Command::Off) => {
            daemon.set_off();
            ok_response("off")
        }
        Some(Command::Mode(mode)) => {
            if !daemon.active_mode {
                match daemon.activate(mode) {
                    Ok(()) => ok_response(&format!("mode {}", mode.as_str())),
                    Err(err) => {
                        eprintln!("spojkad: mode {} failed: {err}", mode.as_str());
                        daemon.active_mode = false;
                        error_response(&err)
                    }
                }
            } else if daemon.mode == mode {
                ok_response(&format!("already mode {}", mode.as_str()))
            } else {
                daemon.mode = mode;
                match daemon.reconcile() {
                    Ok(()) => ok_response(&format!("mode {}", mode.as_str())),
                    Err(err) => {
                        eprintln!("spojkad: mode {} failed: {err}", mode.as_str());
                        error_response(&err)
                    }
                }
            }
        }
        Some(Command::Leave(target)) => match daemon.leave_to(target) {
            Ok(result) => ok_response(&result),
            Err(err) => {
                eprintln!("spojkad: leave {} failed: {err}", target.as_str());
                error_response(&err)
            }
        },
        None => error_response("unknown command"),
    };

    let _ = stream.write_all(response.as_bytes()).await;
    let _ = stream.write_all(b"\n").await;
}

async fn wait_deadline(deadline: &mut Option<Pin<Box<Sleep>>>) {
    match deadline {
        Some(sleep) => sleep.as_mut().await,
        None => pending().await,
    }
}

async fn serve(opts: Options, config: Config) -> i32 {
    if let Err(err) = prepare_run_dir(&opts.run_dir) {
        eprintln!("spojkad: cannot create {}: {err}", opts.run_dir.display());
        return 1;
    }

    let socket = opts.socket_path();
    if socket.exists() {
        let _ = fs::remove_file(&socket);
    }
    let listener = match UnixListener::bind(&socket) {
        Ok(listener) => listener,
        Err(err) => {
            eprintln!("spojkad: cannot bind {}: {err}", socket.display());
            return 1;
        }
    };
    let _ = fs::set_permissions(&socket, fs::Permissions::from_mode(0o660));

    let interval = health_interval();
    let mut daemon = Daemon::new(opts.run_dir.clone(), &config, interval);
    if let Err(err) = daemon.startup().await {
        eprintln!("spojkad: failed to apply rules: {err}");
        apply::cleanup_network(&opts.run_dir);
        let _ = fs::remove_file(&socket);
        return 1;
    }
    if daemon.nft_active.is_some() {
        eprintln!(
            "spojkad: active, links={}, reject_ipv6={}, run_dir={}",
            daemon.present_links().len(),
            daemon.reject_ipv6,
            opts.run_dir.display()
        );
    }

    let mut sigterm = signal(SignalKind::terminate()).expect("install SIGTERM handler");
    let mut sigint = signal(SignalKind::interrupt()).expect("install SIGINT handler");
    let mut deadline: Option<Pin<Box<Sleep>>> = opts
        .test_secs
        .map(|secs| Box::pin(tokio::time::sleep(Duration::from_secs(secs))));
    let mut netlink = detect::NetlinkWatcher::new();
    if netlink.is_none() {
        eprintln!("spojkad: netlink watcher unavailable, falling back to polling");
    }
    let mut ticker = tokio::time::interval(interval);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    loop {
        tokio::select! {
            _ = sigterm.recv() => {
                eprintln!("spojkad: SIGTERM, restoring network");
                break;
            }
            _ = sigint.recv() => {
                eprintln!("spojkad: SIGINT, restoring network");
                break;
            }
            _ = wait_deadline(&mut deadline) => {
                if let Some(secs) = opts.test_secs {
                    eprintln!("spojkad: --test {secs}s elapsed, restoring network");
                }
                break;
            }
            accepted = listener.accept() => {
                match accepted {
                    Ok((stream, _)) => handle_connection(stream, &mut daemon).await,
                    Err(err) => eprintln!("spojkad: accept failed: {err}"),
                }
            }
            _ = ticker.tick() => daemon.tick().await,
            event = async {
                match &mut netlink {
                    Some(watcher) => watcher.changed().await,
                    None => pending().await,
                }
            } => {
                if let Err(err) = event {
                    eprintln!("spojkad: netlink error: {err}");
                    netlink = None;
                } else if let Err(err) = daemon.detect_reconcile(false).await {
                    eprintln!("spojkad: {err}");
                }
            }
        }
    }

    apply::cleanup_network(&opts.run_dir);
    let _ = fs::remove_file(&socket);
    let _ = fs::remove_dir(&opts.run_dir);
    0
}

fn serve_main(opts: Options) -> i32 {
    let text = match fs::read_to_string(&opts.config) {
        Ok(text) => text,
        Err(err) => {
            eprintln!("spojkad: cannot read {}: {err}", opts.config.display());
            return 1;
        }
    };
    let config = match Config::parse(&text) {
        Ok(config) => config,
        Err(err) => {
            eprintln!("spojkad: invalid config {}: {err}", opts.config.display());
            return 1;
        }
    };

    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(err) => {
            eprintln!("spojkad: cannot start runtime: {err}");
            return 1;
        }
    };
    runtime.block_on(serve(opts, config))
}

fn main() {
    let opts = match Options::parse(std::env::args().skip(1)) {
        Ok(opts) => opts,
        Err(message) => {
            if message == USAGE {
                println!("{USAGE}");
                std::process::exit(0);
            }
            eprintln!("spojkad: {message}");
            std::process::exit(2);
        }
    };

    let code = if opts.cleanup {
        apply::cleanup_network(&opts.run_dir);
        let _ = fs::remove_file(opts.socket_path());
        let _ = fs::remove_dir(&opts.run_dir);
        0
    } else {
        serve_main(opts)
    };
    std::process::exit(code);
}
