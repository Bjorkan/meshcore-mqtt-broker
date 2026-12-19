use super::{Ingress, IngressMode};
use std::{
    collections::{BTreeSet, HashMap},
    net::IpAddr,
    sync::atomic::Ordering,
    time::{Duration, Instant},
};

const MAX: usize = 16_384;
#[derive(Default)]
pub(super) struct Failures {
    windows: HashMap<IpAddr, (Instant, u32)>,
    expiry: BTreeSet<(Instant, IpAddr)>,
}
impl Failures {
    fn expire(&mut self, now: Instant) {
        while let Some(&(end, ip)) = self.expiry.first() {
            if end > now {
                break;
            }
            self.expiry.pop_first();
            self.windows.remove(&ip);
        }
    }
}
impl Ingress {
    pub fn stop(&self) {
        self.0.stopping.store(true, Ordering::Release);
    }
    pub(super) fn held(&self, ip: IpAddr, now: Instant) -> bool {
        let c = &self.0.config;
        if c.mode == IngressMode::Off || c.failed_logins_per_minute == 0 {
            return false;
        }
        let mut f = self.0.failures.lock().expect("login windows");
        f.expire(now);
        // Only an address with its own record can be held. A full table only
        // stops new failures from being recorded (see record_failure); it
        // must never refuse an address that has no record, or filling the
        // table with one failure per /64 would lock out every new client.
        let held = f
            .windows
            .get(&super::group(ip))
            .is_some_and(|(_, n)| *n >= c.failed_logins_per_minute);
        drop(f);
        if held {
            tracing::debug!(mode=?c.mode,"login hold");
        }
        held && c.mode == IngressMode::Enforce
    }
    pub(crate) fn record_failure(&self, ip: IpAddr, now: Instant) {
        if self.rules().ip(ip) || self.stopping() {
            return;
        }
        self.0.stats.update(|e| e.failed.add(1));
        let c = &self.0.config;
        if c.mode == IngressMode::Off || c.failed_logins_per_minute == 0 {
            return;
        }
        let ip = super::group(ip);
        let mut f = self.0.failures.lock().expect("login windows");
        f.expire(now);
        let Failures { windows, expiry } = &mut *f;
        if windows.len() >= MAX && !windows.contains_key(&ip) {
            return;
        }
        let (end, count) = windows.entry(ip).or_insert_with(|| {
            let end = now + Duration::from_secs(60);
            expiry.insert((end, ip));
            (end, 0)
        });
        if *count >= c.failed_logins_per_minute {
            return;
        }
        *count += 1;
        if *count == c.failed_logins_per_minute {
            expiry.remove(&(*end, ip));
            *end = now + Duration::from_secs(c.failed_login_block_seconds.into());
            expiry.insert((*end, ip));
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn fixed_window_and_non_extending_hold() {
        let g = Ingress::new(crate::config::IngressConfig {
            mode: IngressMode::Enforce,
            ..Default::default()
        });
        let ip = "::1".parse().unwrap();
        let t = Instant::now();
        let at = |s| t + Duration::from_secs(s);
        for _ in 0..9 {
            g.record_failure(ip, t);
        }
        assert!(!g.held(ip, at(59)));
        for _ in 0..9 {
            g.record_failure(ip, at(60));
        }
        assert!(!g.held(ip, at(60)));
        g.record_failure(ip, at(61));
        assert!(g.held(ip, at(61)));
        g.record_failure(ip, at(359));
        assert!(g.held(ip, at(360)));
        assert!(!g.held(ip, at(361)));
        g.stop();
        g.record_failure(ip, at(362));
        assert!(g.0.failures.lock().unwrap().windows.is_empty());
    }
    #[test]
    fn a_full_failure_table_never_holds_an_unrecorded_address() {
        let g = Ingress::new(yaml_serde::from_str("mode: enforce").unwrap());
        let t = Instant::now();
        for i in 0..MAX as u128 {
            let ip = std::net::Ipv6Addr::from((0x2001_0db8_u128 << 96) | (i << 64));
            g.record_failure(ip.into(), t);
        }
        assert_eq!(g.0.failures.lock().unwrap().windows.len(), MAX);
        let fresh: IpAddr = "2001:db9::1".parse().unwrap();
        assert!(!g.held(fresh, t));
        assert!(g.admit(fresh).is_some());
        // The fresh address is not recorded while the table is full.
        g.record_failure(fresh, t);
        assert_eq!(g.0.failures.lock().unwrap().windows.len(), MAX);
    }
}
