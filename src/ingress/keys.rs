use super::{Ingress, IngressMode};
use std::{
    collections::{BTreeSet, HashMap, HashSet},
    net::IpAddr,
    time::Instant,
};

type Key = [u8; 32];
const MAX: usize = 65_536;
const WEEK: u64 = 7 * 86400;

#[derive(Default)]
pub(super) struct History {
    windows: HashMap<IpAddr, HashSet<Key>>,
    entries: BTreeSet<(Instant, IpAddr, Key)>,
    recent: HashMap<Key, Instant>,
    activity: BTreeSet<(Instant, Key)>,
}
impl History {
    fn expire(&mut self, now: Instant) {
        while let Some(&(time, ip, key)) = self.entries.first() {
            if now.saturating_duration_since(time).as_secs() < 3600 {
                break;
            }
            self.entries.pop_first();
            let set = self.windows.get_mut(&ip).expect("window index");
            set.remove(&key);
            if set.is_empty() {
                self.windows.remove(&ip);
            }
        }
        while self
            .activity
            .first()
            .is_some_and(|(time, _)| now.saturating_duration_since(*time).as_secs() >= WEEK)
        {
            self.evict();
        }
    }
    fn evict(&mut self) {
        if let Some((_, key)) = self.activity.pop_first() {
            self.recent.remove(&key);
        }
    }
}

fn decode(key: &str) -> Key {
    let mut bytes = [0; 32];
    hex::decode_to_slice(key, &mut bytes).expect("validated observer key");
    bytes
}

impl Ingress {
    pub(crate) fn tracked(&self, now: Instant) -> usize {
        let mut h = self.0.history.lock().expect("history");
        h.expire(now);
        h.recent.len()
    }

    // Prechecks never insert. Serialize the final recheck with the insertion.
    pub(crate) fn login_allowed(
        &self,
        ip: IpAddr,
        key: Option<&str>,
        now: Instant,
        commit: bool,
    ) -> bool {
        if self.held(ip, now) {
            return false;
        }
        let cfg = &self.0.config;
        let Some(key) = key else { return true };
        if cfg.mode == IngressMode::Off || cfg.new_keys_per_ip_per_hour == 0 {
            return true;
        }
        let ip = super::group(ip);
        let key = decode(key);
        let mut h = self.0.history.lock().expect("observer history");
        h.expire(now);
        let set = h.windows.get(&ip);
        if h.recent.contains_key(&key) || set.is_some_and(|s| s.contains(&key)) {
            return true;
        }
        let full = set.is_some_and(|s| s.len() >= cfg.new_keys_per_ip_per_hour as usize);
        let capacity = h.entries.len() >= MAX || (set.is_none() && h.windows.len() >= 16_384);
        if full || capacity {
            drop(h);
            self.0.stats.update(|e| {
                if capacity && (commit || cfg.mode == IngressMode::Enforce) {
                    e.capacity.add(1);
                }
                if cfg.mode == IngressMode::Enforce && full {
                    e.new_keys.add(1);
                }
                if cfg.mode == IngressMode::Observe && commit {
                    e.simulated.add(1);
                }
            });
            tracing::debug!(capacity,mode=?cfg.mode,"observer registration limit");
            return cfg.mode != IngressMode::Enforce;
        }
        if commit {
            h.entries.insert((now, ip, key));
            h.windows.entry(ip).or_default().insert(key);
        }
        true
    }

    pub(crate) fn remember_publisher(&self, key: &str, now: Instant) {
        let cfg = &self.0.config;
        if cfg.mode == IngressMode::Off {
            // Off skips all quota state, including recent-publisher history.
            return;
        }
        let key = decode(key);
        let mut h = self.0.history.lock().expect("observer history");
        h.expire(now);
        if let Some(&old) = h.recent.get(&key) {
            if old >= now {
                return;
            }
            h.activity.remove(&(old, key));
        } else if h.recent.len() >= MAX {
            h.evict();
        }
        h.activity.insert((now, key));
        h.recent.insert(key, now);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::IngressConfig;
    fn gate() -> Ingress {
        Ingress::new(IngressConfig {
            mode: IngressMode::Enforce,
            ..Default::default()
        })
    }
    #[test]
    fn first_admission_expires_and_recent_activity_crosses_networks() {
        let g = gate();
        let ip = "192.0.2.1".parse().unwrap();
        let t = Instant::now();
        let key = |i: u8| hex::encode([i; 32]);
        let at = |s| t + std::time::Duration::from_secs(s);
        for i in 0..20 {
            assert!(g.login_allowed(ip, Some(&key(i)), t, true));
        }
        assert!(g.login_allowed(ip, Some(&key(0)), at(3599), true));
        assert!(!g.login_allowed(ip, Some(&key(20)), at(3599), false));
        assert!(g.login_allowed(ip, Some(&key(20)), at(3600), true));
        assert_eq!(g.0.history.lock().unwrap().entries.len(), 1);
        g.remember_publisher(&key(20), at(3601));
        let other = "192.0.2.2".parse().unwrap();
        assert!(g.login_allowed(other, Some(&key(20)), at(3600 + WEEK), true));
        assert!(g.0.history.lock().unwrap().windows.is_empty());
        assert!(g.login_allowed(other, Some(&key(20)), at(3601 + WEEK), true));
        assert_eq!(g.0.history.lock().unwrap().entries.len(), 1);
        assert!(gate().0.history.lock().unwrap().recent.is_empty());
    }
    #[test]
    fn off_mode_keeps_no_history() {
        {
            let g = Ingress::new(yaml_serde::from_str("mode: off").unwrap());
            let key = hex::encode([1; 32]);
            g.remember_publisher(&key, Instant::now());
            assert!(g.login_allowed(
                "192.0.2.1".parse().unwrap(),
                Some(&key),
                Instant::now(),
                true
            ));
            let h = g.0.history.lock().unwrap();
            assert!(h.recent.is_empty() && h.entries.is_empty());
        }
    }
    #[test]
    fn concurrent_last_slot() {
        let g = gate();
        let now = Instant::now();
        let ip = "::1".parse().unwrap();
        for i in 0u8..19 {
            assert!(g.login_allowed(ip, Some(&hex::encode([i; 32])), now, true));
        }
        let jobs: Vec<_> = (19u8..24)
            .map(|i| {
                let g = g.clone();
                std::thread::spawn(move || {
                    g.login_allowed(ip, Some(&hex::encode([i; 32])), now, true)
                })
            })
            .collect();
        assert_eq!(
            jobs.into_iter()
                .map(|j| j.join().unwrap())
                .filter(|v| *v)
                .count(),
            1
        );
    }
}
