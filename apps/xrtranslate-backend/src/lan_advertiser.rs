//! mDNS advertisement and LAN IPv4 discovery helpers for `xrtranslate-backend`.

use std::{
    collections::HashMap,
    net::{IpAddr, Ipv4Addr},
    sync::Mutex,
    time::Duration,
};

use mdns_sd::{ServiceDaemon, ServiceInfo};
use tracing::{info, warn};
use xrtranslate_config::ServerIdentity;
use xrtranslate_protocol::{DISCOVERY_SERVICE_TYPE, PROTOCOL_VERSION};

/// Returns true if an IPv4 address is suitable for advertising to LAN peers.
pub fn is_usable_lan_ipv4(ip: Ipv4Addr) -> bool {
    if ip.is_loopback() || ip.is_link_local() || ip.is_unspecified() || ip.is_multicast() {
        return false;
    }
    let octets = ip.octets();
    // Only advertise genuine RFC1918 private LAN subnets or Tailscale/CGNAT (100.64.0.0/10);
    // never advertise Mihomo/Clash TUN virtual interfaces (e.g. 28.0.0.1 or 198.18.0.0/15).
    let is_rfc1918 = (octets[0] == 192 && octets[1] == 168)
        || octets[0] == 10
        || (octets[0] == 172 && (16..=31).contains(&octets[1]));
    let is_tailscale = octets[0] == 100 && (64..=127).contains(&octets[1]);
    is_rfc1918 || is_tailscale
}

fn lan_ip_priority(ip: Ipv4Addr) -> u8 {
    let octets = ip.octets();
    if octets[0] == 192 && octets[1] == 168 {
        0
    } else if octets[0] == 10 {
        1
    } else if octets[0] == 172 && (16..=31).contains(&octets[1]) {
        2
    } else {
        3
    }
}

/// Enumerates local non-loopback IPv4 addresses sorted with standard LAN ranges first.
pub fn local_lan_ipv4_addresses() -> Vec<Ipv4Addr> {
    let Ok(interfaces) = if_addrs::get_if_addrs() else {
        return Vec::new();
    };
    let mut ips: Vec<Ipv4Addr> = interfaces
        .into_iter()
        .filter_map(|iface| match iface.addr.ip() {
            IpAddr::V4(v4) if is_usable_lan_ipv4(v4) => Some(v4),
            _ => None,
        })
        .collect();
    ips.sort_by_key(|ip| (lan_ip_priority(*ip), *ip));
    ips.dedup();
    ips
}

/// Keeps `_xrtranslate._tcp.local.` registered on the LAN while the backend runs.
pub struct LanAdvertiser {
    daemon: ServiceDaemon,
    port: u16,
    current_fullname: Mutex<Option<String>>,
}

impl LanAdvertiser {
    pub fn start(identity: &ServerIdentity, port: u16) -> Result<Self, String> {
        let daemon = ServiceDaemon::new()
            .map_err(|error| format!("Cannot start LAN mDNS advertiser: {error}"))?;
        let advertiser = Self {
            daemon,
            port,
            current_fullname: Mutex::new(None),
        };
        advertiser.register_identity(identity)?;
        Ok(advertiser)
    }

    pub fn update_identity(&self, identity: &ServerIdentity) -> Result<(), String> {
        self.register_identity(identity)
    }

    fn register_identity(&self, identity: &ServerIdentity) -> Result<(), String> {
        let short_id: String = identity
            .instance_id
            .chars()
            .filter(|ch| ch.is_ascii_alphanumeric())
            .take(8)
            .collect();
        let suffix = if short_id.is_empty() {
            "host"
        } else {
            short_id.as_str()
        };
        let instance_name = format!("XRTranslate-{suffix}");
        let hostname = format!("xrtranslate-{suffix}.local.");
        let mut properties = HashMap::new();
        properties.insert("id".to_owned(), identity.instance_id.clone());
        properties.insert("name".to_owned(), identity.display_name.clone());
        properties.insert("proto".to_owned(), PROTOCOL_VERSION.to_string());
        properties.insert("ver".to_owned(), env!("CARGO_PKG_VERSION").to_owned());
        properties.insert("ws".to_owned(), "/ws".to_owned());

        let ips: Vec<IpAddr> = local_lan_ipv4_addresses()
            .into_iter()
            .map(IpAddr::V4)
            .collect();
        let info = if ips.is_empty() {
            ServiceInfo::new(
                DISCOVERY_SERVICE_TYPE,
                &instance_name,
                &hostname,
                "",
                self.port,
                Some(properties),
            )
            .map_err(|error| error.to_string())?
            .enable_addr_auto()
        } else {
            ServiceInfo::new(
                DISCOVERY_SERVICE_TYPE,
                &instance_name,
                &hostname,
                ips.as_slice(),
                self.port,
                Some(properties),
            )
            .map_err(|error| error.to_string())?
        };
        let fullname = info.get_fullname().to_owned();
        if let Err(error) = self.daemon.register(info) {
            return Err(format!("Cannot register mDNS service: {error}"));
        }
        *self
            .current_fullname
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = Some(fullname.clone());
        info!(%fullname, port = self.port, ips = ?ips, "LAN mDNS service advertised");
        Ok(())
    }

    pub fn shutdown(&self) {
        let fullname = self
            .current_fullname
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take();
        if let Some(name) = fullname
            && let Err(error) = self.daemon.unregister(&name)
        {
            warn!(%error, "Failed to unregister LAN mDNS service");
        }
        if let Ok(done) = self.daemon.shutdown() {
            let _ = done.recv_timeout(Duration::from_millis(400));
        }
    }
}

impl Drop for LanAdvertiser {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn usable_lan_ipv4_filters_loopback_link_local_and_fake_ip() {
        assert!(!is_usable_lan_ipv4(Ipv4Addr::new(127, 0, 0, 1)));
        assert!(!is_usable_lan_ipv4(Ipv4Addr::new(169, 254, 10, 2)));
        assert!(!is_usable_lan_ipv4(Ipv4Addr::new(198, 18, 0, 1)));
        assert!(!is_usable_lan_ipv4(Ipv4Addr::new(198, 19, 255, 254)));
        assert!(!is_usable_lan_ipv4(Ipv4Addr::new(28, 0, 0, 1)));
        assert!(is_usable_lan_ipv4(Ipv4Addr::new(192, 168, 1, 25)));
        assert!(is_usable_lan_ipv4(Ipv4Addr::new(10, 0, 0, 8)));
        assert!(is_usable_lan_ipv4(Ipv4Addr::new(100, 90, 1, 4)));
    }
}
