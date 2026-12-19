use super::{TargetError, TargetSink};
use crate::config::MAX_TOPIC_BYTES;
use crate::config::TargetMqttConfig;
use async_trait::async_trait;
use bytes::Bytes;
use rumqttc::{
    AsyncClient, Event, Incoming, MqttOptions, Outgoing, QoS, TlsConfiguration, Transport,
};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;
use tokio::sync::{Mutex, Notify, oneshot};
use tokio::task::JoinHandle;

type WriteCompletion = oneshot::Sender<Result<(), TargetError>>;

/// rumqttc's default outgoing packet limit, kept as a floor.
const RUMQTTC_DEFAULT_PACKET_BYTES: usize = 10 * 1024;

/// Outgoing packet limit that fits every accepted message. rumqttc checks
/// the whole encoded packet: a QoS 0 MQTT 3.1.1 PUBLISH is a fixed header
/// (1 byte plus up to 4 remaining-length bytes), a 2-byte topic length, the
/// topic (at most MAX_TOPIC_BYTES) and the payload. No packet identifier or
/// properties are sent.
fn outgoing_packet_limit(max_payload_bytes: usize) -> usize {
    max_payload_bytes
        .saturating_add(MAX_TOPIC_BYTES + 2 + 5)
        .max(RUMQTTC_DEFAULT_PACKET_BYTES)
}

#[derive(Default)]
struct ConnectionState {
    client: Option<AsyncClient>,
    // The bridge has one forwarding worker. A timed-out write still owns
    // this slot until its outgoing event or connection failure.
    pending: Option<WriteCompletion>,
}

impl ConnectionState {
    fn disconnect(&mut self, error: TargetError) {
        self.client = None;
        if let Some(complete) = self.pending.take() {
            let _ = complete.send(Err(error));
        }
    }
}

pub(super) struct RumqttTarget {
    state: Arc<StdMutex<ConnectionState>>,
    task: Mutex<Option<JoinHandle<()>>>,
    reconnect_requested: Arc<Notify>,
}

impl RumqttTarget {
    pub(super) fn connect(
        config: &TargetMqttConfig,
        client_id: &str,
        max_payload_bytes: usize,
    ) -> Result<Arc<Self>, TargetError> {
        let url = url::Url::parse(&config.url)
            .map_err(|error| TargetError::Configuration(error.to_string()))?;
        let host = url
            .host_str()
            .ok_or_else(|| TargetError::Configuration("MQTT URL has no host".into()))?;
        let secure = url.scheme() == "mqtts";
        let port = url.port().unwrap_or(if secure { 8_883 } else { 1_883 });
        let mut options = MqttOptions::new(client_id, host, port);
        options.set_clean_session(true);
        options.set_request_channel_capacity(1);
        options.set_keep_alive(Duration::from_secs(30));
        // A rejected encode drops the connection and loses queued telemetry,
        // so size the outgoing limit for the largest accepted message.
        options.set_max_packet_size(
            RUMQTTC_DEFAULT_PACKET_BYTES,
            outgoing_packet_limit(max_payload_bytes),
        );
        if secure {
            options.set_transport(Transport::tls_with_config(TlsConfiguration::Native));
        }
        let url_username = percent_decode(url.username());
        let url_password = url.password().map(percent_decode).unwrap_or_default();
        let username = if config.username.is_empty() {
            url_username
        } else {
            config.username.clone()
        };
        let password = if config.password.is_empty() {
            url_password
        } else {
            config.password.clone()
        };
        if !username.is_empty() || !password.is_empty() {
            options.set_credentials(username, password);
        }
        let state = Arc::new(StdMutex::new(ConnectionState::default()));
        let task_state = state.clone();
        let reconnect_requested = Arc::new(Notify::new());
        let reconnect_signal = reconnect_requested.clone();
        let reconnect = Duration::from_millis(config.reconnect_period_ms);
        let connect_timeout = config.connect_timeout_ms.div_ceil(1_000);
        let task = tokio::spawn(async move {
            loop {
                // A fresh pair on each connection discards old requests and
                // callbacks. QoS 0 forwarding has no reconnect replay queue.
                let (client, mut eventloop) = AsyncClient::new(options.clone(), 1);
                eventloop
                    .network_options
                    .set_connection_timeout(connect_timeout);
                loop {
                    let event = tokio::select! {
                        biased;
                        _ = reconnect_signal.notified() => {
                            task_state.lock().unwrap().disconnect(TargetError::Timeout);
                            break;
                        }
                        event = eventloop.poll() => event,
                    };
                    match event {
                        Ok(Event::Incoming(Incoming::ConnAck(_))) => {
                            task_state.lock().unwrap().client = Some(client.clone());
                            tracing::info!("connected to target MQTT broker");
                        }
                        Ok(Event::Outgoing(Outgoing::Publish(_))) => {
                            if let Some(complete) = task_state.lock().unwrap().pending.take() {
                                let _ = complete.send(Ok(()));
                            }
                        }
                        Ok(_) => {}
                        Err(error) => {
                            let error = TargetError::Publish(error.to_string());
                            task_state.lock().unwrap().disconnect(error.clone());
                            tracing::warn!(%error, "target MQTT connection unavailable");
                            break;
                        }
                    }
                }
                drop(eventloop);
                drop(client);
                if reconnect.is_zero() {
                    break;
                }
                tokio::time::sleep(reconnect).await;
            }
        });
        Ok(Arc::new(Self {
            state,
            task: Mutex::new(Some(task)),
            reconnect_requested,
        }))
    }
}

