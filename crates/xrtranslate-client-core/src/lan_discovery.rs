//! Cross-platform LAN backend discovery, health probing, and multi-NIC deduplication.

use std::{
    collections::HashMap,
    time::{Duration, Instant},
};

use xrtranslate_protocol::{HealthResponse, PROTOCOL_VERSION};

pub use crate::saved_servers::DiscoveredServer;

/// Merges multi-NIC candidates sharing the same `instance_id`, retaining the lowest RTT address.
pub fn deduplicate_by_instance_id(candidates: Vec<DiscoveredServer>) -> Vec<DiscoveredServer> {
    let mut best: HashMap<String, DiscoveredServer> = HashMap::new();
    for candidate in candidates {
        let key = if candidate.instance_id.trim().is_empty() {
            format!("{}:{}", candidate.host, candidate.port)
        } else {
            candidate.instance_id.clone()
        };
        match best.get(&key) {
            Some(existing) if existing.rtt_ms <= candidate.rtt_ms => {}
            _ => {
                best.insert(key, candidate);
            }
        }
    }
    let mut result: Vec<_> = best.into_values().collect();
    result.sort_by(|a, b| {
        a.rtt_ms
            .cmp(&b.rtt_ms)
            .then_with(|| a.display_name.cmp(&b.display_name))
    });
    result
}

/// Probes `GET http://<host>:<port>/healthz` and verifies protocol v4 compatibility.
pub async fn probe_healthz(
    client: &reqwest::Client,
    host: &str,
    port: u16,
    timeout: Duration,
) -> Option<DiscoveredServer> {
    let formatted_host = if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]")
    } else {
        host.to_owned()
    };
    let url = format!("http://{formatted_host}:{port}/healthz");
    let started = Instant::now();
    let response = client.get(url).timeout(timeout).send().await.ok()?;
    if !response.status().is_success() {
        return None;
    }
    let health: HealthResponse = response.json().await.ok()?;
    if health.status != "ok" || health.protocol_version != PROTOCOL_VERSION {
        return None;
    }
    let rtt_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    let display_name = if health.display_name.trim().is_empty() {
        host.to_owned()
    } else {
        health.display_name
    };
    let instance_id = if health.instance_id.trim().is_empty() {
        format!("{host}:{port}")
    } else {
        health.instance_id
    };
    Some(DiscoveredServer {
        instance_id,
        display_name,
        host: host.to_owned(),
        port,
        rtt_ms,
        protocol_version: health.protocol_version,
        platform: health.platform,
        version: health.version,
        capabilities: health.capabilities,
    })
}

