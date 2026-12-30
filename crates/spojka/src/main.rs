rust_i18n::i18n!("locales", fallback = "cs");

slint::include_modules!();

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rust_i18n::t;
use slint::ComponentHandle;
use spojka_core::events::LinkKind;
use spojka_core::ipc::{Command, LeaveTarget, Mode, Reply, Status, request, socket_path};

const USAGE: &str = "\
Usage: spojka [COMMAND]

Without a command (or with --show) opens the GUI window.

Commands:
  status                 show daemon status
  on                     connect both links
  off                    emergency disconnect (cleanup, system routing)
  mode both|backup|wifi|mobile
  leave system|wifi|mobile
  -h, --help             show this help

The daemon socket defaults to /run/spojka/spojka.sock; SPOJKA_SOCKET
overrides it for tests/dev.";

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let code = match args.first().map(String::as_str) {
        None | Some("--show") => run_gui(),
        Some("-h") | Some("--help") => {
            println!("{USAGE}");
            0
        }
        Some("status") => cmd_status(),
        Some(cmd @ ("on" | "off")) => {
            let command = if cmd == "on" {
                Command::On
            } else {
                Command::Off
            };
            cmd_simple(command)
        }
        Some("mode") => {
            let Some(mode) = args.get(1).and_then(|m| Mode::parse(m)) else {
                eprintln!("spojka: usage: spojka mode both|backup|wifi|mobile");
                std::process::exit(2);
            };
            cmd_simple(Command::Mode(mode))
        }
        Some("leave") => {
            let Some(target) = args.get(1).and_then(|t| LeaveTarget::parse(t)) else {
                eprintln!("spojka: usage: spojka leave system|wifi|mobile");
                std::process::exit(2);
            };
            cmd_simple(Command::Leave(target))
        }
        Some(other) => {
            eprintln!("spojka: unknown command {other:?}\n\n{USAGE}");
            2
        }
    };
    std::process::exit(code);
}

fn cmd_simple(command: Command) -> i32 {
    let socket = socket_path();
    match request(&socket, command) {
        Ok(text) => match Reply::parse(&text) {
            Some(reply) if reply.ok => {
                println!("{}", reply.result.unwrap_or_else(|| "ok".into()));
                0
            }
            Some(reply) => {
                eprintln!(
                    "spojka: {}",
                    reply.error.unwrap_or_else(|| "daemon error".into())
                );
                1
            }
            None => {
                eprintln!("spojka: invalid reply from daemon: {text}");
                1
            }
        },
        Err(err) => {
            eprintln!(
                "spojka: daemon not reachable at {} ({err}); rescue: sudo ./scripts/rescue.sh",
                socket.display()
            );
            1
        }
    }
}

fn cmd_status() -> i32 {
    let socket = socket_path();
    let text = match request(&socket, Command::Status) {
        Ok(text) => text,
        Err(err) => {
            eprintln!(
                "spojka: daemon not reachable at {} ({err})",
                socket.display()
            );
            return 1;
        }
    };
    let Some(status) = Status::parse(&text) else {
        eprintln!("spojka: invalid status reply: {text}");
        return 1;
    };
    for line in summary_lines(&status) {
        println!("{line}");
    }
    0
}

fn summary_lines(status: &Status) -> Vec<String> {
    let mut lines = Vec::new();
    let mode = match status.mode {
        Mode::Both => "obě linky",
        Mode::Backup => "záloha (mobil jen při výpadku Wi-Fi)",
        Mode::Wifi => "jen Wi-Fi",
        Mode::Mobile => "jen mobilní data",
    };
    if status.enabled {
        lines.push(format!(
            "Spojka: zapnuto ({mode}), pravidla: {}",
            if status.applied {
                "aktivní"
            } else {
                "neaktivní"
            }
        ));
    } else if let Some(leave) = &status.leave {
        lines.push(format!("Spojka: odpojeno, zůstává {leave}"));
    } else {
        lines.push("Spojka: vypnuto".into());
    }
    for link in &status.links {
        let kind = if link.id == "wifi" { "Wi-Fi" } else { "Mobil" };
        let state = if !status.enabled {
            "vypnuto"
        } else {
            match link.state.as_str() {
                "active" => "aktivní",
                "failed" => "výpadek",
                _ => "nepřítomná",
            }
        };
        let iface = link.iface.as_deref().unwrap_or("—");
        let ping = link
            .latency_ms
            .map(|ms| format!("{ms} ms"))
            .unwrap_or_else(|| "—".into());
        let gateway = link.gateway.as_deref().unwrap_or("—");
        lines.push(format!(
            "{kind}: {state}, rozhraní {iface}, brána {gateway}, ping {ping}"
        ));
    }
    if status.reject_ipv6 {
        lines.push("IPv6: veřejný odchozí provoz odmítán".into());
    }
    lines
}

