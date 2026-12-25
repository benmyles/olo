//! Linux network topology (`/sys/class/net`, `AF_NETLINK(NETLINK_ROUTE)`, `TCP_INFO`).

use std::{
    collections::BTreeMap,
    fs, io,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, TcpStream},
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
    path::Path,
    time::Duration,
};

use olo_pal_core_api::{
    PalError, PalResult,
    net::{
        NetChangeEvent, NetInterfaceInfo, NetTopologyProvider as NetTopologyProviderTrait,
        RouteInfo, RouteWatcher as RouteWatcherTrait,
        SocketStatsProvider as SocketStatsProviderTrait, TcpMetrics,
    },
};

use crate::last_os_err;

fn read_str(path: impl AsRef<Path>) -> Option<String> {
    fs::read_to_string(path).ok().map(|s| s.trim().to_owned()).filter(|s| !s.is_empty())
}

#[derive(Debug, Default, Clone, Copy)]
pub struct NetTopologyProvider;

impl NetTopologyProviderTrait for NetTopologyProvider {
    fn list_interfaces() -> PalResult<Vec<NetInterfaceInfo>> {
        let mut addrs_by_if: BTreeMap<u32, Vec<IpAddr>> = BTreeMap::new();
        // SAFETY: getifaddrs allocates linked list freed with freeifaddrs below.
        let mut ifap: *mut libc::ifaddrs = std::ptr::null_mut();
        if unsafe { libc::getifaddrs(&mut ifap) } == 0 {
            let mut cur = ifap;
            while !cur.is_null() {
                // SAFETY: cur is valid node in getifaddrs list.
                let ifa = unsafe { &*cur };
                if !ifa.ifa_name.is_null() && !ifa.ifa_addr.is_null() {
                    let idx = unsafe { libc::if_nametoindex(ifa.ifa_name) };
                    let sa = unsafe { &*ifa.ifa_addr };
                    let ip = match sa.sa_family as i32 {
                        libc::AF_INET => {
                            let sin = unsafe { &*(ifa.ifa_addr as *const libc::sockaddr_in) };
                            Some(IpAddr::V4(Ipv4Addr::from(u32::from_be(sin.sin_addr.s_addr))))
                        }
                        libc::AF_INET6 => {
                            let sin6 = unsafe { &*(ifa.ifa_addr as *const libc::sockaddr_in6) };
                            Some(IpAddr::V6(Ipv6Addr::from(sin6.sin6_addr.s6_addr)))
                        }
                        _ => None,
                    };
                    if let Some(ip) = ip
                        && idx > 0
                    {
                        addrs_by_if.entry(idx).or_default().push(ip);
                    }
                }
                cur = ifa.ifa_next;
            }
            // SAFETY: ifap came from successful getifaddrs.
            unsafe { libc::freeifaddrs(ifap) };
        }
        let mut out = Vec::new();
        let Ok(rd) = fs::read_dir("/sys/class/net") else { return Ok(out) };
        for entry in rd.flatten() {
            let dir = entry.path();
            let name = entry.file_name().to_string_lossy().into_owned();
            let index = read_str(dir.join("ifindex")).and_then(|s| s.parse().ok()).unwrap_or(0);
            let flags = read_str(dir.join("flags"))
                .and_then(|s| u32::from_str_radix(s.trim_start_matches("0x"), 16).ok())
                .unwrap_or(0);
            let is_up = (flags & libc::IFF_UP as u32) != 0;
            let is_loopback = (flags & libc::IFF_LOOPBACK as u32) != 0;
            let is_wireless = dir.join("wireless").exists() || dir.join("phy80211").exists();
            let carrier = read_str(dir.join("carrier")).map(|s| s == "1");
            let mac_address = read_str(dir.join("address"));
            let speed_mbps = read_str(dir.join("speed")).and_then(|s| s.parse::<i32>().ok()).filter(|&v| v > 0).map(|v| v as u32);
            let mtu = read_str(dir.join("mtu")).and_then(|s| s.parse::<u32>().ok());
            let addresses = addrs_by_if.remove(&index).unwrap_or_default();
            out.push(NetInterfaceInfo {
                index,
                name,
                is_up,
                is_loopback,
                is_wireless,
                carrier,
                mac_address,
                speed_mbps,
                mtu,
                addresses,
            });
        }
        out.sort_by_key(|i| i.index);
        Ok(out)
    }

