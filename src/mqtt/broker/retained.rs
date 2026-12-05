//! Bounded in-memory MQTT retained-message store without implicit TTL or eviction.
//! A message remains until overwritten, explicitly cleared, expired by an
//! optional MQTT 5 Message Expiry Interval, or the broker process restarts.
use async_trait::async_trait;
use rmqtt::context::ServerContext;
use rmqtt::retain::RetainStorage;
use rmqtt::topic::Topic;
use rmqtt::types::{FromType, Retain, TopicFilter, TopicName};
use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, Write};
use std::str::FromStr;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Mutex;
use tokio::time::Instant;

#[derive(Clone)]
pub struct MemoryRetainStorage {
    inner: Arc<Inner>,
}

struct Inner {
    scx: ServerContext,
    state: Mutex<State>,
    limits: Limits,
}

#[derive(Default)]
struct State {
    entries: BTreeMap<String, Entry>,
    expirations: BTreeSet<(Instant, String)>,
    maximum_entries: usize,
    used_bytes: usize,
    owners: BTreeMap<String, Usage>,
    capacity_rejections: u64,
}

#[derive(Clone)]
struct Entry {
    retain: Retain,
    expires_at: Option<Instant>,
    charge: usize,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RetainedStats {
    pub entries: usize,
    pub accounted_bytes: usize,
    pub max_entries: usize,
    pub max_accounted_bytes: usize,
    pub capacity_rejections: u64,
}

#[derive(Clone, Copy, Default)]
struct Usage {
    entries: usize,
    bytes: usize,
}

#[derive(Clone, Copy)]
struct Limits {
    entries: usize,
    bytes: usize,
    owner_entries: usize,
    owner_bytes: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            entries: 65_536,
            bytes: 64 * 1024 * 1024,
            owner_entries: 1_024,
            owner_bytes: 4 * 1024 * 1024,
        }
    }
}

// Use the target observer key, not client ID or IATA, for quota isolation.
// Production topics are canonicalized and authorized before this store.
fn scope(topic: &str) -> &str {
    topic
        .strip_prefix("meshcore/")
        .and_then(|suffix| suffix.split('/').nth(1))
        .unwrap_or(topic)
}

// Account for payload, identity, MQTT properties and metadata without a
// temporary serialized allocation. This is a conservative budget estimate,
// not a promise about allocator RSS or queued copies outside this store.
#[derive(Default)]
struct SizeWriter(usize);

impl Write for SizeWriter {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.0 = self.0.saturating_add(data.len());
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn charge(topic: &str, retain: &Retain) -> rmqtt::Result<usize> {
    let mut size = SizeWriter::default();
    serde_json::to_writer(&mut size, retain)?;
    Ok(size
        .0
        .saturating_add(512)
        .saturating_add(topic.len().saturating_mul(2)))
}

impl State {
    fn remove(&mut self, topic: &str) {
        let Some(old) = self.entries.remove(topic) else {
            return;
        };
        if let Some(deadline) = old.expires_at {
            self.expirations.remove(&(deadline, topic.to_owned()));
        }
        self.used_bytes -= old.charge;
        let key = scope(topic);
        if let Some(usage) = self.owners.get_mut(key) {
            usage.entries -= 1;
            usage.bytes -= old.charge;
            if usage.entries == 0 {
                self.owners.remove(key);
            }
        }
    }

    fn fits(&self, topic: &str, charge: usize, limits: Limits) -> bool {
        let old = self.entries.get(topic);
        let old_charge = old.map_or(0, |entry| entry.charge);
        let added = usize::from(old.is_none());
        let usage = self.owners.get(scope(topic)).copied().unwrap_or_default();
        self.entries.len().saturating_add(added) <= limits.entries
            && (self.used_bytes - old_charge).saturating_add(charge) <= limits.bytes
            && usage.entries.saturating_add(added) <= limits.owner_entries
            && (usage.bytes - old_charge).saturating_add(charge) <= limits.owner_bytes
    }

