use super::{Ingress, IngressMode};
use std::{
    collections::HashMap,
    hash::Hash,
    time::{Duration, Instant},
};

const TOKEN: u128 = 1_000_000_000;

struct Bucket {
    at: Instant,
    credit: u128,
}

impl Bucket {
    fn available(&self, now: Instant, rate: u32) -> u128 {
        let elapsed = now.saturating_duration_since(self.at).as_nanos();
        self.credit
            .saturating_add(elapsed.saturating_mul(rate.into()))
    }
}

impl<K> Default for Buckets<K> {
    fn default() -> Self {
        Self {
            entries: HashMap::new(),
            last_prune: None,
            evicted: 0,
        }
    }
}
struct Buckets<K> {
    entries: HashMap<K, Bucket>,
    last_prune: Option<Instant>,
    /// Evictions at capacity since the caller last took this count.
    evicted: u64,
}

#[derive(Debug, PartialEq, Eq)]
enum Refusal {
    Address,
    Key,
}

impl<K: Eq + Hash + Clone> Buckets<K> {
    fn spend(
        &mut self,
        key: K,
        rate: u32,
        burst: u32,
        limit: usize,
        now: Instant,
        reason: Refusal,
    ) -> Result<(), Refusal> {
        if rate == 0 {
            return Ok(());
        }
        let capacity = u128::from(burst) * TOKEN;
        let full = self.entries.len() >= limit && !self.entries.contains_key(&key);
        if full
            || self
                .last_prune
                .is_none_or(|t| now.saturating_duration_since(t) >= Duration::from_secs(60))
        {
            self.entries
                .retain(|_, b| b.available(now, rate) < capacity);
            self.last_prune = Some(now);
        }
        if self.entries.len() >= limit && !self.entries.contains_key(&key) {
            // Never lock out a newcomer because the table is full: that would
            // let anyone who fills it with spent buckets refuse every observer
            // whose idle bucket was pruned. Evict the bucket closest to full
            // instead. Its owner regains at most the credit it was missing.
            if let Some(idlest) = self
                .entries
                .iter()
                .max_by_key(|(_, b)| b.available(now, rate))
                .map(|(k, _)| k.clone())
            {
                self.entries.remove(&idlest);
                self.evicted += 1;
            }
            tracing::debug!(
                limit,
                "publication budget table full, evicted the idlest bucket"
            );
        }
        let b = self.entries.entry(key).or_insert(Bucket {
            at: now,
            credit: capacity,
        });
        let available = b.available(now, rate).min(capacity);
        if available < TOKEN {
            return Err(reason);
        }
        b.at = now.max(b.at);
        b.credit = available - TOKEN;
        Ok(())
    }
}

#[derive(Default)]
pub(super) struct Budgets {
    addresses: Buckets<std::net::IpAddr>,
    keys: Buckets<[u8; 32]>,
}

impl Ingress {
    pub(crate) fn spend_publish(&self, ip: std::net::IpAddr, key: &str, now: Instant) -> bool {
        let c = &self.0.config;
        if c.mode == IngressMode::Off {
            return true;
        }
        let mut bytes = [0; 32];
        if hex::decode_to_slice(key, &mut bytes).is_err() {
            return false;
        }
        let (result, evicted) = {
            let mut budgets = self.0.publish.lock().expect("publication budgets");
            let result = budgets
                .addresses
                .spend(
                    super::group(ip),
                    c.publish_rate_per_ip,
                    c.publish_burst_per_ip,
                    16_384,
                    now,
                    Refusal::Address,
                )
                .and_then(|()| {
                    budgets.keys.spend(
                        bytes,
                        c.publish_rate_per_key,
                        c.publish_burst_per_key,
                        65_536,
                        now,
                        Refusal::Key,
                    )
                });
            let evicted = std::mem::take(&mut budgets.addresses.evicted)
                + std::mem::take(&mut budgets.keys.evicted);
            (result, evicted)
        };
        if evicted > 0 {
            self.0.stats.update(|e| e.capacity += evicted);
        }
        if let Err(reason) = result {
            self.0.stats.update(|e| {
                if c.mode == IngressMode::Observe {
                    e.simulated += 1;
                } else if reason == Refusal::Address {
                    e.address += 1;
                }
            });
            tracing::debug!(?reason,mode=?c.mode,"publish quota reached");
            return c.mode == IngressMode::Observe;
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn address_is_spent_first_even_when_key_is_empty() {
        let t = Instant::now();
        let ingress = Ingress::new(crate::config::IngressConfig {
            mode: IngressMode::Enforce,
            publish_burst_per_ip: 2,
            publish_burst_per_key: 1,
            ..Default::default()
        });
        let send = |ip: &str, k: &str| ingress.spend_publish(ip.parse().unwrap(), &k.repeat(64), t);
        assert!(send("2001:db8::1", "a"));
        assert!(!send("2001:db8::2", "a"));
        assert!(!send("2001:db8::3", "b"));
        assert!(send("2001:db8:1::1", "b"));
        assert!(!send("192.0.2.1", "b"));
    }
    #[test]
    fn fractional_credit_capacity_and_idle_pruning() {
        let t = Instant::now();
        let mut buckets = Buckets::default();
        let mut spend =
            |key, ms| buckets.spend(key, 50, 2, 1, t + Duration::from_millis(ms), Refusal::Key);
        assert_eq!(spend(1, 0), Ok(()));
        assert_eq!(spend(1, 0), Ok(()));
        assert_eq!(spend(1, 19), Err(Refusal::Key));
        assert_eq!(spend(1, 20), Ok(()));
        assert_eq!(spend(1, 60000), Ok(()));
    }

    #[test]
    fn a_full_table_evicts_the_idlest_bucket_instead_of_refusing() {
        let t = Instant::now();
        let at = |ms| t + Duration::from_millis(ms);
        let mut buckets = Buckets::default();
        // Two spent buckets fill the table (limit 2, burst 2, 50/s).
        for key in [1, 2] {
            assert_eq!(buckets.spend(key, 50, 2, 2, t, Refusal::Key), Ok(()));
            assert_eq!(buckets.spend(key, 50, 2, 2, t, Refusal::Key), Ok(()));
        }
        // Key 1 has refilled further than key 2 by the time a newcomer arrives.
        assert_eq!(buckets.spend(2, 50, 2, 2, at(20), Refusal::Key), Ok(()));
        assert_eq!(buckets.spend(3, 50, 2, 2, at(30), Refusal::Key), Ok(()));
        assert_eq!(buckets.entries.len(), 2);
        assert!(!buckets.entries.contains_key(&1));
        assert!(buckets.entries.contains_key(&2) && buckets.entries.contains_key(&3));
        // The surviving spent bucket keeps its debt.
        assert_eq!(
            buckets.spend(2, 50, 2, 2, at(30), Refusal::Key),
            Err(Refusal::Key)
        );
    }
}
