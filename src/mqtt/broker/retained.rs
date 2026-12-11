//! Disabled MQTT retained-message store: retained messages are not kept.
//! Every publish is delivered live only, so late subscribers receive nothing.
//! The store implements the RMQTT interface but keeps no entries.
use async_trait::async_trait;
use rmqtt::context::ServerContext;
use rmqtt::retain::RetainStorage;
use rmqtt::topic::Topic;
use rmqtt::types::{Retain, TopicFilter, TopicName};
use std::str::FromStr;
use std::sync::Arc;
use std::time::Duration;

#[derive(Clone)]
pub struct MemoryRetainStorage {
    inner: Arc<Inner>,
}

struct Inner {
    scx: ServerContext,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RetainedStats {
    pub entries: usize,
    pub accounted_bytes: usize,
    pub max_accounted_bytes: usize,
    pub capacity_rejections: u64,
}

impl MemoryRetainStorage {
    pub fn new(scx: ServerContext) -> Self {
        Self {
            inner: Arc::new(Inner { scx }),
        }
    }

    pub async fn stats(&self) -> RetainedStats {
        RetainedStats {
            entries: 0,
            accounted_bytes: 0,
            max_accounted_bytes: 0,
            capacity_rejections: 0,
        }
    }

    pub async fn install(&self) {
        *self.inner.scx.extends.retain_mut().await = Box::new(self.clone());
    }
}

#[async_trait]
impl RetainStorage for MemoryRetainStorage {
    fn enable(&self) -> bool {
        // Accept the RETAIN flag at the protocol layer (so wills and
        // publishes with RETAIN=1 are not rejected with Retain Not
        // Supported), but store nothing: set()/get() are no-ops.
        true
    }

    fn need_sync(&self) -> bool {
        false
    }

    async fn set(
        &self,
        _topic: &TopicName,
        _retain: Retain,
        _expiry_interval: Option<Duration>,
    ) -> rmqtt::Result<()> {
        // Retained messages are disabled: drop everything, keep nothing.
        return Ok(());
    }

    async fn get(&self, topic_filter: &TopicFilter) -> rmqtt::Result<Vec<(TopicName, Retain)>> {
        let _ = Topic::from_str(topic_filter.as_ref())?;
        Ok(Vec::new())
    }

    async fn get_all_paginated(
        &self,
        _offset: usize,
        _limit: usize,
    ) -> rmqtt::Result<(Vec<(TopicName, Retain, Option<Duration>)>, bool)> {
        Ok((Vec::new(), false))
    }

    async fn count(&self) -> isize {
        0
    }

    async fn max(&self) -> isize {
        0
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
    async fn retained_storage_is_disabled_and_keeps_nothing() {
        let scx = ServerContext::new().build().await;
        let store = MemoryRetainStorage::new(scx);
        assert!(store.enable());
        let topic = TopicName::from("meshcore/STO/ABC/status");
        store
            .set(&topic, client_retain(topic.as_ref(), b"value"), None)
            .await
            .unwrap();
        // A retained clear is also a no-op.
        store
            .set(&topic, client_retain(topic.as_ref(), b""), None)
            .await
            .unwrap();
        let filter = TopicFilter::from("meshcore/STO/ABC/status");
        assert!(store.get(&filter).await.unwrap().is_empty());
        let (page, has_more) = store.get_all_paginated(0, 10).await.unwrap();
        assert!(page.is_empty());
        assert!(!has_more);
        assert_eq!(store.count().await, 0);
        assert_eq!(store.max().await, 0);
    }
}