#[async_trait]
impl TargetSink for RumqttTarget {
    fn connected(&self) -> bool {
        self.state.lock().unwrap().client.is_some()
    }

    async fn publish(&self, topic: &str, payload: Bytes, retain: bool) -> Result<(), TargetError> {
        let completed = {
            let mut state = self.state.lock().unwrap();
            let client = state.client.as_ref().ok_or(TargetError::NotReady)?;
            if state.pending.is_some() {
                return Err(TargetError::NotReady);
            }
            // Nonblocking submission under the same short lock as callback
            // handling prevents cancellation between registration and send.
            client
                .try_publish(topic, QoS::AtMostOnce, retain, payload)
                .map_err(|error| TargetError::Publish(error.to_string()))?;
            let (complete, completed) = oneshot::channel();
            state.pending = Some(complete);
            completed
        };
        // If this future times out, later calls are rejected until the old
        // event consumes the slot or the entire connection is discarded.
        completed.await.map_err(|_| TargetError::CallbackStopped)?
    }

    fn on_publish_timeout(&self) {
        let mut state = self.state.lock().unwrap();
        if state.pending.is_some() {
            // Never reuse a slot while its old event loop can emit callbacks.
            state.disconnect(TargetError::Timeout);
            self.reconnect_requested.notify_one();
        }
    }

    async fn stop(&self) {
        let task = self.task.lock().await.take();
        if let Some(task) = task {
            task.abort();
            let _ = task.await;
        }
        self.state.lock().unwrap().disconnect(TargetError::Stopping);
    }
}

pub(super) fn percent_decode(value: &str) -> String {
    percent_encoding::percent_decode_str(value)
        .decode_utf8_lossy()
        .into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn abandoned_write_cannot_complete_a_later_request() {
        let mut state = ConnectionState::default();
        let (first, abandoned) = oneshot::channel();
        state.pending = Some(first);
        drop(abandoned);
        assert!(state.pending.is_some());
        // A late event consumes only the abandoned slot.
        assert!(state.pending.take().unwrap().send(Ok(())).is_err());
        let (next, completed) = oneshot::channel();
        state.pending = Some(next);
        state.disconnect(TargetError::NotReady);
        assert_eq!(completed.await.unwrap(), Err(TargetError::NotReady));
        assert!(state.pending.is_none());
        assert!(state.client.is_none());
    }

    #[tokio::test]
    async fn publish_timeout_invalidates_connection_before_reusing_slot() {
        let (client, _eventloop) =
            AsyncClient::new(MqttOptions::new("timeout-test", "127.0.0.1", 1883), 1);
        let (complete, abandoned) = oneshot::channel();
        drop(abandoned);
        let target = RumqttTarget {
            state: Arc::new(StdMutex::new(ConnectionState {
                client: Some(client),
                pending: Some(complete),
            })),
            task: Mutex::new(None),
            reconnect_requested: Arc::new(Notify::new()),
        };
        target.on_publish_timeout();
        assert!(!target.connected());
        assert!(target.state.lock().unwrap().pending.is_none());
        tokio::time::timeout(
            Duration::from_secs(1),
            target.reconnect_requested.notified(),
        )
        .await
        .unwrap();
    }

    #[test]
    fn target_url_credentials_use_url_percent_decoding_not_form_decoding() {
        assert_eq!(percent_decode("literal+plus"), "literal+plus");
        assert_eq!(percent_decode("encoded%2Bplus"), "encoded+plus");
        assert_eq!(percent_decode("space%20value"), "space value");
        assert_eq!(percent_decode("r%C3%A4ksm%C3%B6rg%C3%A5s"), "räksmörgås");
    }
}
