use super::{Ingress, IngressMode};
use std::collections::{BTreeMap, BTreeSet};
use std::time::Instant;

const TOKEN: u128 = 1_000_000_000;

// Each table has one immutable rate. In units of rate * nanoseconds, a
// successful debit moves the full-refill time forward by exactly TOKEN.
// Equal deadlines are ordered by key. Both indexes have one row per key.
struct Buckets<K> {
    origin: Option<Instant>,
    entries: BTreeMap<K, u128>,
    refill: BTreeSet<(u128, K)>,
    evicted: u64,
}

impl<K> Default for Buckets<K> {
    fn default() -> Self {
        Self {
            origin: None,
            entries: BTreeMap::new(),
            refill: BTreeSet::new(),
            evicted: 0,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Refusal {
    Key,
}

impl<K: Ord + Copy> Buckets<K> {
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
        let origin = *self.origin.get_or_insert(now);
        let elapsed = now.saturating_duration_since(origin).as_nanos();
        let clock = elapsed.saturating_mul(rate.into());
        let old = self.entries.get(&key).copied();
        let deadline = old.unwrap_or(clock).max(clock).saturating_add(TOKEN);
        if deadline - clock > u128::from(burst) * TOKEN {
            return Err(reason);
        }

        if let Some(previous) = old {
            self.refill.remove(&(previous, key));
        }
        // Reclaim at most one other entry per debit, even after long idle
        // periods. At capacity the earliest deadline has the least debt.
        let full = old.is_none() && self.entries.len() >= limit;
        if let Some(&(first, id)) = self.refill.first()
            && (full || first <= clock)
        {
            self.refill.pop_first();
            self.entries.remove(&id);
            self.evicted += u64::from(first > clock);
        }
        self.entries.insert(key, deadline);
        self.refill.insert((deadline, key));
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
        let (result, evicted) = {
            let mut budgets = self.0.publish.lock().expect("publication budgets");
            let result = budgets.keys.spend(
                bytes,
                c.publish_rate_per_key,
                c.publish_burst_per_key,
                65_536,
                now,
                Refusal::Key,
            );
            (result, std::mem::take(&mut budgets.keys.evicted))
        };
        if evicted > 0 {
            tracing::debug!(evicted, "publication budget capacity reached");
        }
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
    use std::time::Duration;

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

    #[test]
    fn refill_index_stays_bounded_under_churn() {
        let t = Instant::now();
        let mut b = Buckets::default();
        for key in 0..10_000 {
            assert_eq!(b.spend(key, 1, 2, 128, t, Refusal::Key), Ok(()));
            assert_eq!(b.spend(key, 1, 2, 128, t, Refusal::Key), Ok(()));
            assert_eq!(b.entries.len(), b.refill.len());
            assert!(b.entries.len() <= 128);
        }
        assert_eq!(b.evicted, 10_000 - 128);
        for (&key, &deadline) in &b.entries {
            assert!(b.refill.contains(&(deadline, key)));
        }
        let later = t + Duration::from_secs(3);
        assert_eq!(b.spend(10_000, 1, 2, 128, later, Refusal::Key), Ok(()));
        assert_eq!(b.evicted, 10_000 - 128);
        assert_eq!(b.spend(10_001, 0, 2, 128, later, Refusal::Key), Ok(()));
        assert!(!b.entries.contains_key(&10_001));
    }
}