    fn route_for(destination: IpAddr) -> PalResult<Option<RouteInfo>> {
        // SAFETY: create NETLINK_ROUTE socket for a single RTM_GETROUTE query.
        let raw = unsafe { libc::socket(libc::AF_NETLINK, libc::SOCK_RAW | libc::SOCK_CLOEXEC, libc::NETLINK_ROUTE) };
        if raw < 0 {
            return Err(last_os_err());
        }
        let fd = unsafe { OwnedFd::from_raw_fd(raw) };
        let mut bind_addr: libc::sockaddr_nl = unsafe { std::mem::zeroed() };
        bind_addr.nl_family = libc::AF_NETLINK as u16;
        if unsafe { libc::bind(fd.as_raw_fd(), (&bind_addr as *const libc::sockaddr_nl).cast(), std::mem::size_of::<libc::sockaddr_nl>() as u32) } < 0 {
            return Err(last_os_err());
        }
        let mut body = vec![0u8; 12];
        let octets: Vec<u8> = match destination {
            IpAddr::V4(a) => {
                body[0] = libc::AF_INET as u8;
                body[1] = 32;
                a.octets().to_vec()
            }
            IpAddr::V6(a) => {
                body[0] = libc::AF_INET6 as u8;
                body[1] = 128;
                a.octets().to_vec()
            }
        };
        let alen = 4 + octets.len();
        body.extend_from_slice(&(alen as u16).to_ne_bytes());
        body.extend_from_slice(&1u16.to_ne_bytes()); // RTA_DST
        body.extend_from_slice(&octets);
        body.resize((body.len() + 3) & !3, 0);

        let len = 16 + body.len();
        let mut msg = Vec::with_capacity(len);
        msg.extend_from_slice(&(len as u32).to_ne_bytes());
        msg.extend_from_slice(&26u16.to_ne_bytes()); // RTM_GETROUTE
        msg.extend_from_slice(&(libc::NLM_F_REQUEST as u16).to_ne_bytes());
        msg.extend_from_slice(&1u32.to_ne_bytes());
        msg.extend_from_slice(&0u32.to_ne_bytes());
        msg.extend_from_slice(&body);
        let mut to: libc::sockaddr_nl = unsafe { std::mem::zeroed() };
        to.nl_family = libc::AF_NETLINK as u16;
        if unsafe { libc::sendto(fd.as_raw_fd(), msg.as_ptr().cast(), msg.len(), 0, (&to as *const libc::sockaddr_nl).cast(), std::mem::size_of::<libc::sockaddr_nl>() as u32) } < 0 {
            return Err(last_os_err());
        }
        let mut buf = vec![0u8; 1 << 16];
        let n = loop {
            let r = unsafe { libc::recv(fd.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len(), 0) };
            if r >= 0 {
                break r as usize;
            }
            let e = io::Error::last_os_error();
            if e.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(PalError::from_io(e));
        };
        let mut slice = &buf[..n];
        while slice.len() >= 16 {
            let mlen = u32::from_ne_bytes(slice[0..4].try_into().unwrap()) as usize;
            if mlen < 16 || mlen > slice.len() {
                break;
            }
            let kind = u16::from_ne_bytes(slice[4..6].try_into().unwrap());
            let payload = &slice[16..mlen];
            if kind == 2 && payload.len() >= 4 {
                let code = i32::from_ne_bytes(payload[0..4].try_into().unwrap());
                if code < 0 {
                    let err = io::Error::from_raw_os_error(-code);
                    if matches!(err.raw_os_error(), Some(libc::ENETUNREACH | libc::EHOSTUNREACH | libc::ESRCH | libc::EINVAL)) {
                        return Ok(None);
                    }
                    return Err(PalError::from_io(err));
                }
            }
            if kind == 24 && payload.len() >= 12 {
                let family = payload[0] as i32;
                let mut oif = 0u32;
                let mut gateway = None;
                let mut pref_src = None;
                let mut a = &payload[12..];
                while a.len() >= 4 {
                    let rlen = u16::from_ne_bytes([a[0], a[1]]) as usize;
                    let rtype = u16::from_ne_bytes([a[2], a[3]]);
                    if rlen < 4 || rlen > a.len() {
                        break;
                    }
                    let v = &a[4..rlen];
                    let parse_ip = |bytes: &[u8]| -> Option<IpAddr> {
                        if family == libc::AF_INET && bytes.len() == 4 {
                            Some(IpAddr::V4(Ipv4Addr::from(<[u8; 4]>::try_from(bytes).ok()?)))
                        } else if family == libc::AF_INET6 && bytes.len() == 16 {
                            Some(IpAddr::V6(Ipv6Addr::from(<[u8; 16]>::try_from(bytes).ok()?)))
                        } else {
                            None
                        }
                    };
                    match rtype {
                        4 if v.len() >= 4 => oif = u32::from_ne_bytes(v[0..4].try_into().unwrap()),
                        5 => gateway = parse_ip(v),
                        7 => pref_src = parse_ip(v),
                        _ => {}
                    }
                    a = &a[((rlen + 3) & !3).min(a.len())..];
                }
                if oif > 0 {
                    let mut name_buf = [0 as libc::c_char; libc::IFNAMSIZ];
                    let interface = if unsafe { libc::if_indextoname(oif, name_buf.as_mut_ptr()) }.is_null() {
                        oif.to_string()
                    } else {
                        unsafe { std::ffi::CStr::from_ptr(name_buf.as_ptr()) }.to_string_lossy().into_owned()
                    };
                    return Ok(Some(RouteInfo { interface, interface_index: oif, gateway, pref_src }));
                }
            }
            slice = &slice[((mlen + 3) & !3).min(slice.len())..];
        }
        Ok(None)
    }

