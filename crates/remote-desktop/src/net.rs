//! The networks this computer is on, as Listen On names them, and their
//! addresses: Tailscale by its interface or its address ranges, Wi-Fi by
//! the network's name (from NetworkManager), Ethernet for any wired
//! link. Other links (bridges, containers' links, other VPNs) are none of
//! these, and Remote Desktop never answers on them.

use std::{
    collections::BTreeMap,
    net::IpAddr,
};

use olo_pal_core::net::{NetInterfaceInfo, NetTopologyProvider, NetTopologyProviderTrait as _};
use olo_protocol::remote_desktop::Network;

/// Whether `ip` is in Tailscale's ranges (100.64.0.0/10, the shared
/// address space it takes its IPv4 addresses from, and fd7a:115c:a1e0::/48).
pub fn tailscale_address(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let o = v4.octets();
            o[0] == 100 && (o[1] & 0xc0) == 64
        }
        IpAddr::V6(v6) => {
            let s = v6.segments();
            s[0] == 0xfd7a && s[1] == 0x115c && s[2] == 0xa1e0
        }
    }
}

/// An address that can't be listened on from another device: loopback,
/// unspecified, or IPv6's link-local (which needs a scope).
fn reachable(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => !(v4.is_loopback() || v4.is_unspecified() || v4.is_link_local()),
        IpAddr::V6(v6) => !(v6.is_loopback() || v6.is_unspecified() || (v6.segments()[0] & 0xffc0) == 0xfe80),
    }
}

fn is_virtual_interface(name: &str) -> bool {
    name.starts_with("veth")
        || name.starts_with("docker")
        || name.starts_with("br-")
        || name.starts_with("virbr")
        || name.starts_with("wg")
        || name.starts_with("tun")
        || name.starts_with("tap")
        || name.starts_with("podman")
        || name.starts_with("cni")
}

/// The network `iface` is, with the Wi-Fi network's name where
/// NetworkManager gave it (`wifi`: each adapter's interface and the name
/// of the network it joined).
fn classify(iface: &NetInterfaceInfo, ip: IpAddr, wifi: &[(String, String)]) -> Option<Network> {
    if iface.name.starts_with("tailscale") || tailscale_address(ip) {
        return Some(Network::Tailscale);
    }
    if iface.is_wireless {
        // (A Wi-Fi network is known by its name; without it, it can't be
        // ticked, so nothing answers on it.)
        return wifi.iter().find(|(i, _)| i == &iface.name).map(|(_, ssid)| Network::Wifi { ssid: ssid.clone() });
    }
    // A wired adapter: physical Ethernet (bridges, veth pairs and tunnels excluded).
    (iface.speed_mbps.is_some() && !is_virtual_interface(&iface.name)).then_some(Network::Ethernet)
}

/// Every network the computer is on now, each with its addresses:
/// only links that are up and running.
pub fn present(wifi: &[(String, String)]) -> BTreeMap<Network, Vec<IpAddr>> {
    let mut out: BTreeMap<Network, Vec<IpAddr>> = BTreeMap::new();
    let Ok(interfaces) = NetTopologyProvider::list_interfaces() else {
        return out;
    };
    for iface in interfaces {
        if !iface.is_up || iface.carrier == Some(false) || iface.is_loopback {
            continue;
        }
        for ip in &iface.addresses {
            if !reachable(*ip) {
                continue;
            }
            if let Some(network) = classify(&iface, *ip, wifi) {
                let addresses = out.entry(network).or_default();
                if !addresses.contains(ip) {
                    addresses.push(*ip);
                }
            }
        }
    }
    for addresses in out.values_mut() {
        // IPv4 first: the address people read and type.
        addresses.sort_by_key(|ip| (ip.is_ipv6(), *ip));
    }
    out
}

pub use olo_kit_base::remote_desktop::network as label;