fn spawn_command(socket: std::path::PathBuf, command: Command) {
    std::thread::spawn(move || {
        let _ = request(&socket, command);
    });
}

fn detect_light_theme() -> bool {
    if let Ok(theme) = std::env::var("SPOJKA_THEME") {
        return match theme.to_ascii_lowercase().as_str() {
            "light" => true,
            "dark" => false,
            _ => false,
        };
    }
    if let Ok(theme) = std::env::var("GTK_THEME")
        && !theme.trim().is_empty()
    {
        return !theme.to_ascii_lowercase().contains("dark");
    }
    let out = std::process::Command::new("xfconf-query")
        .args(["-c", "xsettings", "-p", "/Net/ThemeName"])
        .output();
    match out {
        Ok(out) if out.status.success() => !String::from_utf8_lossy(&out.stdout)
            .to_ascii_lowercase()
            .contains("dark"),
        _ => false,
    }
}

#[derive(Default)]
struct IfaceMetric {
    iface: Option<String>,
    last: Option<(u64, u64, Instant)>,
    rx_rate: f64,
    tx_rate: f64,
    usage: u64,
}

impl IfaceMetric {
    fn sample(&mut self, iface: Option<&str>, now: Instant) -> (f64, f64, u64) {
        let Some(iface) = iface else {
            self.iface = None;
            self.last = None;
            self.rx_rate = 0.0;
            self.tx_rate = 0.0;
            return (0.0, 0.0, self.usage);
        };
        if self.iface.as_deref() != Some(iface) {
            self.iface = Some(iface.to_string());
            self.last = None;
            self.usage = 0;
            self.rx_rate = 0.0;
            self.tx_rate = 0.0;
        }
        let counters = read_netdev(iface);
        if let (Some((rx, tx)), Some((prev_rx, prev_tx, prev_time))) = (counters, self.last) {
            let dt = now.duration_since(prev_time).as_secs_f64();
            if dt > 0.0 && rx >= prev_rx && tx >= prev_tx {
                let d_rx = rx - prev_rx;
                let d_tx = tx - prev_tx;
                self.rx_rate = d_rx as f64 / dt;
                self.tx_rate = d_tx as f64 / dt;
                self.usage = self.usage.saturating_add(d_rx + d_tx);
            }
        }
        if let Some((rx, tx)) = counters {
            self.last = Some((rx, tx, now));
        }
        (self.rx_rate, self.tx_rate, self.usage)
    }
}

#[derive(Default)]
struct GuiState {
    wifi: IfaceMetric,
    mobile: IfaceMetric,
    history: VecDeque<f64>,
    last_status: Option<Status>,
}

fn read_netdev(iface: &str) -> Option<(u64, u64)> {
    let text = std::fs::read_to_string("/proc/net/dev").ok()?;
    for line in text.lines().skip(2) {
        let (name, rest) = line.split_once(':')?;
        if name.trim() != iface {
            continue;
        }
        let fields: Vec<&str> = rest.split_whitespace().collect();
        if fields.len() < 9 {
            return None;
        }
        let rx: u64 = fields[0].parse().ok()?;
        let tx: u64 = fields[8].parse().ok()?;
        return Some((rx, tx));
    }
    None
}

fn format_bytes(bytes: u64) -> String {
    let b = bytes as f64;
    if b < 1024.0 {
        format!("{bytes} B")
    } else if b < 1024.0 * 1024.0 {
        format!("{:.1} kB", b / 1024.0)
    } else if b < 1024.0 * 1024.0 * 1024.0 {
        format!("{:.1} MB", b / (1024.0 * 1024.0))
    } else {
        format!("{:.2} GB", b / (1024.0 * 1024.0 * 1024.0))
    }
}

fn format_rate(bytes_per_sec: f64) -> String {
    let rate = bytes_per_sec.max(0.0);
    if rate < 1024.0 {
        format!("{rate:.0} B/s")
    } else if rate < 1024.0 * 1024.0 {
        format!("{:.1} kB/s", rate / 1024.0)
    } else {
        format!("{:.1} MB/s", rate / (1024.0 * 1024.0))
    }
}

struct CardView {
    state: String,
    detail: String,
    rates: String,
    usage: String,
    online: bool,
    present: bool,
}

