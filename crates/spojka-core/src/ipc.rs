//! Fixed commands accepted by spojkad over `/run/spojka/spojka.sock`,
//! status JSON schema shared by daemon/CLI/GUI/tray, and a small client.

use std::io::{self, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::Duration;

use serde::{Deserialize, Serialize};

pub const DEFAULT_CONFIG: &str = "/etc/spojka/spojka.conf";
pub const DEFAULT_RUN_DIR: &str = "/run/spojka";
pub const DEFAULT_SOCKET: &str = "/run/spojka/spojka.sock";

/// Routing mode while Spojka is active.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    Both,
    Backup,
    Wifi,
    Mobile,
}

impl Mode {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "both" => Some(Self::Both),
            "backup" => Some(Self::Backup),
            "wifi" => Some(Self::Wifi),
            "mobile" => Some(Self::Mobile),
            _ => None,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Both => "both",
            Self::Backup => "backup",
            Self::Wifi => "wifi",
            Self::Mobile => "mobile",
        }
    }
}

/// What should stay preferred after disconnecting Spojka.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LeaveTarget {
    System,
    Wifi,
    Mobile,
}

impl LeaveTarget {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "system" => Some(Self::System),
            "wifi" => Some(Self::Wifi),
            "mobile" => Some(Self::Mobile),
            _ => None,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::Wifi => "wifi",
            Self::Mobile => "mobile",
        }
    }
}

/// The complete set of daemon commands; no free-form input is accepted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Command {
    Status,
    On,
    Off,
    Mode(Mode),
    Leave(LeaveTarget),
}

impl Command {
    pub fn parse(line: &str) -> Option<Self> {
        match line.trim() {
            "status" => Some(Self::Status),
            "on" => Some(Self::On),
            "off" => Some(Self::Off),
            "mode both" => Some(Self::Mode(Mode::Both)),
            "mode backup" => Some(Self::Mode(Mode::Backup)),
            "mode wifi" => Some(Self::Mode(Mode::Wifi)),
            "mode mobile" => Some(Self::Mode(Mode::Mobile)),
            "leave system" => Some(Self::Leave(LeaveTarget::System)),
            "leave wifi" => Some(Self::Leave(LeaveTarget::Wifi)),
            "leave mobile" => Some(Self::Leave(LeaveTarget::Mobile)),
            _ => None,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Status => "status",
            Self::On => "on",
            Self::Off => "off",
            Self::Mode(Mode::Both) => "mode both",
            Self::Mode(Mode::Backup) => "mode backup",
            Self::Mode(Mode::Wifi) => "mode wifi",
            Self::Mode(Mode::Mobile) => "mode mobile",
            Self::Leave(LeaveTarget::System) => "leave system",
            Self::Leave(LeaveTarget::Wifi) => "leave wifi",
            Self::Leave(LeaveTarget::Mobile) => "leave mobile",
        }
    }
}

/// One link in the `status` response.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinkStatus {
    pub id: String,
    pub iface: Option<String>,
    pub gateway: Option<String>,
    pub subnet: Option<String>,
    pub table: u32,
    pub mark: String,
    pub weight: u8,
    pub healthy: bool,
    pub state: String,
    pub failures: u8,
    pub successes: u8,
    #[serde(default)]
    pub latency_ms: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Status {
    pub ok: bool,
    pub enabled: bool,
    pub applied: bool,
    pub reject_ipv6: bool,
    #[serde(default = "default_mode")]
    pub mode: Mode,
    #[serde(default)]
    pub leave: Option<String>,
    #[serde(default)]
    pub links: Vec<LinkStatus>,
}

fn default_mode() -> Mode {
    Mode::Both
}

impl Status {
    pub fn parse(text: &str) -> Option<Self> {
        serde_json::from_str(text).ok()
    }

    pub fn link(&self, id: &str) -> Option<&LinkStatus> {
        self.links.iter().find(|link| link.id == id)
    }
}

/// Generic OK/error response for non-status commands.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reply {
    pub ok: bool,
    #[serde(default)]
    pub result: Option<String>,
    #[serde(default)]
    pub error: Option<String>,
}

impl Reply {
    pub fn parse(text: &str) -> Option<Self> {
        serde_json::from_str(text).ok()
    }
}

/// Send one fixed command to the daemon socket and return the JSON line.
pub fn request(socket: &Path, command: Command) -> io::Result<String> {
    let mut stream = UnixStream::connect(socket)?;
    let timeout = Duration::from_secs(2);
    stream.set_read_timeout(Some(timeout))?;
    stream.set_write_timeout(Some(timeout))?;
    stream.write_all(command.as_str().as_bytes())?;
    stream.write_all(b"\n")?;
    let mut buf = [0u8; 4096];
    let mut out = String::new();
    loop {
        let n = stream.read(&mut buf)?;
        if n == 0 {
            break;
        }
        out.push_str(&String::from_utf8_lossy(&buf[..n]));
        if out.ends_with('\n') {
            break;
        }
    }
    Ok(out)
}

/// Socket path from `SPOJKA_SOCKET` (tests/dev) or the system default.
pub fn socket_path() -> std::path::PathBuf {
    std::env::var_os("SPOJKA_SOCKET")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::path::PathBuf::from(DEFAULT_SOCKET))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_only_known_commands() {
        assert_eq!(Command::parse("status\n"), Some(Command::Status));
        assert_eq!(Command::parse(" on "), Some(Command::On));
        assert_eq!(Command::parse("off"), Some(Command::Off));
        assert_eq!(
            Command::parse("mode backup"),
            Some(Command::Mode(Mode::Backup))
        );
        assert_eq!(
            Command::parse("leave wifi"),
            Some(Command::Leave(LeaveTarget::Wifi))
        );
        assert_eq!(Command::parse("on; rm -rf /"), None);
        assert_eq!(Command::parse("mode turbo"), None);
        assert_eq!(Command::parse("leave both"), None);
        assert_eq!(Command::parse(""), None);
        assert_eq!(Command::parse("STATUS"), None);
    }

    #[test]
    fn commands_roundtrip() {
        for cmd in [
            Command::Status,
            Command::On,
            Command::Off,
            Command::Mode(Mode::Both),
            Command::Mode(Mode::Backup),
            Command::Mode(Mode::Wifi),
            Command::Mode(Mode::Mobile),
            Command::Leave(LeaveTarget::System),
            Command::Leave(LeaveTarget::Wifi),
            Command::Leave(LeaveTarget::Mobile),
        ] {
            assert_eq!(Command::parse(cmd.as_str()), Some(cmd));
        }
    }

    #[test]
    fn status_roundtrip() {
        let text = r#"{"ok":true,"enabled":true,"applied":true,"reject_ipv6":true,"mode":"backup","leave":null,"links":[{"id":"wifi","iface":"wlan5","gateway":"192.168.88.1","subnet":"192.168.88.0/24","table":101,"mark":"0x101","weight":50,"healthy":true,"state":"active","failures":0,"successes":0,"latency_ms":12}]}"#;
        let status = Status::parse(text).unwrap();
        assert_eq!(status.mode, Mode::Backup);
        assert_eq!(status.link("wifi").unwrap().latency_ms, Some(12));
        assert!(status.link("mobile").is_none());
    }
}