    fn purge_expired(&mut self, now: Instant) {
        while let Some((deadline, _)) = self.expirations.first() {
            if *deadline > now {
                break;
            }
            let (deadline, topic) = self
                .expirations
                .pop_first()
                .expect("expiry index was non-empty after first");
            if self
                .entries
                .get(&topic)
                .is_some_and(|entry| entry.expires_at == Some(deadline))
            {
                self.remove(&topic);
            }
        }
    }
}

impl MemoryRetainStorage {
    pub fn new(scx: ServerContext) -> Self {
        Self::with_limits(scx, Limits::default())
    }

    fn with_limits(scx: ServerContext, limits: Limits) -> Self {
        Self {
            inner: Arc::new(Inner {
                scx,
                state: Mutex::new(State::default()),
                limits,
            }),
        }
    }

    pub async fn stats(&self) -> RetainedStats {
        let mut state = self.inner.state.lock().await;
        state.purge_expired(Instant::now());
        RetainedStats {
            entries: state.entries.len(),
            accounted_bytes: state.used_bytes,
            max_entries: self.inner.limits.entries,
            max_accounted_bytes: self.inner.limits.bytes,
            capacity_rejections: state.capacity_rejections,
        }
    }

    pub async fn install(&self) {
        *self.inner.scx.extends.retain_mut().await = Box::new(self.clone());
    }
}

#[async_trait]
impl RetainStorage for MemoryRetainStorage {
    fn enable(&self) -> bool {
        true
    }

    fn need_sync(&self) -> bool {
        false
    }

    async fn set(
        &self,
        topic: &TopicName,
        retain: Retain,
        expiry_interval: Option<Duration>,
    ) -> rmqtt::Result<()> {
        // Preserve the existing rule that broker-owned notifications and
        // heartbeat cannot create retained values.
        if !matches!(retain.from.typ(), FromType::Custom | FromType::LastWill) {
            return Ok(());
        }
        let topic_str = <TopicName as AsRef<str>>::as_ref(topic);
        let clear = retain.publish.payload.is_empty();
        let size = if clear {
            0
        } else {
            charge(topic_str, &retain)?
        };
        let mut state = self.inner.state.lock().await;
        state.purge_expired(Instant::now());
        if clear {
            // A clear must remain possible even when every budget is full.
            state.remove(topic_str);
            return Ok(());
        }
        if !state.fits(topic_str, size, self.inner.limits) {
            state.capacity_rejections += 1;
            if state.capacity_rejections.is_power_of_two() {
                tracing::warn!(
                    rejections = state.capacity_rejections,
                    entries = state.entries.len(),
                    accounted_bytes = state.used_bytes,
                    "retained storage quota exceeded"
                );
            }
            return Err(io::Error::other("retained storage quota exceeded").into());
        }
        // Check before replacing so rejected writes cannot erase an old
        // value or its expiry index.
        state.remove(topic_str);
        let expires_at = expiry_interval.map(|period| Instant::now() + period);
        if let Some(deadline) = expires_at {
            state.expirations.insert((deadline, topic_str.to_owned()));
        }
        state.used_bytes += size;
        let usage = state.owners.entry(scope(topic_str).to_owned()).or_default();
        usage.entries += 1;
        usage.bytes += size;
        state.entries.insert(
            topic_str.to_owned(),
            Entry {
                retain,
                expires_at,
                charge: size,
            },
        );
        state.maximum_entries = state.maximum_entries.max(state.entries.len());
        Ok(())
    }

    async fn get(&self, topic_filter: &TopicFilter) -> rmqtt::Result<Vec<(TopicName, Retain)>> {
        let filter = Topic::from_str(topic_filter.as_ref())?;
        let now = Instant::now();
        let mut state = self.inner.state.lock().await;
        state.purge_expired(now);
        Ok(state
            .entries
            .iter()
            .filter(|(topic, _)| filter.matches_str(topic.as_str()))
            .map(|(topic, entry)| (TopicName::from(topic.clone()), entry.retain.clone()))
            .collect())
    }

