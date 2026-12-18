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

#[derive(Default)]
struct Buckets<K> {
    entries: HashMap<K, Bucket>,
    last_prune: Option<Instant>,
}

#[derive(Debug, PartialEq, Eq)]
enum Refusal {
    Key,
    Capacity,
}

impl<K: Eq + Hash> Buckets<K> {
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
        if self
            .last_prune
            .is_none_or(|t| now.saturating_duration_since(t) >= Duration::from_secs(60))
        {
            self.entries
                .retain(|_, b| b.available(now, rate) < capacity);
            self.last_prune = Some(now);
        }
        if self.entries.len() >= limit && !self.entries.contains_key(&key) {
            return Err(Refusal::Capacity);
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
    keys: Buckets<[u8; 32]>,
}

impl Ingress {
    pub(crate) fn spend_publish(&self, key: &str, now: Instant) -> bool {
        let c = &self.0.config;
        if c.mode == IngressMode::Off {
            return true;
        }
        let mut bytes = [0; 32];
        if hex::decode_to_slice(key, &mut bytes).is_err() {
            return false;
        }
        let result = {
            let mut budgets = self.0.publish.lock().expect("publication budgets");
            budgets.keys.spend(
                bytes,
                c.publish_rate_per_key,
                c.publish_burst_per_key,
                65_536,
                now,
                Refusal::Key,
            )
        };
        if let Err(reason) = result {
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
    fn fractional_credit_capacity_and_idle_pruning() {
        let t = Instant::now();
        let mut buckets = Buckets::default();
        let mut spend =
            |key, ms| buckets.spend(key, 50, 2, 1, t + Duration::from_millis(ms), Refusal::Key);
        assert_eq!(spend(1, 0), Ok(()));
        assert_eq!(spend(1, 0), Ok(()));
        assert_eq!(spend(1, 19), Err(Refusal::Key));
        assert_eq!(spend(2, 19), Err(Refusal::Capacity));
        assert_eq!(spend(1, 20), Ok(()));
        assert_eq!(spend(2, 60000), Ok(()));
    }
}
