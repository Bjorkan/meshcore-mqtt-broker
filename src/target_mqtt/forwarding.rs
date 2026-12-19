use super::connection::RumqttTarget;
use super::{TargetError, TargetSink, TargetStatus};
use crate::config::TargetMqttConfig;
use bytes::Bytes;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

const TARGET_PUBLISH_TIMEOUT: Duration = Duration::from_secs(5);
const TARGET_MAX_PENDING: usize = 1_000;

#[derive(Clone)]
pub struct TargetBridge {
    inner: Arc<Inner>,
}

struct Inner {
    sink: Arc<dyn TargetSink>,
    dropped: AtomicU64,
    successful: AtomicU64,
    pending: AtomicUsize,
    publish_timeout: Duration,
    max_pending: usize,
    forward_public_extensions: bool,
    tx: StdMutex<Option<mpsc::Sender<ForwardMessage>>>,
    worker: StdMutex<Option<JoinHandle<()>>>,
}

struct ForwardMessage {
    topic: String,
    payload: Bytes,
    retained: bool,
}

impl TargetBridge {
    /// `max_payload_bytes` is the largest payload the broker can accept (see
    /// `mqtt::policy::max_accepted_payload_bytes`); every accepted message
    /// must fit the outgoing packet limit together with its topic.
    pub fn start(
        config: TargetMqttConfig,
        client_id: String,
        max_payload_bytes: usize,
    ) -> Result<Option<Self>, TargetError> {
        if !config.enabled {
            return Ok(None);
        }
        let sink = RumqttTarget::connect(&config, &client_id, max_payload_bytes)?;
        Ok(Some(Self::with_sink_and_public_extensions(
            sink,
            config.forward_public_extensions,
        )))
    }

    pub fn with_sink(sink: Arc<dyn TargetSink>) -> Self {
        Self::with_sink_and_public_extensions(sink, false)
    }

    pub fn with_sink_and_public_extensions(
        sink: Arc<dyn TargetSink>,
        forward_public_extensions: bool,
    ) -> Self {
        Self::with_limits(
            sink,
            TARGET_PUBLISH_TIMEOUT,
            TARGET_MAX_PENDING,
            forward_public_extensions,
        )
    }

    fn with_limits(
        sink: Arc<dyn TargetSink>,
        publish_timeout: Duration,
        max_pending: usize,
        forward_public_extensions: bool,
    ) -> Self {
        assert!(max_pending > 0);
        let (tx, rx) = mpsc::channel(max_pending);
        let bridge = Self {
            inner: Arc::new(Inner {
                sink,
                dropped: AtomicU64::new(0),
                successful: AtomicU64::new(0),
                pending: AtomicUsize::new(0),
                publish_timeout,
                max_pending,
                forward_public_extensions,
                tx: StdMutex::new(Some(tx)),
                worker: StdMutex::new(None),
            }),
        };
        let worker_bridge = bridge.clone();
        let worker = tokio::spawn(async move { worker_bridge.worker_loop(rx).await });
        *bridge.inner.worker.lock().unwrap() = Some(worker);
        bridge
    }

