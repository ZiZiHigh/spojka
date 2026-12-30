//! spojka-tray: StatusNotifierItem tray icon and desktop notifications.
//!
//! Runs in the user session, polls the daemon socket once per second and
//! sends notifications on link changes. It never changes network state
//! directly; menu/actions only send fixed commands to spojkad.

rust_i18n::i18n!("locales", fallback = "cs");

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ksni::menu::{CheckmarkItem, MenuItem, StandardItem, Submenu};
use ksni::{Tray, TrayMethods};
use notify_rust::{Notification, Timeout};
use rust_i18n::t;
use spojka_core::events::{Notice, NoticeTracker, effective_links, same_public_ip};
use spojka_core::ipc::{Command, LeaveTarget, Mode, Status, request, socket_path};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TrayState {
    Both,
    One,
    Down,
    Off,
    DaemonDown,
}

impl TrayState {
    fn color(self) -> [u8; 3] {
        match self {
            Self::Both => [52, 199, 89],
            Self::One => [255, 176, 32],
            Self::Down => [255, 77, 79],
            Self::Off => [142, 142, 147],
            Self::DaemonDown => [99, 99, 102],
        }
    }
}

struct SpojkaTray {
    socket: PathBuf,
    state: TrayState,
    summary: String,
    enabled: bool,
    mode: Mode,
    last_status: Option<Status>,
}

fn make_icon(color: [u8; 3]) -> ksni::Icon {
    let size = 22i32;
    let center = (size as f32 - 1.0) / 2.0;
    let radius = 8.0_f32;
    let mut data = Vec::with_capacity((size * size * 4) as usize);
    for y in 0..size {
        for x in 0..size {
            let dx = x as f32 - center;
            let dy = y as f32 - center;
            let dist = (dx * dx + dy * dy).sqrt();
            let alpha = ((radius + 0.5 - dist).clamp(0.0, 1.0) * 255.0) as u8;
            // SNI icon pixmap is ARGB32 in network byte order.
            data.extend_from_slice(&[alpha, color[0], color[1], color[2]]);
        }
    }
    ksni::Icon {
        width: size,
        height: size,
        data,
    }
}

fn spawn_command(socket: PathBuf, command: Command) {
    std::thread::spawn(move || {
        let _ = request(&socket, command);
    });
}

fn gui_binary() -> PathBuf {
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        let candidate = dir.join("spojka");
        if candidate.exists() {
            return candidate;
        }
    }
    PathBuf::from("spojka")
}

fn open_gui() {
    let binary = gui_binary();
    if let Err(err) = std::process::Command::new(&binary).arg("--show").spawn() {
        eprintln!("spojka-tray: cannot start {}: {err}", binary.display());
    }
}

fn notify(notice: Notice, socket: PathBuf) {
    std::thread::spawn(move || {
        let (summary, body) = notice.text();
        let action = notice.action();
        let mut notification = Notification::new();
        notification
            .appname("Spojka")
            .summary(summary)
            .body(body)
            .icon("network-transmit-receive")
            .timeout(Timeout::Milliseconds(if action.is_some() {
                20_000
            } else {
                8_000
            }));
        if let Some((id, label)) = action {
            notification.action(id, label);
        }
        match notification.show() {
            Ok(handle) => {
                if let Some((action_id, _)) = action {
                    let socket = socket.clone();
                    handle.wait_for_action(move |response| {
                        if response == action_id || response == "default" {
                            let _ = request(&socket, Command::On);
                        }
                    });
                }
            }
            Err(err) => eprintln!(
                "spojka-tray: notification failed: {err} (is xfce4-notifyd installed and running?)"
            ),
        }
    });
}

fn public_ip(iface: &str) -> Option<String> {
    let out = std::process::Command::new("curl")
        .args([
            "-4",
            "-s",
            "--max-time",
            "8",
            "--interface",
            iface,
            "https://ifconfig.me",
        ])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let ip = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (!ip.is_empty()).then_some(ip)
}

fn iface_of(status: &Status, id: &str) -> Option<String> {
    let iface = status.link(id)?.iface.clone()?;
    std::path::Path::new(&format!("/sys/class/net/{iface}"))
        .exists()
        .then_some(iface)
}