#[cfg(not(target_os = "android"))]
mod desktop {
    use super::*;
    use mdns_sd::{ServiceDaemon, ServiceEvent};
    use parking_lot::Mutex;
    use std::{
        collections::BTreeSet,
        net::IpAddr,
        sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        },
        thread::{self, JoinHandle},
    };
    use xrtranslate_protocol::DISCOVERY_SERVICE_TYPE;

    /// Background mDNS + `/healthz` verifier producing deduplicated LAN server snapshots.
    pub struct LanDiscoveryHandle {
        servers: Arc<Mutex<Vec<DiscoveredServer>>>,
        stop: Arc<AtomicBool>,
        worker: Option<JoinHandle<()>>,
    }

    /// Enumerates local non-loopback IPv4 addresses sorted with standard LAN ranges first.
    pub fn local_lan_ipv4_addresses() -> Vec<std::net::Ipv4Addr> {
        let Ok(interfaces) = if_addrs::get_if_addrs() else {
            return Vec::new();
        };
        let mut ips: Vec<std::net::Ipv4Addr> = interfaces
            .into_iter()
            .filter_map(|iface| match iface.addr.ip() {
                IpAddr::V4(v4) if !v4.is_loopback() && is_routable_candidate(IpAddr::V4(v4)) => {
                    Some(v4)
                }
                _ => None,
            })
            .collect();
        ips.sort_by_key(|ip| {
            let octets = ip.octets();
            let priority = if octets[0] == 192 && octets[1] == 168 {
                0u8
            } else if octets[0] == 10 {
                1
            } else if octets[0] == 172 && (16..=31).contains(&octets[1]) {
                2
            } else {
                3
            };
            (priority, *ip)
        });
        ips.dedup();
        ips
    }

    impl LanDiscoveryHandle {
        pub fn start() -> Self {
            let servers = Arc::new(Mutex::new(Vec::new()));
            let stop = Arc::new(AtomicBool::new(false));
            let worker_servers = Arc::clone(&servers);
            let worker_stop = Arc::clone(&stop);
            let worker = thread::Builder::new()
                .name("xrt-lan-discovery".into())
                .spawn(move || run_discovery(worker_servers, worker_stop))
                .ok();
            Self {
                servers,
                stop,
                worker,
            }
        }

        pub fn snapshot(&self) -> Vec<DiscoveredServer> {
            self.servers.lock().clone()
        }
    }

    impl Drop for LanDiscoveryHandle {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Release);
            if let Some(handle) = self.worker.take() {
                let _ = handle.join();
            }
        }
    }

    fn is_routable_candidate(ip: IpAddr) -> bool {
        match ip {
            IpAddr::V4(v4) => {
                if v4.is_loopback() || v4.is_link_local() || v4.is_unspecified() || v4.is_multicast() {
                    return false;
                }
                let octets = v4.octets();
                let is_rfc1918 = (octets[0] == 192 && octets[1] == 168)
                    || octets[0] == 10
                    || (octets[0] == 172 && (16..=31).contains(&octets[1]));
                let is_tailscale = octets[0] == 100 && (64..=127).contains(&octets[1]);
                is_rfc1918 || is_tailscale
            }
            IpAddr::V6(v6) => !v6.is_unicast_link_local() && !v6.is_unspecified(),
        }
    }

    fn run_discovery(servers: Arc<Mutex<Vec<DiscoveredServer>>>, stop: Arc<AtomicBool>) {
        let Ok(daemon) = ServiceDaemon::new() else {
            return;
        };
        let Ok(events) = daemon.browse(DISCOVERY_SERVICE_TYPE) else {
            let _ = daemon.shutdown();
            return;
        };
        let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
        else {
            let _ = daemon.shutdown();
            return;
        };
        let Ok(client) = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .build()
        else {
            let _ = daemon.shutdown();
            return;
        };

        let mut known_services: HashMap<String, (BTreeSet<String>, u16)> = HashMap::new();
        let mut last_probe = Instant::now() - Duration::from_secs(10);

        while !stop.load(Ordering::Acquire) {
            let mut dirty = false;
            while let Ok(event) = events.recv_timeout(Duration::from_millis(120)) {
                match event {
                    ServiceEvent::ServiceResolved(info) => {
                        let port = info.get_port();
                        let hosts: BTreeSet<String> = info
                            .get_addresses()
                            .iter()
                            .map(|scoped| scoped.to_ip_addr())
                            .filter(|ip| is_routable_candidate(*ip))
                            .map(|ip| ip.to_string())
                            .collect();
                        if !hosts.is_empty() {
                            known_services.insert(info.get_fullname().to_owned(), (hosts, port));
                            dirty = true;
                        }
                    }
                    ServiceEvent::ServiceRemoved(_, fullname) => {
                        if known_services.remove(&fullname).is_some() {
                            dirty = true;
                        }
                    }
                    _ => {}
                }
                if stop.load(Ordering::Acquire) {
                    break;
                }
            }

            if stop.load(Ordering::Acquire) {
                break;
            }

            if dirty || last_probe.elapsed() >= Duration::from_secs(4) {
                last_probe = Instant::now();
                let targets: Vec<(String, u16)> = known_services
                    .values()
                    .flat_map(|(hosts, port)| hosts.iter().map(move |h| (h.clone(), *port)))
                    .collect();
                let verified = runtime.block_on(async {
                    let mut handles = Vec::with_capacity(targets.len());
                    for (host, port) in targets {
                        let client = client.clone();
                        handles.push(tokio::spawn(async move {
                            probe_healthz(&client, &host, port, Duration::from_millis(450)).await
                        }));
                    }
                    let mut list = Vec::new();
                    for handle in handles {
                        if let Ok(Some(item)) = handle.await {
                            list.push(item);
                        }
                    }
                    deduplicate_by_instance_id(list)
                });
                *servers.lock() = verified;
            }
        }

        let _ = daemon.stop_browse(DISCOVERY_SERVICE_TYPE);
        if let Ok(done) = daemon.shutdown() {
            let _ = done.recv_timeout(Duration::from_millis(300));
        }
    }
}

#[cfg(not(target_os = "android"))]
pub use desktop::{LanDiscoveryHandle, local_lan_ipv4_addresses};

#[cfg(test)]
mod tests {
    use super::*;
    use xrtranslate_protocol::HealthCapabilities;

    #[test]
    fn deduplicates_multi_nic_by_instance_id_keeping_lowest_rtt() {
        let fast = DiscoveredServer {
            instance_id: "pc-1".into(),
            display_name: "Study-PC".into(),
            host: "192.168.1.10".into(),
            port: 7654,
            rtt_ms: 3,
            protocol_version: 4,
            platform: "windows".into(),
            version: "0.4.9".into(),
            capabilities: HealthCapabilities::default(),
        };
        let slow = DiscoveredServer {
            host: "172.24.0.1".into(),
            rtt_ms: 42,
            ..fast.clone()
        };
        let deduped = deduplicate_by_instance_id(vec![slow, fast.clone()]);
        assert_eq!(deduped.len(), 1);
        assert_eq!(deduped[0].host, "192.168.1.10");
        assert_eq!(deduped[0].rtt_ms, 3);
    }
}