    /// Forward a publish toward Target MQTT. Retained messages are disabled:
    /// the bridge always sends `retain=false`, regardless of the caller's flag.
    /// Existing retained values on the remote broker are not cleared.
    pub fn offer_publish_with_retain(
        &self,
        public_key: &str,
        topic: &str,
        payload: Bytes,
        _retained: bool,
    ) {
        if !should_forward_to_target(public_key, topic, self.inner.forward_public_extensions) {
            return;
        }
        // The sender is the admission gate. Holding its short lock serializes
        // offers with shutdown and with other pending-count reservations.
        let sender = self.inner.tx.lock().unwrap();
        let Some(tx) = sender.as_ref() else {
            return;
        };
        if !self.inner.sink.connected()
            || self.inner.pending.load(Ordering::Acquire) >= self.inner.max_pending
        {
            self.inner.dropped.fetch_add(1, Ordering::Relaxed);
            return;
        }
        self.inner.pending.fetch_add(1, Ordering::AcqRel);
        // Retained messages are disabled: never persist on the remote broker.
        let message = ForwardMessage {
            topic: topic.to_owned(),
            payload,
            retained: false,
        };
        if tx.try_send(message).is_err() {
            self.inner.pending.fetch_sub(1, Ordering::AcqRel);
            self.inner.dropped.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// A single worker preserves retained and ordinary publish order.
    async fn worker_loop(self, mut rx: mpsc::Receiver<ForwardMessage>) {
        while let Some(message) = rx.recv().await {
            self.forward(message).await;
            self.inner.pending.fetch_sub(1, Ordering::AcqRel);
        }
    }

    async fn forward(&self, message: ForwardMessage) {
        let result = self
            .publish(&message.topic, message.payload, message.retained)
            .await;
        match result {
            Ok(()) => {
                self.inner.successful.fetch_add(1, Ordering::Relaxed);
            }
            Err(error) => {
                let drops = self.inner.dropped.fetch_add(1, Ordering::Relaxed) + 1;
                if drops.is_power_of_two() {
                    tracing::warn!(drops, %error, "target MQTT forward dropped");
                }
            }
        }
    }

    async fn publish(&self, topic: &str, payload: Bytes, retain: bool) -> Result<(), TargetError> {
        self.ensure_ready()?;
        match tokio::time::timeout(
            self.inner.publish_timeout,
            self.inner.sink.publish(topic, payload, retain),
        )
        .await
        {
            Ok(result) => result,
            Err(_) => {
                self.inner.sink.on_publish_timeout();
                Err(TargetError::Timeout)
            }
        }
    }

    fn ensure_ready(&self) -> Result<(), TargetError> {
        if !self.inner.sink.connected() {
            Err(TargetError::NotReady)
        } else {
            Ok(())
        }
    }

    pub fn pending_count(&self) -> usize {
        self.inner.pending.load(Ordering::Acquire)
    }

    pub fn status(&self) -> TargetStatus {
        TargetStatus {
            enabled: true,
            connected: self.inner.sink.connected(),
            dropped_messages: self.inner.dropped.load(Ordering::Relaxed),
            successful_messages: self.inner.successful.load(Ordering::Relaxed),
        }
    }

    pub async fn stop(&self) {
        // Taking the only sender stops admission and lets the worker drain.
        if self.inner.tx.lock().unwrap().take().is_none() {
            return;
        }
        let worker = self.inner.worker.lock().unwrap().take();
        if let Some(mut task) = worker
            && tokio::time::timeout(Duration::from_secs(5), &mut task)
                .await
                .is_err()
        {
            tracing::warn!("target MQTT worker did not drain within 5 s; aborting");
            task.abort();
            let _ = task.await;
        }
        let abandoned = self.inner.pending.swap(0, Ordering::AcqRel);
        self.inner
            .dropped
            .fetch_add(abandoned as u64, Ordering::Relaxed);
        self.inner.sink.stop().await;
    }
}

fn should_forward_to_target(public_key: &str, topic: &str, extensions: bool) -> bool {
    // The broker already authorized this observer's publication. Forward
    // public telemetry, but never export reserved control-plane roots.
    let mut parts = topic.splitn(4, '/');
    let (Some("meshcore"), Some(iata), Some(key), Some(subtopic)) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return false;
    };
    if !(iata == "test" || iata.len() == 3 && iata.bytes().all(|c| c.is_ascii_uppercase()))
        || key.len() != 64
        || !key.bytes().all(|c| c.is_ascii_hexdigit())
        || !key.eq_ignore_ascii_case(public_key)
        || subtopic.contains(['+', '#', '\0'])
        || subtopic.split('/').any(|part| part.trim().is_empty())
    {
        return false;
    }
    let root = subtopic.split('/').next().unwrap_or_default();
    if ["serial", "internal", "error", "raw"]
        .iter()
        .any(|reserved| root.eq_ignore_ascii_case(reserved))
    {
        return false;
    }
    extensions
        || ["status", "packets", "neighbors"]
            .iter()
            .any(|leaf| subtopic.eq_ignore_ascii_case(leaf))
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use std::sync::Mutex as StdMutex;
    use std::sync::atomic::AtomicBool;

    const KEY: &str = "4852B69364572B52EFA1B6BB3E6D0ABED4F389A1CBFBB60A9BBA2CCE649CAF0E";

    #[derive(Default)]
    struct FakeSink {
        connected: AtomicBool,
        writes: StdMutex<Vec<(String, Vec<u8>, bool)>>,
        failures: AtomicUsize,
    }

    #[async_trait]
    impl TargetSink for FakeSink {
        fn connected(&self) -> bool {
            self.connected.load(Ordering::Acquire)
        }
        async fn publish(
            &self,
            topic: &str,
            payload: Bytes,
            retain: bool,
        ) -> Result<(), TargetError> {
            self.writes
                .lock()
                .unwrap()
                .push((topic.into(), payload.to_vec(), retain));
            if self
                .failures
                .try_update(Ordering::AcqRel, Ordering::Acquire, |left| {
                    (left > 0).then(|| left - 1)
                })
                .is_ok()
            {
                Err(TargetError::Publish("injected failure".into()))
            } else {
                Ok(())
            }
        }
        async fn stop(&self) {}
    }

    async fn settle(bridge: &TargetBridge) {
        for _ in 0..100 {
            if bridge.inner.pending.load(Ordering::Acquire) == 0 {
                return;
            }
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        panic!("target bridge did not settle");
    }

    #[test]
    fn forwarding_policy_allows_public_extensions_and_excludes_private_roots() {
        for subtopic in [
            "status",
            "STATUS",
            "packets",
            "neighbors",
            "polling",
            "telemetry",
            "battery",
            "pollkey",
            "vendor/status",
            "status/extra",
        ] {
            assert!(should_forward_to_target(
                KEY,
                &format!("meshcore/STO/{KEY}/{subtopic}"),
                true,
            ));
        }
        for subtopic in [
            "serial/commands",
            "internal",
            "error",
            "serial/responses",
            "SeRiAl/private",
            "Internal/foo",
            "error/detail",
            "raw",
            "raw/packet",
            "vendor/+",
            "status/",
            "",
        ] {
            assert!(!should_forward_to_target(
                KEY,
                &format!("meshcore/STO/{KEY}/{subtopic}"),
                true,
            ));
        }
    }

    #[test]
    fn default_export_excludes_extensions() {
        for leaf in ["status", "STATUS", "packets", "neighbors"] {
            assert!(should_forward_to_target(
                KEY,
                &format!("meshcore/STO/{KEY}/{leaf}"),
                false
            ));
        }
        for leaf in ["polling", "pollkey", "status/extra", "vendor/private"] {
            assert!(!should_forward_to_target(
                KEY,
                &format!("meshcore/STO/{KEY}/{leaf}"),
                false
            ));
        }
    }

    #[tokio::test]
    async fn stop_drains_connected_queue() {
        let sink = Arc::new(FakeSink::default());
        sink.connected.store(true, Ordering::Release);
        let bridge = TargetBridge::with_sink(sink.clone());
        let topic = format!("meshcore/STO/{KEY}/status");
        for _ in 0..3 {
            bridge.offer_publish_with_retain(KEY, &topic, Bytes::from_static(b"{}"), false);
        }
        bridge.stop().await;
        assert_eq!(sink.writes.lock().unwrap().len(), 3);
        assert_eq!(bridge.status().successful_messages, 3);
        assert_eq!(bridge.pending_count(), 0);
    }

    #[tokio::test]
    async fn offline_queue_and_publish_results_have_compatible_counters() {
        let sink = Arc::new(FakeSink::default());
        let bridge = TargetBridge::with_sink(sink.clone());
        bridge.offer_publish_with_retain(
            KEY,
            &format!("meshcore/STO/{KEY}/status"),
            Bytes::from_static(b"{}"),
            false,
        );
        assert_eq!(
            bridge.status(),
            TargetStatus {
                enabled: true,
                connected: false,
                dropped_messages: 1,
                successful_messages: 0,
            }
        );
        sink.connected.store(true, Ordering::Release);
        bridge.offer_publish_with_retain(
            KEY,
            &format!("meshcore/STO/{KEY}/status"),
            Bytes::from_static(b"{}"),
            false,
        );
        settle(&bridge).await;
        assert_eq!(
            bridge.status(),
            TargetStatus {
                enabled: true,
                connected: true,
                dropped_messages: 1,
                successful_messages: 1,
            }
        );
        bridge.stop().await;
    }

    #[tokio::test]
    async fn retention_is_always_dropped_including_for_empty_payload() {
        let sink = Arc::new(FakeSink::default());
        sink.connected.store(true, Ordering::Release);
        let bridge = TargetBridge::with_sink(sink.clone());
        let topic = format!("meshcore/STO/{KEY}/status");
        let neighbor = format!("meshcore/STO/{KEY}/neighbors");
        bridge.offer_publish_with_retain(KEY, &topic, Bytes::from_static(b"old"), true);
        bridge.offer_publish_with_retain(KEY, &topic, Bytes::from_static(b"live"), false);
        bridge.offer_publish_with_retain(KEY, &neighbor, Bytes::from_static(b"neighbor"), false);
        bridge.offer_publish_with_retain(KEY, &topic, Bytes::new(), true);
        settle(&bridge).await;
        {
            let writes = sink.writes.lock().unwrap();
            assert_eq!(writes.len(), 4);
            assert!(writes.iter().all(|row| !row.2));
            assert!(writes[3].1.is_empty());
        }
        bridge.stop().await;
    }

    #[tokio::test]
    async fn target_does_not_generate_implicit_expiry_or_capacity_clears() {
        let sink = Arc::new(FakeSink::default());
        sink.connected.store(true, Ordering::Release);
        let bridge = TargetBridge::with_limits(sink.clone(), Duration::from_secs(1), 100, false);
        for iata in ["STO", "MMX", "GOT"] {
            bridge.offer_publish_with_retain(
                KEY,
                &format!("meshcore/{iata}/{KEY}/neighbors"),
                Bytes::from_static(b"retained"),
                true,
            );
        }
        settle(&bridge).await;
        tokio::time::sleep(Duration::from_millis(50)).await;
        {
            let writes = sink.writes.lock().unwrap();
            assert_eq!(writes.len(), 3);
            assert!(
                writes
                    .iter()
                    .all(|(_, payload, retain)| !retain && !payload.is_empty())
            );
        }
        bridge.stop().await;
    }

    #[derive(Default)]
    struct BlockingSink {
        connected: AtomicBool,
    }

    #[async_trait]
    impl TargetSink for BlockingSink {
        fn connected(&self) -> bool {
            self.connected.load(Ordering::Acquire)
        }
        async fn publish(
            &self,
            _topic: &str,
            _payload: Bytes,
            _retain: bool,
        ) -> Result<(), TargetError> {
            std::future::pending::<()>().await;
            unreachable!()
        }
        async fn stop(&self) {}
    }

    #[tokio::test]
    async fn publish_timeout_drops_the_message_and_the_worker_continues() {
        let sink = Arc::new(BlockingSink::default());
        sink.connected.store(true, Ordering::Release);
        let bridge = TargetBridge::with_limits(sink, Duration::from_millis(50), 10, false);
        bridge.offer_publish_with_retain(
            KEY,
            &format!("meshcore/STO/{KEY}/status"),
            Bytes::from_static(b"{}"),
            false,
        );
        bridge.offer_publish_with_retain(
            KEY,
            &format!("meshcore/STO/{KEY}/packets"),
            Bytes::from_static(b"{}"),
            false,
        );
        settle(&bridge).await;
        assert_eq!(bridge.status().dropped_messages, 2);
        assert_eq!(bridge.status().successful_messages, 0);
        bridge.stop().await;
    }

    #[derive(Default)]
    struct GatedSink {
        connected: AtomicBool,
        writes: StdMutex<Vec<(String, Vec<u8>, bool)>>,
        gate: tokio::sync::Notify,
        gated_once: AtomicBool,
    }
    #[async_trait]
    impl TargetSink for GatedSink {
        fn connected(&self) -> bool {
            self.connected.load(Ordering::Acquire)
        }
        async fn publish(
            &self,
            topic: &str,
            payload: Bytes,
            retain: bool,
        ) -> Result<(), TargetError> {
            if !self.gated_once.swap(true, Ordering::AcqRel) {
                self.gate.notified().await;
            }
            self.writes
                .lock()
                .unwrap()
                .push((topic.into(), payload.to_vec(), retain));
            Ok(())
        }
        async fn stop(&self) {}
    }

    #[tokio::test]
    async fn publish_order_matches_offer_order_under_delay_without_retain() {
        let sink = Arc::new(GatedSink::default());
        sink.connected.store(true, Ordering::Release);
        let bridge = TargetBridge::with_limits(sink.clone(), Duration::from_secs(1), 10, false);
        let first = format!("meshcore/STO/{KEY}/neighbors");
        let second = format!("meshcore/MMX/{KEY}/neighbors");
        bridge.offer_publish_with_retain(KEY, &first, Bytes::from_static(b"older"), true);
        bridge.offer_publish_with_retain(KEY, &second, Bytes::from_static(b"newer"), true);
        tokio::time::sleep(Duration::from_millis(10)).await;
        // The worker holds the first publish at the gate: the newer publish
        // must wait behind it instead of overtaking it on another task.
        assert!(sink.writes.lock().unwrap().is_empty());
        sink.gate.notify_one();
        settle(&bridge).await;
        {
            let writes = sink.writes.lock().unwrap();
            let topics = writes
                .iter()
                .map(|(topic, _, _)| topic.as_str())
                .collect::<Vec<_>>();
            assert_eq!(topics, [first.as_str(), second.as_str()]);
            assert!(writes.iter().all(|(_, _, retain)| !retain));
        }
        assert_eq!(bridge.status().successful_messages, 2);
        bridge.stop().await;
    }
}