fn spawn_ip_check(
    wifi: String,
    mobile: String,
    socket: PathBuf,
    last_warned: Arc<Mutex<Option<(String, String)>>>,
) {
    std::thread::spawn(move || {
        let (Some(wifi_ip), Some(mobile_ip)) = (public_ip(&wifi), public_ip(&mobile)) else {
            return;
        };
        if !same_public_ip(&wifi_ip, &mobile_ip) {
            if let Ok(mut last) = last_warned.lock() {
                *last = None;
            }
            return;
        }
        let pair = (wifi_ip.trim().to_string(), mobile_ip.trim().to_string());
        let mut warn = false;
        if let Ok(mut last) = last_warned.lock()
            && last.as_ref() != Some(&pair)
        {
            *last = Some(pair);
            warn = true;
        }
        if warn {
            notify(Notice::SamePublicIp, socket);
        }
    });
}

fn tray_state(status: Option<&Status>) -> TrayState {
    match status {
        None => TrayState::DaemonDown,
        Some(status) if !status.enabled => TrayState::Off,
        Some(status) => match effective_links(status).len() {
            0 => TrayState::Down,
            1 => TrayState::One,
            _ => TrayState::Both,
        },
    }
}

fn summary(status: Option<&Status>) -> String {
    let Some(status) = status else {
        return t!("daemon_down").into();
    };
    if !status.enabled {
        return match status.leave.as_deref() {
            Some("wifi") => t!("disconnected_wifi").into(),
            Some("mobile") => t!("disconnected_mobile").into(),
            _ => t!("off").into(),
        };
    }
    let mode = match status.mode {
        Mode::Both => t!("mode_both"),
        Mode::Backup => t!("mode_backup"),
        Mode::Wifi => t!("mode_wifi"),
        Mode::Mobile => t!("mode_mobile"),
    };
    let mut parts = Vec::new();
    for (id, label_key) in [("wifi", "link_wifi"), ("mobile", "link_mobile")] {
        if let Some(link) = status.link(id) {
            let state = if link.healthy && link.state == "active" {
                t!("state_active")
            } else if link.state == "failed" {
                t!("state_failed")
            } else {
                t!("state_absent")
            };
            parts.push(format!("{}: {state}", t!(label_key)));
        }
    }
    if parts.is_empty() {
        format!("Spojka · {mode}")
    } else {
        format!("{mode} · {}", parts.join(", "))
    }
}

fn update_tray(tray: &mut SpojkaTray, status: Option<&Status>) {
    tray.state = tray_state(status);
    tray.summary = summary(status);
    tray.enabled = status.is_some_and(|s| s.enabled);
    tray.mode = status.map(|s| s.mode).unwrap_or(Mode::Both);
    tray.last_status = status.cloned();
}

impl Tray for SpojkaTray {
    fn id(&self) -> String {
        "spojka-tray".into()
    }

    fn title(&self) -> String {
        "Spojka".into()
    }

    fn category(&self) -> ksni::Category {
        ksni::Category::SystemServices
    }

    fn status(&self) -> ksni::Status {
        ksni::Status::Active
    }

    fn icon_pixmap(&self) -> Vec<ksni::Icon> {
        vec![make_icon(self.state.color())]
    }

    fn tool_tip(&self) -> ksni::ToolTip {
        ksni::ToolTip {
            title: "Spojka".into(),
            description: self.summary.clone(),
            ..Default::default()
        }
    }

    fn activate(&mut self, _x: i32, _y: i32, _token: Option<String>) {
        open_gui();
    }

