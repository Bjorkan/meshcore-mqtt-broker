use bytes::Bytes;
use meshcore_mqtt_broker::config::TargetMqttConfig;
use meshcore_mqtt_broker::mqtt::broker::MemoryRetainStorage;
use meshcore_mqtt_broker::target_mqtt::TargetBridge;
use rmqtt::context::ServerContext;
use rmqtt::net::Builder;
use rmqtt::server::MqttServer;
use rumqttc::{AsyncClient, Event, Incoming, MqttOptions, Publish, QoS};
use std::net::{Ipv4Addr, TcpListener};
use std::time::Duration;
use tokio::task::JoinHandle;

const KEY: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

async fn next_publish(eventloop: &mut rumqttc::EventLoop) -> Publish {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Event::Incoming(Incoming::Publish(publish)) = eventloop.poll().await.unwrap() {
                return publish;
            }
        }
    })
    .await
    .expect("target subscriber timed out")
}

async fn wait_for_suback(eventloop: &mut rumqttc::EventLoop) {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if matches!(
                eventloop.poll().await.unwrap(),
                Event::Incoming(Incoming::SubAck(_))
            ) {
                return;
            }
        }
    })
    .await
    .expect("target subscription timed out");
}

async fn start_target_broker(port: u16) -> JoinHandle<rmqtt::net::Result<()>> {
    let context = ServerContext::new().build().await;
    MemoryRetainStorage::new(context.clone()).install().await;
    let listener = Builder::new()
        .name("target-test/tcp")
        .laddr((Ipv4Addr::LOCALHOST, port).into())
        .allow_anonymous(true)
        .bind()
        .unwrap()
        .tcp()
        .unwrap();
    tokio::spawn(MqttServer::new(context).listener(listener).build().run())
}