    async fn get_all_paginated(
        &self,
        offset: usize,
        limit: usize,
    ) -> rmqtt::Result<(Vec<(TopicName, Retain, Option<Duration>)>, bool)> {
        let now = Instant::now();
        let mut state = self.inner.state.lock().await;
        state.purge_expired(now);
        let mut entries = state
            .entries
            .iter()
            .skip(offset)
            .take(limit.saturating_add(1))
            .map(|(topic, entry)| {
                (
                    TopicName::from(topic.clone()),
                    entry.retain.clone(),
                    entry
                        .expires_at
                        .map(|deadline| deadline.saturating_duration_since(now)),
                )
            })
            .collect::<Vec<_>>();
        let has_more = entries.len() > limit;
        entries.truncate(limit);
        Ok((entries, has_more))
    }

    async fn count(&self) -> isize {
        let now = Instant::now();
        let mut state = self.inner.state.lock().await;
        state.purge_expired(now);
        state.entries.len() as isize
    }

    async fn max(&self) -> isize {
        self.inner.state.lock().await.maximum_entries as isize
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bytes::Bytes;
    use rmqtt::codec::types::QoS;
    use rmqtt::types::{CodecPublish, From, Id, Publish};

    fn client_retain(topic: &str, payload: &'static [u8]) -> Retain {
        Retain {
            msg_id: None,
            from: From::from_custom(Id::from(0, "client".into())),
            publish: Publish::from(CodecPublish {
                dup: false,
                retain: true,
                qos: QoS::AtMostOnce,
                topic: TopicName::from(topic.to_owned()),
                packet_id: None,
                payload: Bytes::from_static(payload),
                properties: None,
            }),
        }
    }

    #[tokio::test]
    async fn retained_values_support_more_than_the_old_10000_topic_limit() {
        let scx = ServerContext::new().build().await;
        let store = MemoryRetainStorage::new(scx);
        for index in 0..10_010 {
            let topic = TopicName::from(format!("meshcore/STO/{index}/status"));
            store
                .set(&topic, client_retain(topic.as_ref(), b"status"), None)
                .await
                .unwrap();
        }
        assert_eq!(store.count().await, 10_010);
        assert_eq!(store.max().await, 10_010);
    }

    #[tokio::test(start_paused = true)]
    async fn capacity_preserves_existing_values_and_releases_on_clear_or_expiry() {
        let scx = ServerContext::new().build().await;
        let store = MemoryRetainStorage::with_limits(
            scx,
            Limits {
                entries: 2,
                bytes: usize::MAX,
                owner_entries: 1,
                owner_bytes: usize::MAX,
            },
        );
        let a = TopicName::from("meshcore/STO/A/status");
        let same_owner = TopicName::from("meshcore/GOT/A/packets");
        let b = TopicName::from("meshcore/STO/B/status");
        let c = TopicName::from("meshcore/STO/C/status");
        store
            .set(&a, client_retain(a.as_ref(), b"old"), None)
            .await
            .unwrap();
        assert!(
            store
                .set(
                    &same_owner,
                    client_retain(same_owner.as_ref(), b"other"),
                    None
                )
                .await
                .is_err()
        );
        store
            .set(&a, client_retain(a.as_ref(), b"new"), None)
            .await
            .unwrap();
        store
            .set(
                &b,
                client_retain(b.as_ref(), b"value"),
                Some(Duration::from_secs(2)),
            )
            .await
            .unwrap();
        assert!(
            store
                .set(&c, client_retain(c.as_ref(), b"value"), None)
                .await
                .is_err()
        );
        assert_eq!(store.count().await, 2);
        tokio::time::advance(Duration::from_secs(3)).await;
        store
            .set(&c, client_retain(c.as_ref(), b"value"), None)
            .await
            .unwrap();
        store
            .set(&a, client_retain(a.as_ref(), b""), None)
            .await
            .unwrap();
        store
            .set(
                &same_owner,
                client_retain(same_owner.as_ref(), b"value"),
                None,
            )
            .await
            .unwrap();
        assert_eq!(store.count().await, 2);
        let state = store.inner.state.lock().await;
        assert_eq!(state.owners.len(), 2);
        assert_eq!(state.capacity_rejections, 2);
        assert_eq!(
            state.used_bytes,
            state
                .entries
                .values()
                .map(|entry| entry.charge)
                .sum::<usize>()
        );
    }

    #[tokio::test]
    async fn oversized_replacement_keeps_old_value_and_expiry() {
        let scx = ServerContext::new().build().await;
        let topic = TopicName::from("meshcore/STO/A/status");
        let old = client_retain(topic.as_ref(), b"old");
        let size = charge(topic.as_ref(), &old).unwrap();
        let store = MemoryRetainStorage::with_limits(
            scx,
            Limits {
                entries: 10,
                bytes: size,
                owner_entries: 10,
                owner_bytes: size,
            },
        );
        store
            .set(&topic, old, Some(Duration::from_secs(60)))
            .await
            .unwrap();
        assert!(
            store
                .set(&topic, client_retain(topic.as_ref(), b"much larger"), None)
                .await
                .is_err()
        );
        let values = store
            .get(&TopicFilter::from("meshcore/STO/A/status"))
            .await
            .unwrap();
        assert_eq!(values[0].1.publish.payload, Bytes::from_static(b"old"));
        let state = store.inner.state.lock().await;
        assert_eq!(state.expirations.len(), 1);
        assert_eq!(state.used_bytes, size);
    }

    #[tokio::test]
    async fn retained_clear_and_replace_follow_standard_mqtt() {
        let scx = ServerContext::new().build().await;
        let store = MemoryRetainStorage::new(scx);
        let topic = TopicName::from("meshcore/STO/ABC/status");
        store
            .set(&topic, client_retain(topic.as_ref(), b"old"), None)
            .await
            .unwrap();
        store
            .set(&topic, client_retain(topic.as_ref(), b"new"), None)
            .await
            .unwrap();
        let filter = TopicFilter::from("meshcore/STO/ABC/status");
        assert_eq!(
            store.get(&filter).await.unwrap()[0].1.publish.payload,
            Bytes::from_static(b"new")
        );
        store
            .set(&topic, client_retain(topic.as_ref(), b""), None)
            .await
            .unwrap();
        assert!(store.get(&filter).await.unwrap().is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn mqtt_five_explicit_message_expiry_is_respected() {
        let scx = ServerContext::new().build().await;
        let store = MemoryRetainStorage::new(scx);
        let topic = TopicName::from("meshcore/STO/ABC/status");
        let filter = TopicFilter::from("meshcore/STO/ABC/status");
        store
            .set(
                &topic,
                client_retain(topic.as_ref(), b"value"),
                Some(Duration::from_secs(5)),
            )
            .await
            .unwrap();
        assert_eq!(store.count().await, 1);
        tokio::time::advance(Duration::from_secs(6)).await;
        assert_eq!(store.count().await, 0);
        assert!(store.inner.state.lock().await.entries.is_empty());
        assert!(store.get(&filter).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn pagination_clones_only_the_requested_sorted_page() {
        let scx = ServerContext::new().build().await;
        let store = MemoryRetainStorage::new(scx);
        for topic in ["z", "a", "m", "b"] {
            let topic = TopicName::from(topic.to_owned());
            store
                .set(&topic, client_retain(topic.as_ref(), b"value"), None)
                .await
                .unwrap();
        }
        let (page, has_more) = store.get_all_paginated(1, 2).await.unwrap();
        assert_eq!(
            page.iter()
                .map(|row| <TopicName as AsRef<str>>::as_ref(&row.0))
                .collect::<Vec<_>>(),
            ["b", "m"]
        );
        assert!(has_more);
    }
}