fn card_view(status: Option<&Status>, id: LinkKind, rates: (f64, f64), usage: u64) -> CardView {
    let link = status.and_then(|s| s.link(id.id_str()));
    let enabled = status.is_some_and(|s| s.enabled);
    let present = link.is_some_and(|l| l.state != "absent");
    let online = enabled && link.is_some_and(|l| l.healthy && l.state == "active");
    let state = match (status, link) {
        (None, _) => t!("state_daemon_down").to_string(),
        (Some(s), _) if !s.enabled => t!("sstate_off").to_string(),
        (_, Some(l)) if l.state == "active" && l.healthy => t!("state_active").to_string(),
        (_, Some(l)) if l.state == "failed" => t!("state_failed").to_string(),
        _ => t!("state_absent").to_string(),
    };
    let detail = match link.and_then(|l| l.iface.as_deref()) {
        Some(iface) => {
            let ping = link
                .and_then(|l| l.latency_ms)
                .filter(|_| online)
                .map(|ms| format!("{ms} ms"))
                .unwrap_or_else(|| "—".into());
            format!("{iface}  ·  ping {ping}")
        }
        None => t!("no_iface").into(),
    };
    CardView {
        state,
        detail,
        rates: format!("↓ {}  ↑ {}", format_rate(rates.0), format_rate(rates.1)),
        usage: format_bytes(usage),
        online,
        present,
    }
}

fn graph_path(history: &VecDeque<f64>) -> String {
    let n = history.len().max(1);
    let max = history.iter().copied().fold(1.0_f64, f64::max);
    let mut path = String::new();
    for (i, value) in history.iter().enumerate() {
        let x = if n > 1 {
            (i as f64) * 300.0 / ((n - 1) as f64)
        } else {
            0.0
        };
        let y = 40.0 - (value / max).clamp(0.0, 1.0) * 36.0;
        if i == 0 {
            path.push_str(&format!("M {x:.1} {y:.1}"));
        } else {
            path.push_str(&format!(" L {x:.1} {y:.1}"));
        }
    }
    if path.is_empty() {
        "M 0 40 L 300 40".into()
    } else {
        path
    }
}

fn apply_translations(ui: &MainWindow) {
    ui.set_txt_total_speed(t!("total_speed").as_ref().into());
    ui.set_txt_wifi_title(t!("link_wifi").as_ref().into());
    ui.set_txt_mobile_title(t!("link_mobile").as_ref().into());
    ui.set_txt_btn_both(t!("btn_both").as_ref().into());
    ui.set_txt_btn_backup(t!("btn_backup").as_ref().into());
    ui.set_txt_btn_wifi(t!("btn_wifi").as_ref().into());
    ui.set_txt_btn_mobile(t!("btn_mobile").as_ref().into());
    ui.set_txt_disconnect(t!("btn_disconnect").as_ref().into());
    ui.set_txt_connect(t!("btn_connect").as_ref().into());
    ui.set_txt_leave_title(t!("leave_title").as_ref().into());
    ui.set_txt_leave_desc(t!("leave_desc").as_ref().into());
    ui.set_txt_leave_wifi(t!("leave_wifi").as_ref().into());
    ui.set_txt_leave_mobile(t!("leave_mobile").as_ref().into());
    ui.set_txt_leave_system(t!("leave_system").as_ref().into());
}

fn apply_view(ui: &MainWindow, status: Option<Status>, state: &mut GuiState) {
    state.last_status = status.clone();
    let now = Instant::now();
    let wifi_iface = status
        .as_ref()
        .and_then(|s| s.link("wifi"))
        .and_then(|l| l.iface.clone());
    let mobile_iface = status
        .as_ref()
        .and_then(|s| s.link("mobile"))
        .and_then(|l| l.iface.clone());
    let (wr, wt, wu) = state.wifi.sample(wifi_iface.as_deref(), now);
    let (mr, mt, mu) = state.mobile.sample(mobile_iface.as_deref(), now);
    let total = wr + wt + mr + mt;
    if state.history.len() >= 60 {
        state.history.pop_front();
    }
    state.history.push_back(total);

    let wifi = card_view(status.as_ref(), LinkKind::Wifi, (wr, wt), wu);
    let mobile = card_view(status.as_ref(), LinkKind::Mobile, (mr, mt), mu);
    ui.set_daemon_ok(status.is_some());
    ui.set_enabled(status.as_ref().is_some_and(|s| s.enabled));
    ui.set_applied(status.as_ref().is_some_and(|s| s.applied));
    ui.set_mode(
        status
            .as_ref()
            .map(|s| s.mode.as_str())
            .unwrap_or("both")
            .into(),
    );
    let status_line = match &status {
        None => t!("daemon_down").to_string(),
        Some(s) if !s.enabled => match &s.leave {
            Some(leave) if leave == "wifi" => t!("disconnected_wifi").into(),
            Some(leave) if leave == "mobile" => t!("disconnected_mobile").into(),
            _ => t!("off").into(),
        },
        Some(s) => {
            let mode = match s.mode {
                Mode::Both => t!("mode_both"),
                Mode::Backup => t!("mode_backup"),
                Mode::Wifi => t!("mode_wifi"),
                Mode::Mobile => t!("mode_mobile"),
            };
            if s.applied {
                format!("{} · {mode}", t!("status_active"))
            } else {
                format!("{} · {mode}", t!("status_no_healthy"))
            }
        }
    };
    ui.set_status_line(status_line.into());
    ui.set_total_speed(format!("↓ {}  ↑ {}", format_rate(wr + mr), format_rate(wt + mt)).into());
    ui.set_graph_commands(graph_path(&state.history).into());

    ui.set_wifi_state(wifi.state.into());
    ui.set_wifi_detail(wifi.detail.into());
    ui.set_wifi_rates(wifi.rates.into());
    ui.set_wifi_usage(wifi.usage.into());
    ui.set_wifi_online(wifi.online);
    ui.set_wifi_present(wifi.present);

    ui.set_mobile_state(mobile.state.into());
    ui.set_mobile_detail(mobile.detail.into());
    ui.set_mobile_rates(mobile.rates.into());
    ui.set_mobile_usage(mobile.usage.into());
    ui.set_mobile_online(mobile.online);
    ui.set_mobile_present(mobile.present);
}

