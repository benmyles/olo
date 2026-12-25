//! Kernel-level network topology, route monitoring, and TCP socket statistics.
//!
//! Replaces direct `AF_NETLINK(NETLINK_ROUTE)` and `/sys/class/net` access on
//! Linux; maps cleanly to `PF_ROUTE` and `getifaddrs` on BSD.

use std::{net::IpAddr, time::Duration};

use serde::{Deserialize, Serialize};

use crate::PalResult;

/// Network interface link metadata.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetInterfaceInfo {
    pub index: u32,
    pub name: String,
    pub is_up: bool,
    pub is_loopback: bool,
    pub is_wireless: bool,
    pub carrier: Option<bool>,
    pub mac_address: Option<String>,
    pub speed_mbps: Option<u32>,
    pub mtu: Option<u32>,
    pub addresses: Vec<IpAddr>,
}

/// Resolved outbound route to a destination address.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RouteInfo {
    pub interface: String,
    pub interface_index: u32,
    pub gateway: Option<IpAddr>,
    pub pref_src: Option<IpAddr>,
}

/// Kind of network topology change emitted by `RouteWatcher`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NetChangeEvent {
    LinkChanged,
    AddressChanged,
    RouteChanged,
    Overflow,
}

/// TCP connection kernel statistics (`TCP_INFO`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TcpMetrics {
    pub rtt_us: u32,
    pub rtt_var_us: u32,
    pub bytes_acked: u64,
    pub bytes_received: u64,
    pub retransmits: u32,
}

/// Stateless network interface & routing queries (ZST).
pub trait NetTopologyProvider {
    fn list_interfaces() -> PalResult<Vec<NetInterfaceInfo>>;
    fn route_for(destination: IpAddr) -> PalResult<Option<RouteInfo>>;
    fn available_congestion_controls() -> PalResult<Vec<String>>;
    fn active_congestion_control() -> PalResult<Option<String>>;
}

/// Event-driven link/address/route change watcher (Linux `NETLINK_ROUTE`, BSD `PF_ROUTE`).
pub trait RouteWatcher: Sized + Send {
    fn open() -> PalResult<Self>;
    fn wake(&self) -> PalResult<()>;
    fn wait_event(&self, timeout: Option<Duration>) -> PalResult<Option<NetChangeEvent>>;
}

/// TCP socket statistics lookup (ZST).
pub trait SocketStatsProvider {
    fn tcp_metrics(stream: &std::net::TcpStream) -> PalResult<TcpMetrics>;
}
