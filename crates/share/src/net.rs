use std::{collections::HashSet, net::Ipv4Addr};
use windows::{
    core::PWSTR,
    Win32::{
        Foundation::ERROR_BUFFER_OVERFLOW,
        NetworkManagement::{IpHelper::*, Ndis::IfOperStatusUp},
        Networking::WinSock::{AF_INET, SOCKADDR_IN},
    },
};

fn virtual_adapter(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    [
        "virtual",
        "vethernet",
        "hyper-v",
        "wsl",
        "vpn",
        "bluetooth",
        "tap-",
        "tunnel",
        "vmware",
        "tailscale",
        "wireguard",
        "zerotier",
        "docker",
        "loopback",
        "wan miniport",
    ]
    .iter()
    .any(|s| lower.contains(s))
}

/// Active IPv4 addresses with friendly names, physical networks with a gateway first.
pub fn addresses() -> Vec<(Ipv4Addr, String)> {
    let flags = GAA_FLAG_INCLUDE_GATEWAYS
        | GAA_FLAG_SKIP_ANYCAST
        | GAA_FLAG_SKIP_MULTICAST
        | GAA_FLAG_SKIP_DNS_SERVER;
    let mut bytes = 15 * 1024u32;
    for _ in 0..4 {
        if bytes == 0 || bytes > 16 * 1024 * 1024 {
            break;
        }
        let mut buf = vec![0u64; (bytes as usize).div_ceil(8)];
        let mut next = buf.as_mut_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>();
        let mut rows = Vec::new();
        // The linked lists and strings all live in buf until the enumeration finishes.
        unsafe {
            let rc = GetAdaptersAddresses(AF_INET.0 as u32, flags, None, Some(next), &mut bytes);
            if rc == ERROR_BUFFER_OVERFLOW.0 {
                continue;
            }
            if rc != 0 {
                break;
            }
            let string = |p: PWSTR| {
                if p.is_null() {
                    String::new()
                } else {
                    p.to_string().unwrap_or_default()
                }
            };
            while let Some(a) = next.as_ref() {
                next = a.Next;
                if a.OperStatus != IfOperStatusUp || a.IfType == IF_TYPE_SOFTWARE_LOOPBACK {
                    continue;
                }
                let desc = string(a.Description);
                let mut name = string(a.FriendlyName);
                if name.is_empty() {
                    name = desc.clone()
                }
                let other = !matches!(a.IfType, IF_TYPE_ETHERNET_CSMACD | IF_TYPE_IEEE80211)
                    || virtual_adapter(&desc)
                    || virtual_adapter(&name);
                let mut ptr = a.FirstUnicastAddress;
                while let Some(item) = ptr.as_ref() {
                    ptr = item.Next;
                    if item.Address.iSockaddrLength < size_of::<SOCKADDR_IN>() as i32 {
                        continue;
                    }
                    let Some(sa) = item.Address.lpSockaddr.cast::<SOCKADDR_IN>().as_ref() else {
                        continue;
                    };
                    if sa.sin_family != AF_INET {
                        continue;
                    }
                    let ip = Ipv4Addr::from(sa.sin_addr.S_un.S_addr.to_ne_bytes());
                    if !ip.is_loopback() && !ip.is_unspecified() && !ip.is_link_local() {
                        rows.push((
                            (other, a.FirstGatewayAddress.is_null(), a.Ipv4Metric),
                            ip,
                            name.clone(),
                        ));
                    }
                }
            }
        }
        rows.sort_by_key(|r| r.0);
        let mut seen = HashSet::new();
        return rows
            .into_iter()
            .filter(|r| seen.insert(r.1))
            .map(|(_, ip, name)| (ip, name))
            .collect();
    }
    Vec::new()
}
