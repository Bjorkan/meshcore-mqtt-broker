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
        let window = f.windows.get(&super::group(ip));
        let full = window.is_none() && f.windows.len() >= MAX;
        let held = window.is_some_and(|(_, n)| *n >= c.failed_logins_per_minute);
        drop(f);
        if full || held {
            tracing::debug!(capacity=full,mode=?c.mode,"login hold");
        }
        (full || held) && c.mode == IngressMode::Enforce
    }
    pub(crate) fn record_failure(&self, ip: IpAddr, now: Instant) {
        if self.0.stopping.load(Ordering::Acquire) {
            return;
        }
        let c = &self.0.config;
        if c.mode == IngressMode::Off || c.failed_logins_per_minute == 0 {
            return;
        }
        let ip = super::group(ip);
        let mut f = self.0.failures.lock().expect("login windows");
        f.expire(now);
        let (mut end, n) = match f.windows.get(&ip).copied() {
            Some((_, n)) if n >= c.failed_logins_per_minute => return,
            Some((end, n)) => {
                f.expiry.remove(&(end, ip));
                (end, n)
            }
            None if f.windows.len() >= MAX => return,
            None => (now + Duration::from_secs(60), 0),
        };
        if n + 1 >= c.failed_logins_per_minute {
            end = now + Duration::from_secs(c.failed_login_block_seconds.into());
        }
        f.windows.insert(ip, (end, n + 1));
        f.expiry.insert((end, ip));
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
}