    fn available_congestion_controls() -> PalResult<Vec<String>> {
        let text = fs::read_to_string("/proc/sys/net/ipv4/tcp_available_congestion_control")
            .map_err(PalError::from_io)?;
        Ok(text.split_whitespace().map(str::to_owned).collect())
    }

    fn active_congestion_control() -> PalResult<Option<String>> {
        Ok(read_str("/proc/sys/net/ipv4/tcp_congestion_control"))
    }
}

const GROUPS: u32 = libc::RTMGRP_LINK as u32
    | libc::RTMGRP_IPV4_IFADDR as u32
    | libc::RTMGRP_IPV4_ROUTE as u32
    | libc::RTMGRP_IPV6_IFADDR as u32
    | libc::RTMGRP_IPV6_ROUTE as u32;

#[derive(Debug)]
pub struct RouteWatcher {
    fd: OwnedFd,
    wake_fd: OwnedFd,
}

impl RouteWatcherTrait for RouteWatcher {
    fn open() -> PalResult<Self> {
        // SAFETY: create nonblocking close-on-exec NETLINK_ROUTE socket.
        let raw = unsafe { libc::socket(libc::AF_NETLINK, libc::SOCK_RAW | libc::SOCK_CLOEXEC | libc::SOCK_NONBLOCK, libc::NETLINK_ROUTE) };
        if raw < 0 {
            return Err(last_os_err());
        }
        let fd = unsafe { OwnedFd::from_raw_fd(raw) };
        let mut addr: libc::sockaddr_nl = unsafe { std::mem::zeroed() };
        addr.nl_family = libc::AF_NETLINK as u16;
        addr.nl_groups = GROUPS;
        // SAFETY: bind sockaddr_nl on our freshly opened netlink socket.
        if unsafe { libc::bind(fd.as_raw_fd(), (&addr as *const libc::sockaddr_nl).cast(), std::mem::size_of::<libc::sockaddr_nl>() as u32) } < 0 {
            return Err(last_os_err());
        }
        let size: libc::c_int = 1 << 20;
        // SAFETY: increase receive buffer so route bursts don't drop.
        unsafe {
            libc::setsockopt(
                fd.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_RCVBUF,
                (&size as *const libc::c_int).cast(),
                std::mem::size_of::<libc::c_int>() as u32,
            );
        }
        // SAFETY: create nonblocking close-on-exec eventfd for explicit wakeups.
        let wraw = unsafe { libc::eventfd(0, libc::EFD_NONBLOCK | libc::EFD_CLOEXEC) };
        if wraw < 0 {
            return Err(last_os_err());
        }
        let wake_fd = unsafe { OwnedFd::from_raw_fd(wraw) };
        Ok(Self { fd, wake_fd })
    }