fn run_gui() -> i32 {
    let ui = match MainWindow::new() {
        Ok(ui) => ui,
        Err(err) => {
            eprintln!("spojka: cannot open window: {err}");
            return 1;
        }
    };
    ui.set_light(detect_light_theme());
    rust_i18n::set_locale("cs");
    apply_translations(&ui);

    let state = Arc::new(Mutex::new(GuiState::default()));
    let ui_weak_lang = ui.as_weak();
    let state_lang = Arc::clone(&state);
    ui.on_lang_clicked(move |lang| {
        rust_i18n::set_locale(&lang);
        if let Some(ui) = ui_weak_lang.upgrade() {
            apply_translations(&ui);
            if let Ok(mut st) = state_lang.lock() {
                let last = st.last_status.clone();
                apply_view(&ui, last, &mut st);
            }
        }
    });

    let socket = socket_path();
    let s = socket.clone();
    ui.on_connect_clicked(move || spawn_command(s.clone(), Command::On));
    let s = socket.clone();
    ui.on_mode_clicked(move |mode| {
        if let Some(mode) = Mode::parse(&mode) {
            spawn_command(s.clone(), Command::Mode(mode));
        }
    });
    let s = socket.clone();
    ui.on_leave_clicked(move |target| {
        if let Some(target) = LeaveTarget::parse(&target) {
            spawn_command(s.clone(), Command::Leave(target));
        }
    });

    let ui_weak = ui.as_weak();
    std::thread::spawn(move || {
        loop {
            let status = request(&socket, Command::Status)
                .ok()
                .and_then(|text| Status::parse(&text));
            let ui_weak = ui_weak.clone();
            let state = Arc::clone(&state);
            let alive = ui_weak.upgrade_in_event_loop(move |ui| {
                if let Ok(mut state) = state.lock() {
                    apply_view(&ui, status, &mut state);
                }
            });
            if alive.is_err() {
                break;
            }
            std::thread::sleep(Duration::from_secs(1));
        }
    });
    match ui.run() {
        Ok(()) => 0,
        Err(err) => {
            eprintln!("spojka: GUI error: {err}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_rates_and_bytes() {
        assert_eq!(format_rate(0.0), "0 B/s");
        assert_eq!(format_rate(2048.0), "2.0 kB/s");
        assert_eq!(format_rate(3.0 * 1024.0 * 1024.0), "3.0 MB/s");
        assert_eq!(format_bytes(0), "0 B");
        assert_eq!(format_bytes(1536), "1.5 kB");
        assert_eq!(format_bytes(5 * 1024 * 1024), "5.0 MB");
    }

    #[test]
    fn graph_path_handles_empty_and_flat_history() {
        let empty = VecDeque::new();
        assert!(graph_path(&empty).starts_with("M "));
        let flat: VecDeque<f64> = [0.0; 60].into_iter().collect();
        let path = graph_path(&flat);
        assert!(path.starts_with("M 0.0 40.0"));
        assert_eq!(path.matches(" L ").count(), 59);
    }

    #[test]
    fn summary_lines_report_state_in_czech() {
        let status = Status {
            ok: true,
            enabled: true,
            applied: true,
            reject_ipv6: true,
            mode: Mode::Backup,
            leave: None,
            links: vec![spojka_core::ipc::LinkStatus {
                id: "wifi".into(),
                iface: Some("wlan7".into()),
                gateway: Some("192.168.88.1".into()),
                subnet: Some("192.168.88.0/24".into()),
                table: 101,
                mark: "0x101".into(),
                weight: 50,
                healthy: true,
                state: "active".into(),
                failures: 0,
                successes: 0,
                latency_ms: Some(12),
            }],
        };
        let text = summary_lines(&status).join("\n");
        assert!(text.contains("zapnuto (záloha"));
        assert!(text.contains("Wi-Fi: aktivní, rozhraní wlan7"));
        assert!(text.contains("ping 12 ms"));
    }
}