#[tokio::test]
async fn target_bridge_publishes_in_order_without_retained_replay() {
    let port = {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        listener.local_addr().unwrap().port()
    };
    let broker = start_target_broker(port).await;

    let options = MqttOptions::new("target-test-live", Ipv4Addr::LOCALHOST.to_string(), port);
    let (subscriber, mut events) = AsyncClient::new(options, 10);
    subscriber
        .subscribe("meshcore/#", QoS::AtMostOnce)
        .await
        .unwrap();
    wait_for_suback(&mut events).await;
    subscriber
        .publish("meshcore/probe", QoS::AtMostOnce, false, b"probe")
        .await
        .unwrap();
    assert_eq!(next_publish(&mut events).await.payload.as_ref(), b"probe");

    let bridge = TargetBridge::start(
        TargetMqttConfig {
            enabled: true,
            url: format!("mqtt://127.0.0.1:{port}"),
            reconnect_period_ms: 50,
            connect_timeout_ms: 1_000,
            ..Default::default()
        },
        "target-test-bridge".into(),
        10_240,
    )
    .unwrap()
    .unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        while !bridge.status().connected {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("target bridge did not connect");

    let status_topic = format!("meshcore/STO/{KEY}/status");
    let neighbors_topic = format!("meshcore/STO/{KEY}/neighbors");
    bridge.offer_publish_with_retain(KEY, &status_topic, Bytes::from_static(b"status"), false);
    bridge.offer_publish_with_retain(
        KEY,
        &neighbors_topic,
        Bytes::from_static(b"neighbors"),
        true,
    );

    tokio::time::timeout(Duration::from_secs(5), async {
        while bridge.status().successful_messages != 2 && bridge.status().dropped_messages == 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("target counters did not settle");
    assert_eq!(bridge.status().successful_messages, 2);
    assert_eq!(bridge.status().dropped_messages, 0);

    let first = next_publish(&mut events).await;
    let second = next_publish(&mut events).await;
    assert_eq!(
        (first.topic, first.payload.as_ref()),
        (status_topic, b"status".as_slice())
    );
    assert!(!first.retain);
    assert_eq!(
        (second.topic, second.payload.as_ref()),
        (neighbors_topic.clone(), b"neighbors".as_slice())
    );
    assert!(!second.retain);

    // Retained messages are disabled: the remote broker persists nothing,
    // so late subscribers receive no replay.
    let late_options = MqttOptions::new("target-test-late", Ipv4Addr::LOCALHOST.to_string(), port);
    let (late, mut late_events) = AsyncClient::new(late_options, 10);
    late.subscribe(&neighbors_topic, QoS::AtMostOnce)
        .await
        .unwrap();
    assert!(
        tokio::time::timeout(Duration::from_millis(300), next_publish(&mut late_events))
            .await
            .is_err()
    );

    bridge.stop().await;
    broker.abort();
}

#[tokio::test]
async fn target_bridge_recovers_when_the_remote_broker_comes_online() {
    let port = {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        listener.local_addr().unwrap().port()
    };
    let bridge = TargetBridge::start(
        TargetMqttConfig {
            enabled: true,
            url: format!("mqtt://127.0.0.1:{port}"),
            reconnect_period_ms: 50,
            connect_timeout_ms: 1_000,
            ..Default::default()
        },
        "target-reconnect-bridge".into(),
        10_240,
    )
    .unwrap()
    .unwrap();
    let topic = format!("meshcore/STO/{KEY}/status");
    bridge.offer_publish_with_retain(KEY, &topic, Bytes::from_static(b"offline"), false);
    assert_eq!(bridge.status().dropped_messages, 1);
    assert_eq!(bridge.status().successful_messages, 0);

    let broker = start_target_broker(port).await;
    let options = MqttOptions::new(
        "target-reconnect-subscriber",
        Ipv4Addr::LOCALHOST.to_string(),
        port,
    );
    let (subscriber, mut events) = AsyncClient::new(options, 10);
    subscriber.subscribe(&topic, QoS::AtMostOnce).await.unwrap();
    wait_for_suback(&mut events).await;
    tokio::time::timeout(Duration::from_secs(5), async {
        while !bridge.status().connected {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("target bridge did not reconnect");

    bridge.offer_publish_with_retain(KEY, &topic, Bytes::from_static(b"online"), false);
    let delivered = next_publish(&mut events).await;
    assert_eq!(delivered.topic, topic);
    assert_eq!(delivered.payload.as_ref(), b"online");
    tokio::time::timeout(Duration::from_secs(5), async {
        while bridge.status().successful_messages != 1 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("target success counter did not settle");
    assert_eq!(bridge.status().dropped_messages, 1);

    bridge.stop().await;
    broker.abort();
}

/// Counts how many times the bridge's client ID connects to the target.
struct BridgeConnections(std::sync::Arc<std::sync::atomic::AtomicUsize>, &'static str);

#[async_trait::async_trait]
impl rmqtt::hook::Handler for BridgeConnections {
    async fn hook(
        &self,
        param: &rmqtt::hook::Parameter,
        acc: Option<rmqtt::hook::HookResult>,
    ) -> rmqtt::hook::ReturnType {
        if let rmqtt::hook::Parameter::ClientConnected(session) = param
            && &*session.id.client_id == self.1
        {
            self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
        (true, acc)
    }
}

/// Forward a maximum-sized accepted neighbors JSON message, then a small
/// status message, through the real rumqttc encoder to a local target.
async fn large_neighbors_case(json_publish_max_bytes: usize) {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let port = {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        listener.local_addr().unwrap().port()
    };
    let context = ServerContext::new().build().await;
    MemoryRetainStorage::new(context.clone()).install().await;
    let connections = std::sync::Arc::new(AtomicUsize::new(0));
    let register = context.extends.hook_mgr().register();
    register
        .add(
            rmqtt::hook::Type::ClientConnected,
            Box::new(BridgeConnections(
                connections.clone(),
                "target-large-bridge",
            )),
        )
        .await;
    register.start().await;
    let listener = Builder::new()
        .name("target-large/tcp")
        .laddr((Ipv4Addr::LOCALHOST, port).into())
        .allow_anonymous(true)
        .bind()
        .unwrap()
        .tcp()
        .unwrap();
    let broker = tokio::spawn(MqttServer::new(context).listener(listener).build().run());

    let mut options = MqttOptions::new("target-large-sub", Ipv4Addr::LOCALHOST.to_string(), port);
    options.set_max_packet_size(1 << 20, 1 << 20);
    let (subscriber, mut events) = AsyncClient::new(options, 10);
    subscriber
        .subscribe("meshcore/#", QoS::AtMostOnce)
        .await
        .unwrap();
    wait_for_suback(&mut events).await;

    let bridge = TargetBridge::start(
        TargetMqttConfig {
            enabled: true,
            url: format!("mqtt://127.0.0.1:{port}"),
            reconnect_period_ms: 50,
            connect_timeout_ms: 1_000,
            ..Default::default()
        },
        "target-large-bridge".into(),
        meshcore_mqtt_broker::mqtt::policy::max_accepted_payload_bytes(json_publish_max_bytes),
    )
    .unwrap()
    .unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        while !bridge.status().connected {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("target bridge did not connect");

    // A valid neighbors JSON document of exactly the largest accepted size.
    let limit = json_publish_max_bytes.max(10_240);
    let head = format!(r#"{{"origin_id":"{KEY}","neighbors":[],"pad":""#);
    let mut json = head.into_bytes();
    json.resize(limit - 2, b'x');
    json.extend_from_slice(b"\"}");
    assert_eq!(json.len(), limit);
    serde_json::from_slice::<serde_json::Value>(&json).unwrap();

    let neighbors_topic = format!("meshcore/STO/{KEY}/neighbors");
    let status_topic = format!("meshcore/STO/{KEY}/status");
    bridge.offer_publish_with_retain(KEY, &neighbors_topic, Bytes::from(json.clone()), false);
    bridge.offer_publish_with_retain(KEY, &status_topic, Bytes::from_static(b"{}"), false);

    let first = next_publish(&mut events).await;
    let second = next_publish(&mut events).await;
    assert_eq!(first.topic, neighbors_topic);
    assert_eq!(first.payload.as_ref(), json.as_slice());
    assert!(!first.retain);
    assert_eq!(
        (second.topic.as_str(), second.payload.as_ref()),
        (status_topic.as_str(), b"{}".as_slice())
    );
    tokio::time::timeout(Duration::from_secs(5), async {
        while bridge.status().successful_messages != 2 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("target success counter did not settle");
    assert_eq!(bridge.status().dropped_messages, 0);
    assert!(bridge.status().connected);
    assert_eq!(connections.load(Ordering::SeqCst), 1, "bridge reconnected");

    bridge.stop().await;
    broker.abort();
}

#[tokio::test]
async fn target_bridge_forwards_a_maximum_neighbors_message_on_one_connection() {
    large_neighbors_case(8_192).await;
}

#[tokio::test]
async fn target_bridge_forwards_payloads_up_to_a_raised_json_limit() {
    large_neighbors_case(65_536).await;
}