    fn wake(&self) -> PalResult<()> {
        let one: u64 = 1;
        // SAFETY: write 8-byte counter increment to eventfd.
        let rc = unsafe { libc::write(self.wake_fd.as_raw_fd(), (&one as *const u64).cast(), 8) };
        if rc >= 0 || io::Error::last_os_error().kind() == io::ErrorKind::WouldBlock {
            Ok(())
        } else {
            Err(last_os_err())
        }
    }

    fn wait_event(&self, timeout: Option<Duration>) -> PalResult<Option<NetChangeEvent>> {
        let ms = match timeout {
            None => -1,
            Some(d) => d.as_millis().min(libc::c_int::MAX as u128) as libc::c_int,
        };
        let mut pfds = [
            libc::pollfd { fd: self.fd.as_raw_fd(), events: libc::POLLIN, revents: 0 },
            libc::pollfd { fd: self.wake_fd.as_raw_fd(), events: libc::POLLIN, revents: 0 },
        ];
        loop {
            // SAFETY: pfds points to two valid pollfd structs.
            let n = unsafe { libc::poll(pfds.as_mut_ptr(), 2, ms) };
            if n < 0 {
                let err = io::Error::last_os_error();
                if err.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(PalError::from_io(err));
            }
            if n == 0 {
                return Ok(None);
            }
            if pfds[1].revents & libc::POLLIN != 0 {
                let mut drain = 0u64;
                // SAFETY: drain eventfd counter.
                unsafe { libc::read(self.wake_fd.as_raw_fd(), (&mut drain as *mut u64).cast(), 8) };
                if pfds[0].revents & libc::POLLIN == 0 {
                    return Ok(None);
                }
            }
            let mut buf = [0u8; 4096];
            // SAFETY: recv into stack buffer.
            let r = unsafe { libc::recv(self.fd.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len(), libc::MSG_DONTWAIT) };
            if r < 0 {
                let err = io::Error::last_os_error();
                if err.raw_os_error() == Some(libc::ENOBUFS) {
                    return Ok(Some(NetChangeEvent::Overflow));
                }
                if err.kind() == io::ErrorKind::WouldBlock {
                    return Ok(None);
                }
                return Err(PalError::from_io(err));
            }
            if r >= 6 {
                let kind = u16::from_ne_bytes([buf[4], buf[5]]);
                return Ok(Some(match kind {
                    16 | 17 => NetChangeEvent::LinkChanged,
                    20 | 21 => NetChangeEvent::AddressChanged,
                    _ => NetChangeEvent::RouteChanged,
                }));
            }
            return Ok(Some(NetChangeEvent::RouteChanged));
        }
    }
}

#[derive(Debug, Default, Clone, Copy)]
pub struct SocketStatsProvider;

impl SocketStatsProviderTrait for SocketStatsProvider {
    fn tcp_metrics(stream: &TcpStream) -> PalResult<TcpMetrics> {
        let mut info = std::mem::MaybeUninit::<libc::tcp_info>::zeroed();
        let mut len = std::mem::size_of::<libc::tcp_info>() as libc::socklen_t;
        // SAFETY: getsockopt(IPPROTO_TCP, TCP_INFO) initializes info.
        let rc = unsafe {
            libc::getsockopt(
                stream.as_raw_fd(),
                libc::IPPROTO_TCP,
                libc::TCP_INFO,
                info.as_mut_ptr().cast(),
                &mut len,
            )
        };
        if rc != 0 {
            return Err(last_os_err());
        }
        // SAFETY: getsockopt succeeded.
        let info = unsafe { info.assume_init() };
        Ok(TcpMetrics {
            rtt_us: info.tcpi_rtt,
            rtt_var_us: info.tcpi_rttvar,
            bytes_acked: info.tcpi_bytes_acked,
            bytes_received: info.tcpi_bytes_received,
            retransmits: info.tcpi_total_retrans,
        })
    }
}