    fn menu(&self) -> Vec<MenuItem<Self>> {
        let mut items = vec![
            StandardItem {
                label: self.summary.clone(),
                enabled: false,
                ..Default::default()
            }
            .into(),
            MenuItem::Separator,
            StandardItem {
                label: t!("menu_open").into(),
                icon_name: "window-new".into(),
                activate: Box::new(|_, _| open_gui()),
                ..Default::default()
            }
            .into(),
        ];

        let toggle_socket = self.socket.clone();
        let command = if self.enabled {
            Command::Off
        } else {
            Command::On
        };
        items.push(
            StandardItem {
                label: if self.enabled {
                    t!("menu_disconnect").into()
                } else {
                    t!("menu_connect").into()
                },
                icon_name: if self.enabled {
                    "network-offline".into()
                } else {
                    "network-transmit-receive".into()
                },
                activate: Box::new(move |_, _| {
                    spawn_command(toggle_socket.clone(), command);
                }),
                ..Default::default()
            }
            .into(),
        );

        let mode_socket = self.socket.clone();
        let mut mode_items: Vec<MenuItem<Self>> = Vec::new();
        for (mode, label) in [
            (Mode::Both, "Obě linky"),
            (Mode::Backup, "Záloha (mobil jen při výpadku)"),
            (Mode::Wifi, "Jen Wi-Fi"),
            (Mode::Mobile, "Jen mobilní data"),
        ] {
            let socket = mode_socket.clone();
            mode_items.push(
                CheckmarkItem {
                    label: t!(label).into(),
                    checked: self.mode == mode,
                    activate: Box::new(move |tray: &mut Self, _| {
                        tray.mode = mode;
                        spawn_command(socket.clone(), Command::Mode(mode));
                    }),
                    ..Default::default()
                }
                .into(),
            );
        }
        items.push(
            Submenu {
                label: t!("menu_mode").into(),
                submenu: mode_items,
                ..Default::default()
            }
            .into(),
        );

        let leave_socket = self.socket.clone();
        items.push(
            StandardItem {
                label: t!("menu_leave_system").into(),
                enabled: self.enabled,
                activate: Box::new(move |_, _| {
                    spawn_command(leave_socket.clone(), Command::Leave(LeaveTarget::System));
                }),
                ..Default::default()
            }
            .into(),
        );
        let current_locale = rust_i18n::locale().to_string();
        let mut lang_items: Vec<MenuItem<Self>> = Vec::new();
        for (code, label) in [("cs", "Čeština"), ("en", "English"), ("de", "Deutsch")] {
            lang_items.push(
                CheckmarkItem {
                    label: label.into(),
                    checked: current_locale == code,
                    activate: Box::new(move |tray: &mut Self, _| {
                        rust_i18n::set_locale(code);
                        tray.summary = summary(tray.last_status.as_ref());
                    }),
                    ..Default::default()
                }
                .into(),
            );
        }
        items.push(
            Submenu {
                label: t!("menu_language").into(),
                submenu: lang_items,
                ..Default::default()
            }
            .into(),
        );
        items.push(MenuItem::Separator);
        items.push(
            StandardItem {
                label: t!("menu_quit").into(),
                icon_name: "application-exit".into(),
                activate: Box::new(|_, _| std::process::exit(0)),
                ..Default::default()
            }
            .into(),
        );
        items
    }
}

async fn poll_loop(tray_handle: ksni::Handle<SpojkaTray>, socket: PathBuf) {
    let mut tracker = NoticeTracker::new();
    let mut last_ip_check: Option<Instant> = None;
    let last_warned: Arc<Mutex<Option<(String, String)>>> = Arc::new(Mutex::new(None));
    let mut interval = tokio::time::interval(Duration::from_secs(1));
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        interval.tick().await;
        let sock = socket.clone();
        let status = tokio::task::spawn_blocking(move || request(&sock, Command::Status))
            .await
            .ok()
            .and_then(|result| result.ok())
            .and_then(|text| Status::parse(&text));

        if let Some(status) = &status {
            for notice in tracker.update(status) {
                notify(notice, socket.clone());
            }
            let both_active =
                status.enabled && status.applied && effective_links(status).len() == 2;
            if both_active {
                if last_ip_check.is_none_or(|t| t.elapsed() >= Duration::from_secs(30)) {
                    last_ip_check = Some(Instant::now());
                    if let (Some(wifi), Some(mobile)) =
                        (iface_of(status, "wifi"), iface_of(status, "mobile"))
                    {
                        spawn_ip_check(wifi, mobile, socket.clone(), Arc::clone(&last_warned));
                    }
                }
            } else {
                last_ip_check = None;
            }
        }
        let _ = tray_handle
            .update(|tray| update_tray(tray, status.as_ref()))
            .await;
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    rust_i18n::set_locale("cs");
    let socket = socket_path();
    let tray = SpojkaTray {
        socket: socket.clone(),
        state: TrayState::DaemonDown,
        summary: t!("daemon_down").into(),
        enabled: false,
        mode: Mode::Both,
        last_status: None,
    };
    let handle = match tray.spawn().await {
        Ok(handle) => handle,
        Err(err) => {
            eprintln!("spojka-tray: cannot register StatusNotifierItem: {err}");
            eprintln!("spojka-tray: is the xfce4-panel systray plugin enabled?");
            std::process::exit(1);
        }
    };
    poll_loop(handle, socket).await;
}
