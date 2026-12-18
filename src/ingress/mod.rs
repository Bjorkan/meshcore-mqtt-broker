//! Process-local admission for the external WebSocket listener.
use crate::config::{IngressConfig, IngressMode};
use std::{
    collections::HashMap,
    net::IpAddr,
    sync::{Arc, Mutex},
};

fn group(ip: IpAddr) -> IpAddr {
    match ip.to_canonical() {
        IpAddr::V6(v6) => IpAddr::V6((u128::from(v6) & (u128::MAX << 64)).into()),
        v4 => v4,
    }
}

#[derive(Clone)]
pub struct Ingress(Arc<State>);
struct State {
    config: IngressConfig,
    sockets: Mutex<HashMap<IpAddr, u32>>,
}

pub(crate) struct Permit {
    ingress: Ingress,
    address: IpAddr,
}

impl Drop for Permit {
    fn drop(&mut self) {
        let mut sockets = self.ingress.0.sockets.lock().expect("socket counts");
        if let Some(count) = sockets.get_mut(&self.address) {
            *count -= 1;
            if *count == 0 {
                sockets.remove(&self.address);
            }
        }
    }
}

impl Ingress {
    pub fn new(config: IngressConfig) -> Self {
        Self(Arc::new(State {
            config,
            sockets: Mutex::default(),
        }))
    }

    pub(crate) fn admit(&self, ip: IpAddr) -> Option<Permit> {
        let address = group(ip);
        let config = &self.0.config;
        let mut sockets = self.0.sockets.lock().expect("socket counts");
        let count = sockets.entry(address).or_default();
        let excess = config.max_connections_per_ip > 0 && *count >= config.max_connections_per_ip;
        if excess && config.mode == IngressMode::Enforce {
            return None;
        }
        *count += 1;
        drop(sockets);
        if excess && config.mode == IngressMode::Observe {
            tracing::debug!("would reject WebSocket over address limit");
        }
        Some(Permit {
            ingress: self.clone(),
            address,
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
}
