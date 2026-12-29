//! Read-only iwd state via D-Bus (`net.connman.iwd`).
//!
//! Spojka never drives iwd: no agent, no connect/disconnect, no config
//! changes. It only asks which station is connected to which SSID.

use std::collections::HashMap;
use std::time::Duration;

use zbus::fdo::{ManagedObjects, ObjectManagerProxy};
use zbus::names::OwnedInterfaceName;
use zbus::{Connection, OwnedObjectPath, OwnedVariant};

const IWD: &str = "net.connman.iwd";
const IWD_DEVICE: &str = "net.connman.iwd.Device";
const IWD_STATION: &str = "net.connman.iwd.Station";
const IWD_NETWORK: &str = "net.connman.iwd.Network";

fn iface_props<'a>(
    ifaces: &'a HashMap<OwnedInterfaceName, HashMap<String, OwnedVariant>>,
    name: &str,
) -> Option<&'a HashMap<String, OwnedVariant>> {
    ifaces
        .iter()
        .find(|(iface, _)| iface.as_str() == name)
        .map(|(_, props)| props)
}

fn get_str(props: &HashMap<String, OwnedVariant>, key: &str) -> Option<String> {
    props
        .get(key)
        .and_then(|v| <&str>::try_from(v).ok())
        .map(str::to_string)
}

fn get_path(props: &HashMap<String, OwnedVariant>, key: &str) -> Option<OwnedObjectPath> {
    props.get(key).and_then(|v| {
        v.try_clone()
            .ok()
            .and_then(|owned| OwnedObjectPath::try_from(owned).ok())
    })
}

/// All iwd stations as `(interface, connected SSID or None)`.
/// Returns an error when iwd or the system bus is unavailable.
pub async fn stations() -> Result<Vec<(String, Option<String>)>, String> {
    let future = async {
        let conn = Connection::system()
            .await
            .map_err(|err| format!("system bus: {err}"))?;
        let manager = ObjectManagerProxy::builder(&conn)
            .destination(IWD)
            .path("/")
            .build()
            .await
            .map_err(|err| err.to_string())?;
        let objects: ManagedObjects = manager
            .get_managed_objects()
            .await
            .map_err(|err| err.to_string())?;
        Ok::<_, String>(parse_stations(&objects))
    };
    match tokio::time::timeout(Duration::from_millis(800), future).await {
        Ok(result) => result,
        Err(_) => Err("iwd D-Bus timeout".into()),
    }
}

fn parse_stations(objects: &ManagedObjects) -> Vec<(String, Option<String>)> {
    let mut out = Vec::new();
    for (path, ifaces) in objects {
        let Some(dev) = iface_props(ifaces, IWD_DEVICE) else {
            continue;
        };
        let Some(station) = iface_props(ifaces, IWD_STATION) else {
            continue;
        };
        let Some(iface) = get_str(dev, "Name") else {
            continue;
        };
        let state = get_str(station, "State").unwrap_or_default();
        let mut ssid = None;
        if state == "connected"
            && let Some(net_path) = get_path(station, "ConnectedNetwork")
            && let Some(net) = objects
                .get(&net_path)
                .and_then(|ifaces| iface_props(ifaces, IWD_NETWORK))
        {
            ssid = get_str(net, "Name");
        }
        let _ = path;
        out.push((iface, ssid));
    }
    out
}
