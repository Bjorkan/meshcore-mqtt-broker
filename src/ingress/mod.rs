//! Process-local admission for the external WebSocket listener.
mod blocklist;
pub(crate) use blocklist::Rules;
mod failures;
mod keys;
mod publish;
use crate::config::{IngressConfig, IngressMode};
use std::{
    collections::HashMap,
    net::IpAddr,
    sync::{Arc, Mutex},
};

pub(crate) fn group(ip: IpAddr) -> IpAddr {
    match ip.to_canonical() {
        IpAddr::V6(v6) => IpAddr::V6((u128::from(v6) & (u128::MAX << 64)).into()),
        v4 => v4,
    }
}

#[derive(Clone)]
pub struct Ingress(Arc<State>);
struct State {
    config: IngressConfig,
    stats: crate::stats::Stats,
    rules: tokio::sync::watch::Sender<Rules>,
    stopping: std::sync::atomic::AtomicBool,
    failures: Mutex<failures::Failures>,
    history: Mutex<keys::History>,
    publish: Mutex<publish::Budgets>,
    sockets: Mutex<HashMap<IpAddr, u32>>,
}

/// Holds one per-address socket slot. `address` is `None` when no slot was
/// counted (mode `off` or a disabled limit), so dropping it touches nothing.
pub(crate) struct Permit {
    ingress: Ingress,
    address: Option<IpAddr>,
}

impl Drop for Permit {
    fn drop(&mut self) {
        let Some(address) = self.address else {
            return;
        };
        let mut sockets = self.ingress.0.sockets.lock().expect("socket counts");
        if let Some(count) = sockets.get_mut(&address) {
            *count -= 1;
            if *count == 0 {
                sockets.remove(&address);
            }
        }
    }
}

impl Ingress {
    pub(crate) fn stats(&self) -> &crate::stats::Stats {
        &self.0.stats
    }

    pub fn new(config: IngressConfig) -> Self {
        Self::with_stats(config, false)
    }

    pub(crate) fn with_stats(config: IngressConfig, enabled: bool) -> Self {
        Self(Arc::new(State {
            config,
            stats: crate::stats::Stats::new(enabled),
            rules: tokio::sync::watch::Sender::new(Rules::default()),
            stopping: false.into(),
            failures: Mutex::default(),
            history: Mutex::default(),
            publish: Mutex::default(),
            sockets: Mutex::default(),
        }))
    }

    pub(crate) fn stopping(&self) -> bool {
        self.0.stopping.load(std::sync::atomic::Ordering::Acquire)
    }

    pub(crate) fn admit(&self, ip: IpAddr) -> Option<Permit> {
        if self.rules().ip(ip) || self.held(ip, std::time::Instant::now()) {
            return None;
        }
        let config = &self.0.config;
        if config.mode == IngressMode::Off || config.max_connections_per_ip == 0 {
            // Off skips quota state entirely; a zero limit has nothing to count.
            return Some(Permit {
                ingress: self.clone(),
                address: None,
            });
        }
        let address = group(ip);
        let mut sockets = self.0.sockets.lock().expect("socket counts");
        let count = sockets.entry(address).or_default();
        let excess = config.max_connections_per_ip > 0 && *count >= config.max_connections_per_ip;
        if excess && config.mode == IngressMode::Enforce {
            return None;
        }
        *count += 1;
        drop(sockets);
        if excess && config.mode == IngressMode::Observe {
            self.0.stats.update(|e| e.simulated.add(1));
            tracing::debug!("would reject WebSocket over address limit");
        }
        Some(Permit {
            ingress: self.clone(),
            address: Some(address),
        })
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn one_permit_per_transport_and_ipv6_prefix() {
        let gate = Ingress::new(IngressConfig {
            mode: IngressMode::Enforce,
            max_connections_per_ip: 1,
            ..Default::default()
        });
        let admit = |s: &str| gate.admit(s.parse().unwrap());
        let a = admit("2001:db8::1").unwrap();
        assert!(admit("2001:db8::2").is_none());
        assert!(admit("2001:db8:0:1::1").is_some());
        let b = admit("::ffff:192.0.2.1").unwrap();
        assert!(admit("192.0.2.1").is_none());
        drop((a, b));
        assert!(admit("2001:db8::2").is_some());
        assert!(gate.0.sockets.lock().unwrap().is_empty());
    }

    #[test]
    fn off_mode_and_disabled_limit_keep_no_socket_state() {
        for yaml in [
            "mode: off\nmax_connections_per_ip: 1",
            "mode: enforce\nmax_connections_per_ip: 0",
        ] {
            let gate = Ingress::new(yaml_serde::from_str(yaml).unwrap());
            let held: Vec<_> = (0..3)
                .map(|_| gate.admit("192.0.2.1".parse().unwrap()).unwrap())
                .collect();
            assert!(gate.0.sockets.lock().unwrap().is_empty());
            drop(held);
        }
    }
}
