use async_trait::async_trait;
use base64::Engine;
use bytes::Bytes;
use ed25519_dalek::{Signer, SigningKey};
use futures_util::{FutureExt, SinkExt, StreamExt};
use meshcore_mqtt_broker::config::{
    Config, MAX_SUBSCRIPTIONS_PER_SESSION, MAX_TOPIC_LEVELS, MeshcoreIoConfig,
};
use meshcore_mqtt_broker::meshcore_io::{
    MeshcoreIoRuntime, MeshcorePoster, PosterResult, UploadJob,
};
use meshcore_mqtt_broker::mqtt::broker::{
    BROKER_HEARTBEAT_INTERVAL, HeartbeatPublisher, MemoryRetainStorage, MeshcoreHandler,
    ObserverRegistry, PolicyRouter,
};
use meshcore_mqtt_broker::target_mqtt::{TargetBridge, TargetError, TargetSink};
use rmqtt::context::ServerContext;
use rmqtt::hook::Handler;
use rmqtt::net::Builder;
use rmqtt::server::MqttServer;
use rmqtt::shared::DefaultShared;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener};
use std::sync::Arc;
use std::sync::Mutex as StdMutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tokio::task::JoinHandle;
use tokio::time::{sleep, timeout};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async};

type Socket = WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>;

// Parallel integration tests must not recycle a probed ephemeral port before
// RMQTT has bound it. Serialize the probe-to-bind window across test brokers.
static TEST_BROKER_BIND: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

struct Broker {
    port: u16,
    scx: ServerContext,
    handler: MeshcoreHandler,
    task: JoinHandle<rmqtt::net::Result<()>>,
    heartbeat_task: Option<JoinHandle<()>>,
    _registration: Box<dyn rmqtt::hook::Register>,
    /// Runtime-generated subscriber password shared by every account in this
    /// broker's configuration. Each test broker gets a unique value so
    /// parallel tests stay independent and no credential is hard-coded.
    password: String,
}

impl Broker {
    fn spawn_heartbeat(&mut self, interval: Duration) {
        self.heartbeat_task =
            Some(HeartbeatPublisher::with_interval(self.scx.clone(), interval).spawn_task());
    }
}

impl Drop for Broker {
    fn drop(&mut self) {
        self.task.abort();
        if let Some(task) = self.heartbeat_task.take() {
            task.abort();
        }
    }
}

async fn start_broker() -> Broker {
    start_broker_with_heartbeat(Some(BROKER_HEARTBEAT_INTERVAL)).await
}

async fn start_broker_with_heartbeat(heartbeat_interval: Option<Duration>) -> Broker {
    start_broker_with_integrations(heartbeat_interval, None, None).await
}

async fn start_broker_with_integrations(
    heartbeat_interval: Option<Duration>,
    target: Option<TargetBridge>,
    meshcore_io: Option<MeshcoreIoRuntime>,
) -> Broker {
    start_broker_inner(heartbeat_interval, target, meshcore_io, None, 4096).await
}

async fn start_broker_inner(
    heartbeat_interval: Option<Duration>,
    target: Option<TargetBridge>,
    meshcore_io: Option<MeshcoreIoRuntime>,
    mqueue_len: Option<usize>,
    max_sessions: usize,
) -> Broker {
    start_configured(
        heartbeat_interval,
        target,
        meshcore_io,
        mqueue_len,
        max_sessions,
        Default::default(),
    )
    .await
}

async fn start_configured(
    heartbeat_interval: Option<Duration>,
    target: Option<TargetBridge>,
    meshcore_io: Option<MeshcoreIoRuntime>,
    mqueue_len: Option<usize>,
    max_sessions: usize,
    ingress: meshcore_mqtt_broker::config::IngressConfig,
) -> Broker {
    start_listener(
        heartbeat_interval,
        target,
        meshcore_io,
        mqueue_len,
        max_sessions,
        ingress,
        false,
    )
    .await
}

async fn start_listener(
    heartbeat_interval: Option<Duration>,
    target: Option<TargetBridge>,
    meshcore_io: Option<MeshcoreIoRuntime>,
    mqueue_len: Option<usize>,
    max_sessions: usize,
    ingress: meshcore_mqtt_broker::config::IngressConfig,
    proxy: bool,
) -> Broker {
    let bind_guard = TEST_BROKER_BIND.lock().await;
    let port = {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        listener.local_addr().unwrap().port()
    };
    let mut subscribers = Config::load("tests/fixtures/subscriber-policies.yaml")
        .unwrap()
        .subscribers;
    // Override every fixture password with a unique runtime value. The
    // fixture keeps placeholder passwords for shape documentation only;
    // authentication here always uses the generated per-broker secret.
    let password = format!("t-{}", uuid::Uuid::new_v4());
    for subscriber in subscribers.values_mut() {
        subscriber.password = password.clone();
    }
    let config = Arc::new(Config {
        listener: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port),
        trusted_proxies: Vec::new(),
        ws_max_payload_bytes: 65_536,
        json_publish_max_bytes: 8_192,
        broker_name: "integration".into(),
        stats_log: false,
        log_level: "info".into(),
        expected_audience: "integration".into(),
        token_max_age_seconds: 0,
        require_exp: false,
        ingress,
        max_iat_ahead_seconds: 0,
        token_max_lifetime_seconds: 604_800,
        subscribers,
        allowed_iata: HashSet::from(["GOT".into(), "MMX".into(), "STO".into()]),
        secondary_iata: HashMap::from([("ARN".into(), "STO".into())]),
        allow_test_ingress: false,
        target_mqtt: Default::default(),
        meshcore_io: Default::default(),
        healthcheck: meshcore_mqtt_broker::config::HealthcheckConfig {
            url: "http://127.0.0.1:8883/status".into(),
            timeout_ms: 8_000,
        },
    });
    let scx = ServerContext::new().build().await;
    *scx.extends.shared_mut().await =
        Box::new(DefaultShared::new(Some(scx.clone())).with_max_sessions(max_sessions));
    let observers = ObserverRegistry::default();
    *scx.extends.router_mut().await = Box::new(PolicyRouter::new(
        scx.clone(),
        config.clone(),
        observers.clone(),
    ));
    MemoryRetainStorage::new(scx.clone()).install().await;
    let handler = MeshcoreHandler::new(config.clone(), scx.clone(), observers)
        .with_integrations(target, meshcore_io);
    let registration = handler.register().await;
    let heartbeat_task = heartbeat_interval
        .map(|interval| HeartbeatPublisher::with_interval(scx.clone(), interval).spawn_task());
    let mut builder = Builder::new()
        .name("integration/ws")
        .proxy_protocol(proxy)
        .laddr(config.listener)
        .allow_anonymous(false)
        .max_packet_size(config.ws_max_payload_bytes)
        .max_topic_levels(MAX_TOPIC_LEVELS)
        .max_subscriptions(MAX_SUBSCRIPTIONS_PER_SESSION)
        .message_expiry_interval(Duration::ZERO)
        .session_expiry_interval(Duration::from_secs(300))
        .max_session_expiry_interval(Duration::from_secs(300));
    if let Some(mqueue_len) = mqueue_len {
        builder = builder.max_mqueue_len(mqueue_len);
    }
    let listener = builder.bind().unwrap().ws().unwrap();
    drop(bind_guard);
    let task = tokio::spawn(
        MqttServer::new(scx.clone())
            .listener(listener)
            .build()
            .run(),
    );
    sleep(Duration::from_millis(30)).await;
    Broker {
        port,
        scx,
        handler,
        task,
        heartbeat_task,
        _registration: registration,
        password,
    }
}

#[derive(Default)]
struct RecordingTarget {
    connected: AtomicBool,
    writes: StdMutex<Vec<(String, Vec<u8>, bool)>>,
}

#[async_trait]
impl TargetSink for RecordingTarget {
    fn connected(&self) -> bool {
        self.connected.load(Ordering::Acquire)
    }

    async fn publish(&self, topic: &str, payload: Bytes, retain: bool) -> Result<(), TargetError> {
        self.writes
            .lock()
            .unwrap()
            .push((topic.into(), payload.to_vec(), retain));
        Ok(())
    }

    async fn stop(&self) {}
}

struct NoopPoster;

#[async_trait]
impl MeshcorePoster for NoopPoster {
    async fn post(&self, _job: &UploadJob) -> PosterResult {
        PosterResult::PermanentlyRejected("noop test poster".into())
    }
}

async fn websocket(port: u16) -> Socket {
    websocket_path(port, "/").await
}

async fn websocket_path(port: u16, path: &str) -> Socket {
    let mut request = format!("ws://127.0.0.1:{port}{path}")
        .into_client_request()
        .unwrap();
    request
        .headers_mut()
        .insert("Sec-WebSocket-Protocol", HeaderValue::from_static("mqtt"));
    let (socket, response) = connect_async(request).await.unwrap();
    assert_eq!(response.status(), 101);
    assert_eq!(response.headers()["Sec-WebSocket-Protocol"], "mqtt");
    socket
}

async fn connect(port: u16, client_id: &str, username: &str, password: &str) -> Socket {
    connect_path(port, "/", client_id, username, password).await
}

async fn connect_path(
    port: u16,
    path: &str,
    client_id: &str,
    username: &str,
    password: &str,
) -> Socket {
    let mut socket = websocket_path(port, path).await;
    socket
        .send(Message::Binary(
            mqtt_connect(client_id, username, password).into(),
        ))
        .await
        .unwrap();
    assert_eq!(read_packet(&mut socket).await, vec![0x20, 0x02, 0x00, 0x00]);
    socket
}

async fn subscribe(socket: &mut Socket, packet_id: u16, topic: &str) -> u8 {
    socket
        .send(Message::Binary(mqtt_subscribe(packet_id, topic).into()))
        .await
        .unwrap();
    let packet = read_packet(socket).await;
    assert_eq!(packet[0], 0x90);
    *packet.last().unwrap()
}

async fn publish(socket: &mut Socket, topic: &str, payload: &[u8]) {
    publish_with_retain(socket, topic, payload, false).await;
}

async fn publish_with_retain(socket: &mut Socket, topic: &str, payload: &[u8], retain: bool) {
    socket
        .send(Message::Binary(mqtt_publish(topic, payload, retain).into()))
        .await
        .unwrap();
}

async fn read_packet(socket: &mut Socket) -> Vec<u8> {
    loop {
        let message = timeout(Duration::from_secs(2), socket.next())
            .await
            .expect("timed out waiting for MQTT packet")
            .expect("WebSocket closed")
            .expect("WebSocket error");
        if let Message::Binary(bytes) = message {
            return bytes.to_vec();
        }
    }
}

async fn assert_no_packet(socket: &mut Socket) {
    assert!(
        timeout(Duration::from_millis(150), socket.next())
            .await
            .is_err()
    );
}

fn decode_publish(packet: &[u8]) -> (String, Vec<u8>) {
    assert_eq!(packet[0] & 0xf0, 0x30);
    let qos = (packet[0] >> 1) & 0x03;
    let (remaining, offset) = decode_remaining(&packet[1..]);
    let body = &packet[1 + offset..1 + offset + remaining];
    let topic_len = u16::from_be_bytes([body[0], body[1]]) as usize;
    let topic = String::from_utf8(body[2..2 + topic_len].to_vec()).unwrap();
    let mut cursor = 2 + topic_len;
    if qos > 0 {
        cursor += 2; // packet identifier
    }
    (topic, body[cursor..].to_vec())
}

async fn read_puback(socket: &mut Socket, packet_id: u16) {
    let packet = read_packet(socket).await;
    assert_eq!(packet[0], 0x40, "expected PUBACK");
    assert_eq!(packet[1], 2, "PUBACK must carry a two-byte packet id");
    assert_eq!(&packet[2..], &packet_id.to_be_bytes());
}

fn mqtt_connect(client_id: &str, username: &str, password: &str) -> Vec<u8> {
    let mut body = vec![0, 4, b'M', b'Q', b'T', b'T', 4, 0xc2, 0, 30];
    put_utf8(&mut body, client_id);
    put_utf8(&mut body, username);
    put_bytes(&mut body, password.as_bytes());
    packet(0x10, body)
}

fn mqtt_connect_with_will(
    client_id: &str,
    username: &str,
    password: &str,
    will_topic: &str,
    will_payload: &[u8],
    retain: bool,
) -> Vec<u8> {
    let mut flags = 0xc6;
    if retain {
        flags |= 0x20;
    }
    let mut body = vec![0, 4, b'M', b'Q', b'T', b'T', 4, flags, 0, 30];
    put_utf8(&mut body, client_id);
    put_utf8(&mut body, will_topic);
    put_bytes(&mut body, will_payload);
    put_utf8(&mut body, username);
    put_bytes(&mut body, password.as_bytes());
    packet(0x10, body)
}

fn mqtt_subscribe(packet_id: u16, topic: &str) -> Vec<u8> {
    mqtt_subscribe_qos(packet_id, topic, 0)
}

fn mqtt_subscribe_qos(packet_id: u16, topic: &str, qos: u8) -> Vec<u8> {
    let mut body = packet_id.to_be_bytes().to_vec();
    put_utf8(&mut body, topic);
    body.push(qos);
    packet(0x82, body)
}

fn mqtt_publish(topic: &str, payload: &[u8], retain: bool) -> Vec<u8> {
    let mut body = Vec::new();
    put_utf8(&mut body, topic);
    body.extend_from_slice(payload);
    packet(if retain { 0x31 } else { 0x30 }, body)
}

fn mqtt_publish_qos1(packet_id: u16, topic: &str, payload: &[u8], retain: bool) -> Vec<u8> {
    let mut body = Vec::new();
    put_utf8(&mut body, topic);
    body.extend_from_slice(&packet_id.to_be_bytes());
    body.extend_from_slice(payload);
    packet(if retain { 0x33 } else { 0x32 }, body)
}

fn raw_connect_v5(client_id: &str, username: &str, password: &str) -> Vec<u8> {
    let mut body = b"\0\x04MQTT".to_vec();
    body.extend([5, 0xc2, 0, 30]);
    body.extend([5, 0x11, 0, 0, 0, 60]);
    for t in [client_id, username, password] {
        put_utf8(&mut body, t);
    }
    packet(0x10, body)
}

async fn observer_connect_v5(port: u16, client_id: &str, username: &str, token: &str) -> Socket {
    let mut socket = websocket_path(port, "/mqtt").await;
    socket
        .send(Message::Binary(
            raw_connect_v5(client_id, username, token).into(),
        ))
        .await
        .unwrap();
    let ack = read_packet(&mut socket).await;
    assert_eq!(ack[0], 0x20, "expected v5 CONNACK");
    assert_eq!(ack[3], 0x00, "v5 CONNACK must succeed");
    socket
}

async fn qos1_v5_with_retain(
    socket: &mut Socket,
    topic: &str,
    payload: &[u8],
    expiry: Option<u32>,
    retain: bool,
) -> u8 {
    let mut body = Vec::new();
    put_utf8(&mut body, topic);
    body.extend(7u16.to_be_bytes());
    if let Some(seconds) = expiry {
        body.extend([5, 0x02]);
        body.extend(seconds.to_be_bytes());
    } else {
        body.push(0);
    }
    body.extend_from_slice(payload);
    socket
        .send(Message::Binary(
            packet(if retain { 0x33 } else { 0x32 }, body).into(),
        ))
        .await
        .unwrap();
    let ack = read_packet(socket).await;
    assert_eq!(ack[0], 0x40);
    let (_, offset) = decode_remaining(&ack[1..]);
    let body = &ack[1 + offset..];
    assert_eq!(&body[..2], &7u16.to_be_bytes());
    body.get(2).copied().unwrap_or(0)
}

fn mqtt_publish_v5_qos0(topic: &str, payload: &[u8], retain: bool) -> Vec<u8> {
    let mut body = Vec::new();
    put_utf8(&mut body, topic);
    body.push(0x00); // no properties
    body.extend_from_slice(payload);
    packet(if retain { 0x31 } else { 0x30 }, body)
}

async fn publish_v5(socket: &mut Socket, topic: &str, payload: &[u8], retain: bool) {
    socket
        .send(Message::Binary(
            mqtt_publish_v5_qos0(topic, payload, retain).into(),
        ))
        .await
        .unwrap();
}

fn mqtt_connect_v5_with_will(
    client_id: &str,
    username: &str,
    password: &str,
    will_topic: &str,
    will_payload: &[u8],
    retain: bool,
) -> Vec<u8> {
    let mut flags = 0xc6;
    if retain {
        flags |= 0x20;
    }
    let mut body = vec![0, 4, b'M', b'Q', b'T', b'T', 5, flags, 0, 30];
    body.extend([5, 0x11, 0, 0, 0, 60]);
    put_utf8(&mut body, client_id);
    body.push(0x00); // empty will properties
    put_utf8(&mut body, will_topic);
    put_bytes(&mut body, will_payload);
    put_utf8(&mut body, username);
    put_bytes(&mut body, password.as_bytes());
    packet(0x10, body)
}

async fn puback(socket: &mut Socket, packet_id: u16) {
    socket
        .send(Message::Binary(
            vec![0x40, 0x02, (packet_id >> 8) as u8, packet_id as u8].into(),
        ))
        .await
        .unwrap();
}

/// A password that is guaranteed to differ from the broker's generated
/// subscriber password. Wrong-credential tests must use a runtime-derived
/// value rather than a hard-coded literal.
fn wrong_password(broker: &Broker) -> String {
    format!("{}-wrong", broker.password)
}

fn packet(header: u8, body: Vec<u8>) -> Vec<u8> {
    let mut result = vec![header];
    encode_remaining(body.len(), &mut result);
    result.extend(body);
    result
}

fn put_utf8(target: &mut Vec<u8>, value: &str) {
    put_bytes(target, value.as_bytes());
}

fn put_bytes(target: &mut Vec<u8>, value: &[u8]) {
    target.extend_from_slice(&(value.len() as u16).to_be_bytes());
    target.extend_from_slice(value);
}

fn encode_remaining(mut value: usize, target: &mut Vec<u8>) {
    loop {
        let mut byte = (value % 128) as u8;
        value /= 128;
        if value > 0 {
            byte |= 0x80;
        }
        target.push(byte);
        if value == 0 {
            break;
        }
    }
}

fn decode_remaining(bytes: &[u8]) -> (usize, usize) {
    let mut value = 0;
    let mut multiplier = 1;
    for (index, byte) in bytes.iter().copied().enumerate() {
        value += ((byte & 0x7f) as usize) * multiplier;
        if byte & 0x80 == 0 {
            return (value, index + 1);
        }
        multiplier *= 128;
    }
    panic!("invalid MQTT remaining length")
}

fn observer_identity() -> (String, String) {
    observer_with_seed(9)
}

fn observer_with_seed(seed: u8) -> (String, String) {
    let signing_key = SigningKey::from_bytes(&[seed; 32]);
    let public_key = hex::encode_upper(signing_key.verifying_key().to_bytes());
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let exp = now + 3600;
    let header = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .encode(br#"{"alg":"Ed25519","typ":"JWT"}"#);
    let payload = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(
        format!(r#"{{"publicKey":"{public_key}","iat":{now},"exp":{exp},"aud":"integration"}}"#)
            .as_bytes(),
    );
    let input = format!("{header}.{payload}");
    let signature = signing_key.sign(input.as_bytes());
    (
        public_key,
        format!("{input}.{}", hex::encode_upper(signature.to_bytes())),
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn accepted_and_denied_messages_match_role_and_iata_contracts() {
    let broker = start_broker().await;
    let (public_key, token) = observer_identity();
    let mut full = connect(broker.port, "full-client", "full", broker.password.as_str()).await;
    let mut limited = connect(
        broker.port,
        "limited-client",
        "limited",
        broker.password.as_str(),
    )
    .await;
    let mut observer = connect(
        broker.port,
        "observer-client",
        &format!("v1_{public_key}"),
        &token,
    )
    .await;
    assert_eq!(subscribe(&mut full, 1, "meshcore/#").await, 0);
    assert_eq!(subscribe(&mut limited, 1, "meshcore/#").await, 0);
    assert_eq!(
        subscribe(
            &mut observer,
            1,
            &format!("meshcore/STO/{public_key}/error")
        )
        .await,
        0
    );
    // Denials route through topic matching: the observer must also subscribe
    // to the error topic of the IATA it publishes under to see its codes.
    assert_eq!(
        subscribe(
            &mut observer,
            2,
            &format!("meshcore/ARN/{public_key}/error")
        )
        .await,
        0
    );

    let payload = format!(r#"{{"origin_id":"{public_key}","SNR":9,"raw":"kept"}}"#);
    publish(
        &mut observer,
        &format!("meshcore/sto/{public_key}/packets"),
        payload.as_bytes(),
    )
    .await;

    let (topic, full_payload) = decode_publish(&read_packet(&mut full).await);
    assert_eq!(topic, format!("meshcore/STO/{public_key}/packets"));
    assert_eq!(
        serde_json::from_slice::<Value>(&full_payload).unwrap()["SNR"],
        9
    );
    let (_, limited_payload) = decode_publish(&read_packet(&mut limited).await);
    let limited_payload: Value = serde_json::from_slice(&limited_payload).unwrap();
    assert!(limited_payload.get("SNR").is_none());
    assert_eq!(limited_payload["raw"], "kept");

    publish(
        &mut observer,
        &format!("meshcore/ARN/{public_key}/packets"),
        payload.as_bytes(),
    )
    .await;
    let (error_topic, error_payload) = decode_publish(&read_packet(&mut observer).await);
    assert_eq!(error_topic, format!("meshcore/ARN/{public_key}/error"));
    let error_json: Value = serde_json::from_slice(&error_payload).unwrap();
    assert_eq!(error_json["code"], "PUBLISH_SECONDARY_IATA");
    assert_eq!(error_json["iata"], "ARN");
    assert_eq!(
        error_json["topic"],
        format!("meshcore/ARN/{public_key}/packets")
    );
    // The `at` field must stay an ISO-8601 millisecond timestamp (TS `toISOString()`).
    let at = error_json["at"].as_str().expect("error carries at");
    assert_eq!(at.len(), 24, "unexpected at length: {at}");
    assert!(at.ends_with('Z'), "at must be UTC Zulu, got {at}");
    assert!(at[20..23].bytes().all(|b| b.is_ascii_digit()));
    assert_no_packet(&mut full).await;
    assert_no_packet(&mut limited).await;

    // A denial on a lowercase topic must carry the normalized IATA and a
    // canonical topic in its JSON payload (TypeScript denyPublish parity).
    publish(
        &mut observer,
        &format!("meshcore/sto/{public_key}/status"),
        br#"{"origin_id":"different"}"#,
    )
    .await;
    let (error_topic, error_payload) = decode_publish(&read_packet(&mut observer).await);
    assert_eq!(error_topic, format!("meshcore/STO/{public_key}/error"));
    let error_json: Value = serde_json::from_slice(&error_payload).unwrap();
    assert_eq!(error_json["code"], "PUBLISH_ORIGIN_MISMATCH");
    assert_eq!(error_json["iata"], "STO");
    assert_eq!(
        error_json["topic"],
        format!("meshcore/STO/{public_key}/status")
    );
    assert_no_packet(&mut full).await;
    assert_no_packet(&mut limited).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn last_wills_follow_acl_takeover_and_neighbor_retention_contracts() {
    let broker = start_broker().await;
    let (public_key, token) = observer_identity();
    let username = format!("v1_{public_key}");
    let mut admin = connect(broker.port, "will-admin", "admin", broker.password.as_str()).await;
    let error_topic = format!("meshcore/STO/{public_key}/error");
    assert_eq!(subscribe(&mut admin, 1, &error_topic).await, 0);

    let mut forbidden = websocket(broker.port).await;
    forbidden
        .send(Message::Binary(
            mqtt_connect_with_will(
                "forbidden-will",
                &username,
                &token,
                &error_topic,
                br#"{"forbidden":true}"#,
                true,
            )
            .into(),
        ))
        .await
        .unwrap();
    assert_eq!(
        read_packet(&mut forbidden).await,
        vec![0x20, 0x02, 0x00, 0x00]
    );
    forbidden.close(None).await.unwrap();
    let unexpected = timeout(Duration::from_millis(150), admin.next()).await;
    assert!(
        unexpected.is_err(),
        "unexpected admin frame: {unexpected:?}"
    );

    let neighbors_topic = format!("meshcore/STO/{public_key}/neighbors");
    assert_eq!(subscribe(&mut admin, 2, &neighbors_topic).await, 0);
    let payload = format!(r#"{{"origin_id":"{public_key}"}}"#);

    let mut replaced = websocket(broker.port).await;
    replaced
        .send(Message::Binary(
            mqtt_connect_with_will(
                "replaced-will",
                &username,
                &token,
                &neighbors_topic,
                payload.as_bytes(),
                true,
            )
            .into(),
        ))
        .await
        .unwrap();
    assert_eq!(
        read_packet(&mut replaced).await,
        vec![0x20, 0x02, 0x00, 0x00]
    );
    let mut replacement = connect(broker.port, "replacement-owner", &username, &token).await;
    assert_no_packet(&mut admin).await;
    replacement.close(None).await.unwrap();

    let mut allowed = websocket(broker.port).await;
    allowed
        .send(Message::Binary(
            mqtt_connect_with_will(
                "allowed-will",
                &username,
                &token,
                &neighbors_topic,
                payload.as_bytes(),
                true,
            )
            .into(),
        ))
        .await
        .unwrap();
    assert_eq!(
        read_packet(&mut allowed).await,
        vec![0x20, 0x02, 0x00, 0x00]
    );
    allowed.close(None).await.unwrap();
    let (topic, delivered) = decode_publish(&read_packet(&mut admin).await);
    assert_eq!(topic, neighbors_topic);
    assert_eq!(delivered, payload.as_bytes());

    // Retained messages are disabled: no will replay for late subscribers.
    let mut late = connect(
        broker.port,
        "late-will-admin",
        "admin",
        broker.password.as_str(),
    )
    .await;
    assert_eq!(subscribe(&mut late, 1, &neighbors_topic).await, 0);
    assert_no_packet(&mut late).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn registered_offline_will_reaches_subscribers_and_integrations_after_online_status() {
    let sink = Arc::new(RecordingTarget::default());
    sink.connected.store(true, Ordering::Release);
    let target = TargetBridge::with_sink(sink.clone());
    let meshcore = MeshcoreIoRuntime::with_poster(
        MeshcoreIoConfig {
            enabled: true,
            ..Default::default()
        },
        Arc::new(NoopPoster),
        false,
    );
    let broker =
        start_broker_with_integrations(None, Some(target.clone()), Some(meshcore.clone())).await;
    let (public_key, token) = observer_identity();
    let username = format!("v1_{public_key}");
    let topic = format!("meshcore/STO/{public_key}/status");
    let mut admin = connect(
        broker.port,
        "stale-will-admin",
        "admin",
        broker.password.as_str(),
    )
    .await;
    assert_eq!(subscribe(&mut admin, 1, &topic).await, 0);
    let older = format!(
        r#"{{"origin_id":"{public_key}","status":"offline","timestamp":"2026-01-02T12:00:00+00:00"}}"#
    );
    let mut observer = websocket(broker.port).await;
    observer
        .send(Message::Binary(
            mqtt_connect_with_will(
                "status-owner",
                &username,
                &token,
                &topic,
                older.as_bytes(),
                true,
            )
            .into(),
        ))
        .await
        .unwrap();
    assert_eq!(
        read_packet(&mut observer).await,
        vec![0x20, 0x02, 0x00, 0x00]
    );
    let newer = format!(
        r#"{{"origin_id":"{public_key}","status":"online","timestamp":"2026-01-02T12:05:00+00:00"}}"#
    );
    // MessagePublish precedes ACL in RMQTT. Calling just that hook must
    // canonicalize, not offer work to either integration.
    let owner = session(&broker, "status-owner").await;
    let pre_acl: rmqtt::types::Publish = rmqtt::types::CodecPublish {
        topic: topic.to_ascii_lowercase().into(),
        payload: Bytes::copy_from_slice(newer.as_bytes()),
        qos: rmqtt::codec::types::QoS::AtMostOnce,
        retain: false,
        dup: false,
        packet_id: None,
        properties: None,
    }
    .into();
    let (_, transformed) = broker
        .handler
        .hook(
            &rmqtt::hook::Parameter::MessagePublish(
                Some(&owner),
                rmqtt::types::From::from_custom(owner.id.clone()),
                &pre_acl,
            ),
            None,
        )
        .await;
    assert!(matches!(
        transformed,
        Some(rmqtt::hook::HookResult::Publish(value)) if value.topic.as_bytes() == topic.as_bytes()
    ));
    assert_eq!(meshcore.stats().ingress_pending, 0);
    assert_eq!(target.status().successful_messages, 0);
    assert!(sink.writes.lock().unwrap().is_empty());

    publish(&mut observer, &topic, newer.as_bytes()).await;
    let (_, delivered) = decode_publish(&read_packet(&mut admin).await);
    assert_eq!(delivered, newer.as_bytes());
    for _ in 0..100 {
        if sink.writes.lock().unwrap().len() == 1 {
            break;
        }
        sleep(Duration::from_millis(2)).await;
    }
    assert_eq!(sink.writes.lock().unwrap().len(), 1);
    assert_eq!(meshcore.stats().ingress_pending, 1);
    observer.close(None).await.unwrap();
    assert_eq!(
        decode_publish(&read_packet(&mut admin).await),
        (topic.clone(), older.as_bytes().to_vec())
    );
    for _ in 0..100 {
        if sink.writes.lock().unwrap().len() == 2 {
            break;
        }
        sleep(Duration::from_millis(2)).await;
    }
    assert_eq!(
        sink.writes.lock().unwrap().as_slice(),
        &[
            (topic.clone(), newer.as_bytes().to_vec(), false),
            (topic.clone(), older.as_bytes().to_vec(), false),
        ]
    );
    assert_eq!(meshcore.stats().ingress_pending, 2);
    // Retained messages are disabled: no will replay for late subscribers.
    let mut late = connect(broker.port, "will-replay", "full", broker.password.as_str()).await;
    assert_eq!(subscribe(&mut late, 1, &topic).await, 0);
    assert_no_packet(&mut late).await;
    target.stop().await;
    meshcore.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn private_serial_routing_and_session_takeover_match_contract() {
    let broker = start_broker().await;
    let (public_key, token) = observer_identity();
    let mut full = connect(broker.port, "full-client", "full", broker.password.as_str()).await;
    let mut admin = connect(
        broker.port,
        "admin-client",
        "admin",
        broker.password.as_str(),
    )
    .await;
    let mut observer = connect(
        broker.port,
        "observer-old",
        &format!("v1_{public_key}"),
        &token,
    )
    .await;
    assert_eq!(subscribe(&mut full, 1, "meshcore/#").await, 0);
    assert_eq!(
        subscribe(
            &mut observer,
            1,
            &format!("meshcore/STO/{public_key}/serial/commands")
        )
        .await,
        0
    );

    publish(
        &mut admin,
        &format!("meshcore/STO/{public_key}/serial/commands"),
        b"command",
    )
    .await;
    let (topic, payload) = decode_publish(&read_packet(&mut observer).await);
    assert_eq!(topic, format!("meshcore/STO/{public_key}/serial/commands"));
    assert_eq!(payload, b"command");
    assert_no_packet(&mut full).await;

    let _new_observer = connect(
        broker.port,
        "observer-new",
        &format!("v1_{public_key}"),
        &token,
    )
    .await;
    let closed = timeout(Duration::from_secs(2), observer.next())
        .await
        .expect("old observer was not closed after takeover");
    assert!(
        closed.is_none()
            || closed.is_some_and(|message| message.is_err() || message.unwrap().is_close())
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn observer_subscribing_to_a_reserved_topic_is_disconnected() {
    let broker = start_broker().await;
    let (public_key, token) = observer_identity();
    let mut observer = connect(
        broker.port,
        "reserved-sub-observer",
        &format!("v1_{public_key}"),
        &token,
    )
    .await;
    // Observers may only subscribe to their own error and serial/commands
    // topics; anything else is denied and the legacy broker closed the socket.
    assert_eq!(
        subscribe(
            &mut observer,
            1,
            &format!("meshcore/STO/{public_key}/status")
        )
        .await,
        0x80 // MQTT 3.1.1 SUBACK failure
    );
    let closed = timeout(Duration::from_secs(2), observer.next())
        .await
        .expect("observer was not closed after a reserved-topic subscribe");
    assert!(
        closed.is_none()
            || closed.is_some_and(|message| message.is_err() || message.unwrap().is_close())
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mqtt_path_accepts_qos1_subscribe_and_publish() {
    let broker = start_broker().await;
    let (public_key, token) = observer_identity();

    // Beacon/Paho-style subscriber uses the /mqtt WebSocket path and asks for
    // a QoS 1 meshcore/# subscription.
    let mut subscriber = connect_path(
        broker.port,
        "/mqtt",
        "qos1-full",
        "full",
        broker.password.as_str(),
    )
    .await;
    subscriber
        .send(Message::Binary(
            mqtt_subscribe_qos(1, "meshcore/#", 1).into(),
        ))
        .await
        .unwrap();
    let suback = read_packet(&mut subscriber).await;
    assert_eq!(suback[0], 0x90, "expected SUBACK");
    assert_eq!(
        *suback.last().unwrap(),
        0x01,
        "QoS 1 request must grant QoS 1"
    );

    // The observer connects over /mqtt and publishes a QoS 1 status, which
    // must be acknowledged with a PUBACK.
    let mut observer = connect_path(
        broker.port,
        "/mqtt",
        "qos1-observer",
        &format!("v1_{public_key}"),
        &token,
    )
    .await;
    let status_topic = format!("meshcore/STO/{public_key}/status");
    let status = format!(r#"{{"origin_id":"{public_key}","SNR":7}}"#);
    observer
        .send(Message::Binary(
            mqtt_publish_qos1(2, &status_topic, status.as_bytes(), false).into(),
        ))
        .await
        .unwrap();
    read_puback(&mut observer, 2).await;

    let (topic, payload) = decode_publish(&read_packet(&mut subscriber).await);
    assert_eq!(topic, status_topic);
    assert_eq!(serde_json::from_slice::<Value>(&payload).unwrap()["SNR"], 7);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn legacy_wire_matrix_covers_auth_qos0_denial_and_reconnect() {
    let broker = start_broker().await;
    let (public_key, token) = observer_identity();
    let username = format!("v1_{public_key}");
    let matrix: Value = serde_json::from_str(include_str!("fixtures/legacy-wire-matrix.json"))
        .expect("legacy wire matrix must be valid JSON");
    let case = |id: &str| {
        matrix["cases"]
            .as_array()
            .expect("matrix cases must be an array")
            .iter()
            .find(|case| case["id"] == id)
            .unwrap_or_else(|| panic!("missing legacy wire case {id}"))
    };

    let mut rejected = websocket_path(broker.port, "/mqtt").await;
    rejected
        .send(Message::Binary(
            mqtt_connect("bad-auth", &username, &format!("{token}-invalid")).into(),
        ))
        .await
        .unwrap();
    assert_eq!(
        read_packet(&mut rejected).await,
        hex::decode(
            case("mqtt311-invalid-observer-auth")["connackHex"]
                .as_str()
                .expect("CONNACK fixture must be a string")
        )
        .expect("CONNACK fixture must be hexadecimal"),
        "legacy MQTT 3.1.1 auth denial is CONNACK return code 5"
    );

    let mut observer =
        connect_path(broker.port, "/mqtt", "matrix-observer", &username, &token).await;
    let error_topic = format!("meshcore/STO/{public_key}/error");
    assert_eq!(subscribe(&mut observer, 1, &error_topic).await, 0);

    let mut beacon = connect_path(
        broker.port,
        "/mqtt",
        "matrix-beacon",
        "full",
        broker.password.as_str(),
    )
    .await;
    beacon
        .send(Message::Binary(
            mqtt_subscribe_qos(1, "meshcore/#", 1).into(),
        ))
        .await
        .unwrap();
    assert_eq!(*read_packet(&mut beacon).await.last().unwrap(), 1);

    let fixtures = matrix["cases"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|case| case.get("publish"));
    for fixture in fixtures {
        let subtopic = fixture["subtopic"].as_str().unwrap();
        let payload = fixture["payloadTemplate"]
            .as_str()
            .unwrap()
            .replace("{publicKey}", &public_key);
        let retain = fixture["retain"].as_bool().unwrap();
        let topic = format!("meshcore/STO/{public_key}/{subtopic}");
        publish_with_retain(&mut observer, &topic, payload.as_bytes(), retain).await;
        let delivered = read_packet(&mut beacon).await;
        assert_eq!(delivered[0] & 0x06, 0, "QoS 0 publish changed QoS");
        assert_eq!(
            decode_publish(&delivered),
            (topic, payload.as_bytes().to_vec())
        );
    }
    assert_no_packet(&mut observer).await;

    publish(
        &mut observer,
        &format!("meshcore/STO/{public_key}/packets"),
        b"not-json",
    )
    .await;
    let (topic, payload) = decode_publish(&read_packet(&mut observer).await);
    assert_eq!(topic, error_topic);
    assert_eq!(
        serde_json::from_slice::<Value>(&payload).unwrap()["code"],
        case("observer-invalid-json-error")["errorCode"]
    );
    assert_no_packet(&mut beacon).await;

    beacon.close(None).await.unwrap();
    let mut reconnected = connect_path(
        broker.port,
        "/mqtt",
        "matrix-beacon-reconnected",
        "full",
        broker.password.as_str(),
    )
    .await;
    reconnected
        .send(Message::Binary(
            mqtt_subscribe_qos(2, "meshcore/#", 1).into(),
        ))
        .await
        .unwrap();
    assert_eq!(*read_packet(&mut reconnected).await.last().unwrap(), 1);
    // Retained messages are disabled: no replay for the reconnected beacon.
    assert_no_packet(&mut reconnected).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retained_neighbors_are_delivered_live_without_replay() {
    // Retained messages are disabled: publishes with RETAIN=1 are delivered
    // live only and never replayed to late subscribers.
    let broker = start_broker().await;
    let (public_key, token) = observer_identity();
    let mut observer = connect(
        broker.port,
        "retained-observer",
        &format!("v1_{public_key}"),
        &token,
    )
    .await;
    let neighbors_topic = format!("meshcore/STO/{public_key}/neighbors");
    let neighbors = format!(
        r#"{{"origin_id":"{public_key}","neighbors":[{{"id":"kept","SNR":9,"rssi":8,"score":7}}]}}"#,
    );
    // Live subscriber receives the live publish even though retain is dropped.
    let mut live = connect(
        broker.port,
        "retained-live",
        "full",
        broker.password.as_str(),
    )
    .await;
    assert_eq!(subscribe(&mut live, 1, &neighbors_topic).await, 0);
    publish_with_retain(&mut observer, &neighbors_topic, neighbors.as_bytes(), true).await;
    let live_packet = read_packet(&mut live).await;
    assert_eq!(live_packet[0] & 0x01, 0x00);
    let (_, live_payload) = decode_publish(&live_packet);
    assert_eq!(live_payload, neighbors.as_bytes());

    // Late subscriber receives nothing: no retained replay.
    let mut late = connect(
        broker.port,
        "retained-late",
        "full",
        broker.password.as_str(),
    )
    .await;
    assert_eq!(subscribe(&mut late, 1, &neighbors_topic).await, 0);
    assert_no_packet(&mut late).await;
    assert_eq!(broker.scx.extends.retain().await.count().await, 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn status_is_not_replayed_regardless_of_retain_flag() {
    let broker = start_broker().await;
    let (public_key, token) = observer_identity();
    let topic = format!("meshcore/STO/{public_key}/status");
    let mut observer = connect(
        broker.port,
        "retain-owner",
        &format!("v1_{public_key}"),
        &token,
    )
    .await;
    let first = format!(r#"{{"origin_id":"{public_key}","timestamp":"2026-01-01T00:00:00Z"}}"#);
    publish_with_retain(&mut observer, &topic, first.as_bytes(), true).await;
    sleep(Duration::from_millis(30)).await;
    let mut late = connect(broker.port, "retain-late", "full", broker.password.as_str()).await;
    assert_eq!(subscribe(&mut late, 1, &topic).await, 0);
    assert_no_packet(&mut late).await;

    // A normal update is also never stored for a new subscriber.
    publish_with_retain(&mut observer, &topic, first.as_bytes(), false).await;
    assert_eq!(
        decode_publish(&read_packet(&mut late).await).1,
        first.as_bytes()
    );
    sleep(Duration::from_millis(30)).await;
    let mut after_clear = connect(
        broker.port,
        "retain-cleared",
        "full",
        broker.password.as_str(),
    )
    .await;
    assert_eq!(subscribe(&mut after_clear, 1, &topic).await, 0);
    assert_no_packet(&mut after_clear).await;
    assert_eq!(broker.scx.extends.retain().await.count().await, 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn heartbeat_publishes_immediately_then_periodically_per_role() {
    let mut broker = start_broker_with_heartbeat(None).await;
    let mut full = connect(
        broker.port,
        "heartbeat-full",
        "full",
        broker.password.as_str(),
    )
    .await;
    let mut limited = connect(
        broker.port,
        "heartbeat-limited",
        "limited",
        broker.password.as_str(),
    )
    .await;
    let mut admin = connect(
        broker.port,
        "heartbeat-admin",
        "admin",
        broker.password.as_str(),
    )
    .await;
    for (index, socket) in [&mut full, &mut limited, &mut admin].iter_mut().enumerate() {
        assert_eq!(subscribe(socket, 1 + index as u16, "heartbeat/").await, 0);
        assert_no_packet(socket).await;
    }

    // Spawn the heartbeat after subscribing: the first publish must arrive
    // immediately, mirroring the legacy publish-at-start behavior.
    broker.spawn_heartbeat(Duration::from_millis(150));
    for socket in [&mut full, &mut limited, &mut admin] {
        let packet = read_packet(socket).await;
        assert_eq!(packet[0] & 0x01, 0x00);
        let (topic, payload) = decode_publish(&packet);
        assert_eq!(topic, "heartbeat/");
        assert_eq!(payload, "Hjärtat slår".as_bytes());
    }

    // The periodic republish reaches the same subscriptions.
    for socket in [&mut full, &mut limited, &mut admin] {
        let packet = read_packet(socket).await;
        let (topic, payload) = decode_publish(&packet);
        assert_eq!(topic, "heartbeat/");
        assert_eq!(payload, "Hjärtat slår".as_bytes());
    }

    // Observers cannot subscribe to the heartbeat topic at all.
    let (public_key, token) = observer_identity();
    let mut observer = connect(
        broker.port,
        "heartbeat-observer",
        &format!("v1_{public_key}"),
        &token,
    )
    .await;
    assert_ne!(subscribe(&mut observer, 1, "heartbeat/").await, 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn observer_status_is_forwarded_without_interpreting_device_timestamps() {
    let broker = start_broker().await;
    let (key, token) = observer_identity();
    let mut observer = connect(broker.port, "clock-observer", &format!("v1_{key}"), &token).await;
    let mut full = connect(broker.port, "clock-full", "full", broker.password.as_str()).await;
    let topic = format!("meshcore/STO/{key}/status");
    assert_eq!(subscribe(&mut full, 1, &topic).await, 0);
    for timestamp in [
        serde_json::json!("2026-01-02T00:00:00Z"),
        serde_json::json!("2026-01-01T00:00:00Z"),
        serde_json::json!(null),
        serde_json::json!("unrecognized"),
    ] {
        let payload = serde_json::json!({"origin_id":key,"timestamp":timestamp}).to_string();
        publish(&mut observer, &topic, payload.as_bytes()).await;
        assert_eq!(
            decode_publish(&read_packet(&mut full).await),
            (topic.clone(), payload.into_bytes())
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn real_observer_packet_and_public_polling_envelopes_pass_through_unchanged() {
    let sink = Arc::new(RecordingTarget::default());
    sink.connected.store(true, Ordering::Release);
    let target = TargetBridge::with_sink_and_public_extensions(sink.clone(), true);
    let broker = start_broker_with_integrations(None, Some(target.clone()), None).await;
    let (key, token) = observer_identity();
    let mut observer = connect(
        broker.port,
        "payload-observer",
        &format!("v1_{key}"),
        &token,
    )
    .await;
    let mut full = connect(
        broker.port,
        "payload-beacon",
        "full",
        broker.password.as_str(),
    )
    .await;
    assert_eq!(subscribe(&mut full, 1, "meshcore/#").await, 0);
    let base = format!("meshcore/STO/{key}");
    // OffbandMesh uses topic identity, Agessaman's polling protocol embeds
    // identity and application signatures. The broker leaves both intact.
    let packet = br#"{"origin":"observer","timestamp":"2026-01-02T03:04:05Z","type":"PACKET","direction":"rx","raw":"0200","SNR":"9.0","RSSI":"-90"}"#.to_vec();
    let mut expected = Vec::new();
    for (leaf, payload) in [
        ("packets", packet),
        ("polling", serde_json::json!({"origin_id":key,"v":2,"nodes":[],"sig":"application-owned"}).to_string().into_bytes()),
        ("telemetry", serde_json::json!({"origin_id":key,"v":2,"readings":[],"sig":"application-owned"}).to_string().into_bytes()),
        ("battery", serde_json::json!({"origin_id":key,"v":1,"readings":[]}).to_string().into_bytes()),
        ("pollkey", serde_json::json!({"origin_id":key,"v":1,"poll_key":"application-owned","sig":"application-owned"}).to_string().into_bytes()),
    ] {
        let topic = format!("{base}/{leaf}");
        publish(&mut observer, &topic, &payload).await;
        assert_eq!(decode_publish(&read_packet(&mut full).await), (topic.clone(), payload.clone()));
        expected.push((topic, payload, false));
    }
    for _ in 0..100 {
        if sink.writes.lock().unwrap().len() == expected.len() {
            break;
        }
        sleep(Duration::from_millis(2)).await;
    }
    assert_eq!(*sink.writes.lock().unwrap(), expected);
    target.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn publish_denials_route_to_the_iata_the_observer_used() {
    let broker = start_broker().await;
    let (public_key, token) = observer_identity();
    let mut observer = connect(
        broker.port,
        "denial-iata",
        &format!("v1_{public_key}"),
        &token,
    )
    .await;
    assert_eq!(
        subscribe(
            &mut observer,
            1,
            &format!("meshcore/STO/{public_key}/error")
        )
        .await,
        0
    );
    assert_eq!(
        subscribe(
            &mut observer,
            2,
            &format!("meshcore/XXX/{public_key}/error")
        )
        .await,
        0
    );

    // Invalid JSON on an allowed-IATA topic: the denial lands on the same
    // IATA error topic the observer used, not the XXX placeholder.
    publish(
        &mut observer,
        &format!("meshcore/STO/{public_key}/packets"),
        b"not-json",
    )
    .await;
    let (topic, payload) = decode_publish(&read_packet(&mut observer).await);
    assert_eq!(topic, format!("meshcore/STO/{public_key}/error"));
    assert_eq!(
        serde_json::from_slice::<Value>(&payload).unwrap()["code"],
        "PUBLISH_INVALID_JSON"
    );

    // A topic outside meshcore/ has no recoverable IATA: the denial falls
    // back to the XXX placeholder topic.
    publish(&mut observer, "other/topic", b"{}").await;
    let (topic, payload) = decode_publish(&read_packet(&mut observer).await);
    assert_eq!(topic, format!("meshcore/XXX/{public_key}/error"));
    assert_eq!(
        serde_json::from_slice::<Value>(&payload).unwrap()["code"],
        "PUBLISH_NOT_MESHCORE_TOPIC"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn error_notifications_route_through_subscriptions_with_role_visibility() {
    let broker = start_broker().await;
    let (public_key, token) = observer_identity();
    let mut admin = connect(
        broker.port,
        "notify-admin",
        "admin",
        broker.password.as_str(),
    )
    .await;
    let mut full = connect(broker.port, "notify-full", "full", broker.password.as_str()).await;
    let mut observer = connect(
        broker.port,
        "notify-observer",
        &format!("v1_{public_key}"),
        &token,
    )
    .await;
    assert_eq!(subscribe(&mut admin, 1, "meshcore/#").await, 0);
    assert_eq!(subscribe(&mut full, 1, "meshcore/#").await, 0);
    assert_eq!(
        subscribe(
            &mut observer,
            1,
            &format!("meshcore/STO/{public_key}/error")
        )
        .await,
        0
    );

    // A denied publish notifies the observer on its own error subscription
    // and admin meshcore/# subscribers; limited/full subscribers must not
    // see the private error payload.
    publish(
        &mut observer,
        &format!("meshcore/STO/{public_key}/packets"),
        b"not-json",
    )
    .await;
    for socket in [&mut observer, &mut admin] {
        let (topic, payload) = decode_publish(&read_packet(socket).await);
        assert_eq!(topic, format!("meshcore/STO/{public_key}/error"));
        assert_eq!(
            serde_json::from_slice::<Value>(&payload).unwrap()["code"],
            "PUBLISH_INVALID_JSON"
        );
    }
    assert_no_packet(&mut full).await;

    // A closing denial (publish under another key) still flushes the
    // notification to the socket before the connection is closed.
    publish(
        &mut observer,
        &format!("meshcore/STO/{}/packets", "0".repeat(64)),
        b"{}",
    )
    .await;
    let (topic, payload) = decode_publish(&read_packet(&mut observer).await);
    assert_eq!(topic, format!("meshcore/STO/{public_key}/error"));
    assert_eq!(
        serde_json::from_slice::<Value>(&payload).unwrap()["code"],
        "PUBLISH_KEY_MISMATCH"
    );
    let closed = timeout(Duration::from_secs(2), observer.next())
        .await
        .expect("observer was not closed after key-mismatch denial");
    assert!(
        closed.is_none()
            || closed.is_some_and(|message| message.is_err() || message.unwrap().is_close())
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retained_store_stays_empty_across_broker_restart() {
    // Retained messages are disabled: publishes are live-only and a fresh
    // broker trivially has an empty retained store.
    let broker = start_broker().await;
    let (key, token) = observer_identity();
    let topic = format!("meshcore/STO/{key}/neighbors");
    let mut observer = connect(broker.port, "ram-owner", &format!("v1_{key}"), &token).await;
    let payload = format!(r#"{{"origin_id":"{key}","neighbors":[]}}"#);
    publish_with_retain(&mut observer, &topic, payload.as_bytes(), true).await;
    sleep(Duration::from_millis(250)).await;
    let mut late = connect(broker.port, "ram-late", "full", broker.password.as_str()).await;
    assert_eq!(subscribe(&mut late, 1, &topic).await, 0);
    assert_no_packet(&mut late).await;

    drop(broker);
    let replacement = start_broker().await;
    let mut new_late = connect(
        replacement.port,
        "fresh-ram",
        "full",
        replacement.password.as_str(),
    )
    .await;
    assert_eq!(subscribe(&mut new_late, 1, &topic).await, 0);
    assert_no_packet(&mut new_late).await;
}

#[tokio::test]
async fn mqtt5_retained_publish_without_expiry_is_not_replayed() {
    // Retained messages are disabled: MQTT 5 publishes with RETAIN=1 are
    // delivered live only, nothing is stored, and there is nothing to expire.
    let broker = start_broker().await;
    let (key, token) = observer_identity();
    let mut socket =
        observer_connect_v5(broker.port, "expiry-owner", &format!("v1_{key}"), &token).await;
    let persistent = format!("meshcore/STO/{key}/status");
    let payload = format!(r#"{{"origin_id":"{key}"}}"#);
    assert_eq!(
        qos1_v5_with_retain(&mut socket, &persistent, payload.as_bytes(), None, true).await,
        0
    );
    assert_eq!(broker.scx.extends.retain().await.count().await, 0);
    let mut subscriber =
        connect(broker.port, "expiry-late", "full", broker.password.as_str()).await;
    assert_eq!(subscribe(&mut subscriber, 1, &persistent).await, 0);
    assert_no_packet(&mut subscriber).await;
}

#[tokio::test]
async fn mqtt5_retained_publish_with_expiry_is_not_replayed() {
    // Retained messages are disabled: no replay, so no remaining-expiry
    // property is ever attached.
    let broker = start_broker().await;
    let (key, token) = observer_identity();
    let mut publisher = observer_connect_v5(
        broker.port,
        "remaining-expiry-owner",
        &format!("v1_{key}"),
        &token,
    )
    .await;
    let topic = format!("meshcore/STO/{key}/status");
    let payload = format!(r#"{{"origin_id":"{key}"}}"#);
    assert_eq!(
        qos1_v5_with_retain(&mut publisher, &topic, payload.as_bytes(), Some(20), true).await,
        0
    );
    let mut subscriber = persistent_connect(
        broker.port,
        "remaining-expiry-subscriber",
        "full",
        broker.password.as_str(),
        true,
        true,
        false,
    )
    .await;
    assert_eq!(
        protocol_subscribe(&mut subscriber, &topic, true, 0).await,
        0
    );
    assert_no_packet(&mut subscriber).await;
    assert_eq!(broker.scx.extends.retain().await.count().await, 0);
}

#[tokio::test]
async fn mqtt5_large_retained_publish_is_not_stored_and_empty_payload_is_denied() {
    // Retained messages are disabled: there is no quota to exhaust. Large
    // retained publishes are accepted live and store nothing.
    let broker = start_broker().await;
    let (key, token) = observer_identity();
    let username = format!("v1_{key}");
    let mut socket = observer_connect_v5(broker.port, "quota-owner", &username, &token).await;
    let topic = format!("meshcore/STO/{key}/telemetry/fill0000");
    let payload = format!(r#"{{"origin_id":"{key}","data":"{}"}}"#, "x".repeat(7800));
    assert_eq!(
        qos1_v5_with_retain(&mut socket, &topic, payload.as_bytes(), None, true).await,
        0
    );
    for retain in [false, true] {
        assert_eq!(
            qos1_v5_with_retain(&mut socket, &topic, b"", None, retain).await,
            0x87
        );
    }
    assert_eq!(broker.scx.extends.retain().await.count().await, 0);
}

#[tokio::test]
async fn observer_connect_rejects_nonzero_will_delay() {
    let broker = start_broker().await;
    let (key, token) = observer_identity();
    let username = format!("v1_{key}");
    let topic = format!("meshcore/STO/{key}/status");
    let payload = format!(r#"{{"origin_id":"{key}","status":"offline"}}"#);
    let mut body = vec![0, 4, b'M', b'Q', b'T', b'T', 5, 0xe6, 0, 30];
    body.extend([5, 0x11, 0, 0, 0, 60]);
    put_utf8(&mut body, "delayed-will");
    body.extend([5, 0x18, 0, 0, 0, 5]);
    put_utf8(&mut body, &topic);
    put_bytes(&mut body, payload.as_bytes());
    put_utf8(&mut body, &username);
    put_bytes(&mut body, token.as_bytes());
    let mut socket = websocket(broker.port).await;
    socket
        .send(Message::Binary(packet(0x10, body).into()))
        .await
        .unwrap();
    let ack = read_packet(&mut socket).await;
    assert_eq!(ack[0], 0x20);
    assert_eq!(ack[3], 0x87);
    assert_eq!(broker.handler.observer_count(), 0);
}

#[tokio::test]
async fn session_limit_counts_offline_sessions() {
    let broker = start_broker_inner(None, None, None, None, 1).await;
    let (key, token) = observer_identity();
    let username = format!("v1_{key}");
    let first = observer_connect_v5(broker.port, "capacity-first", &username, &token).await;
    drop(first);
    timeout(Duration::from_secs(2), async {
        loop {
            if broker
                .scx
                .extends
                .shared()
                .await
                .session_status("capacity-first")
                .await
                .is_some_and(|status| !status.online)
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("offline session should remain in the shared map");
    let mut second = websocket(broker.port).await;
    second
        .send(Message::Binary(
            mqtt_connect("capacity-second", &username, &token).into(),
        ))
        .await
        .unwrap();
    let ack = read_packet(&mut second).await;
    assert_eq!(ack, vec![0x20, 0x02, 0x00, 0x03]);
    let _resumed = observer_connect_v5(broker.port, "capacity-first", &username, &token).await;
}

#[tokio::test]
async fn session_mailbox_is_bounded_across_sender_clones() {
    use rmqtt::types::{Message as SessionMessage, Reason, SessionTx};
    let (tx, mut rx, mut kick_rx) = SessionTx::new(1);
    let mut accepted = 0;
    for _ in 0..10 {
        match tx
            .clone()
            .try_send(SessionMessage::Closed(Reason::from_static("test")))
        {
            Ok(()) => accepted += 1,
            Err(error) => {
                assert!(error.is_full());
                break;
            }
        }
    }
    assert!((1..=2).contains(&accepted));
    let (reply, _ack) = tokio::sync::oneshot::channel();
    let id = rmqtt::types::Id::from(0, "mailbox-test".into());
    assert!(
        tx.try_send(SessionMessage::Kick(reply, id, true, false))
            .is_ok()
    );
    assert!(matches!(
        kick_rx.next().await,
        Some(SessionMessage::Kick(..))
    ));
    for _ in 0..accepted {
        assert!(rx.next().await.is_some());
    }
    assert!(
        tx.try_send(SessionMessage::Closed(Reason::from_static("test")))
            .is_ok()
    );
}

async fn qos1_publish(socket: &mut Socket, topic: &str, data: &[u8], retain: bool) {
    socket
        .send(Message::Binary(
            mqtt_publish_qos1(7, topic, data, retain).into(),
        ))
        .await
        .unwrap();
    read_puback(socket, 7).await;
}

#[tokio::test]
async fn named_policies_scope_live_delivery_retained_replay_and_commands() {
    // Retained messages are disabled: live delivery and commands keep their
    // policy scope, but late subscribers receive no replay.
    let broker = start_broker_with_heartbeat(None).await;
    let (a, t) = observer_identity();
    let (b, u) = observer_with_seed(10);
    let mut obs = connect(broker.port, "observer-a", &format!("v1_{a}"), &t).await;
    let mut other = connect(broker.port, "observer-b", &format!("v1_{b}"), &u).await;
    let mut regional = connect(
        broker.port,
        "subscriber-r",
        "regional",
        broker.password.as_str(),
    )
    .await;
    let mut device = connect_path(
        broker.port,
        "/mqtt",
        "subscriber-d",
        "device",
        broker.password.as_str(),
    )
    .await;
    let mut writer = connect(
        broker.port,
        "subscriber-w",
        "writer",
        broker.password.as_str(),
    )
    .await;
    assert_eq!(subscribe(&mut writer, 1, "#").await, 0x80);
    for reader in [&mut regional, &mut device] {
        assert_eq!(subscribe(reader, 1, "#").await, 0);
    }
    assert_eq!(subscribe(&mut regional, 2, "$share/group/#").await, 0x80);
    let command = format!("meshcore/STO/{a}/serial/commands");
    let remote_cmd = format!("meshcore/GOT/{b}/serial/commands");
    let public = format!("meshcore/STO/{a}/packets");
    let remote = format!("meshcore/GOT/{b}/vendor/extension");
    let public_data = format!(r#"{{"origin_id":"{a}","RSSI":-40,"id":1}}"#);
    let remote_data = format!(r#"{{"origin_id":"{b}"}}"#);
    assert_eq!(subscribe(&mut obs, 1, &command).await, 0);
    assert_eq!(subscribe(&mut other, 1, &remote_cmd).await, 0);
    qos1_publish(
        &mut regional,
        &format!("meshcore/sto/{}/serial/commands", a.to_lowercase()),
        b"read",
        true,
    )
    .await;
    assert_eq!(
        decode_publish(&read_packet(&mut obs).await),
        (command.clone(), b"read".to_vec())
    );
    // A denied retained write cannot become a live command.
    publish_with_retain(&mut regional, &remote_cmd, b"denied", true).await;
    qos1_publish(&mut writer, &remote_cmd, b"sentinel", false).await;
    assert_eq!(
        decode_publish(&read_packet(&mut other).await),
        (remote_cmd.clone(), b"sentinel".to_vec())
    );
    qos1_publish(&mut other, &remote, remote_data.as_bytes(), true).await;
    let response = format!("meshcore/STO/{a}/serial/responses");
    qos1_publish(&mut obs, &response, b"a.b.c", false).await;
    qos1_publish(&mut obs, &public, public_data.as_bytes(), true).await;
    assert_eq!(
        decode_publish(&read_packet(&mut regional).await),
        (response, b"a.b.c".to_vec())
    );
    let (topic, payload) = decode_publish(&read_packet(&mut regional).await);
    assert_eq!(topic, public);
    assert_eq!(
        serde_json::from_slice::<Value>(&payload).unwrap(),
        serde_json::json!({"origin_id":a,"id":1})
    );
    assert_eq!(
        decode_publish(&read_packet(&mut device).await),
        (public.clone(), public_data.into_bytes())
    );
    // Late subscribers receive no retained replay.
    let mut replay = connect(broker.port, "replay", "regional", broker.password.as_str()).await;
    assert_eq!(subscribe(&mut replay, 1, "meshcore/#").await, 0);
    assert_no_packet(&mut replay).await;
    let mut admin = connect(
        broker.port,
        "replay-admin",
        "admin",
        broker.password.as_str(),
    )
    .await;
    assert_eq!(subscribe(&mut admin, 1, "#").await, 0);
    assert_no_packet(&mut admin).await;
    assert_eq!(broker.scx.extends.retain().await.count().await, 0);
}

fn local_publish(
    topic: &str,
    qos: rmqtt::codec::types::QoS,
    data: &'static [u8],
) -> rmqtt::types::Publish {
    rmqtt::types::CodecPublish {
        topic: topic.to_owned().into(),
        payload: Bytes::from_static(data),
        qos,
        retain: false,
        dup: false,
        packet_id: None,
        properties: None,
    }
    .into()
}

async fn session(broker: &Broker, client: &str) -> rmqtt::session::Session {
    broker
        .scx
        .extends
        .shared()
        .await
        .entry(rmqtt::types::Id::from(0, client.to_owned().into()))
        .session()
        .unwrap()
}

#[tokio::test]
async fn direct_delivery_drop_precedes_packet_id_and_inflight_registration() {
    use rmqtt::codec::types::QoS;
    use rmqtt::types::From;
    let broker = start_broker_with_heartbeat(None).await;
    let mut socket = connect(
        broker.port,
        "destination",
        "limited",
        broker.password.as_str(),
    )
    .await;
    assert_eq!(subscribe(&mut socket, 1, "#").await, 0);
    let dest = session(&broker, "destination").await;
    let entry = broker.scx.extends.shared().await.entry(dest.id.clone());
    let from = From::from_system(dest.id.clone());
    let base = format!("meshcore/STO/{}", observer_identity().0);
    for qos in [QoS::AtMostOnce, QoS::AtLeastOnce, QoS::ExactlyOnce] {
        for (sub, data) in [
            ("serial/commands", &b"private"[..]),
            ("neighbors", br#"{"neighbors":1}"#),
        ] {
            entry
                .publish(
                    from.clone(),
                    local_publish(&format!("{base}/{sub}"), qos, data),
                )
                .await
                .unwrap();
        }
    }
    entry
        .publish(
            from,
            local_publish("heartbeat/", QoS::AtLeastOnce, b"sentinel"),
        )
        .await
        .unwrap();
    let received = read_packet(&mut socket).await;
    assert_eq!(
        decode_publish(&received),
        ("heartbeat/".into(), b"sentinel".to_vec())
    );
    assert_eq!(wire_packet_id(&received), 1);
    assert_eq!(dest.out_inflight().read().await.len(), 1);
}

fn wire_packet_id(packet: &[u8]) -> u16 {
    let (_, n) = decode_remaining(&packet[1..]);
    let body = &packet[1 + n..];
    let i = 2 + usize::from(u16::from_be_bytes([body[0], body[1]]));
    u16::from_be_bytes([body[i], body[i + 1]])
}

async fn persistent_connect(
    port: u16,
    id: &str,
    user: &str,
    password: &str,
    v5: bool,
    clean: bool,
    present: bool,
) -> Socket {
    let mut s = websocket_path(port, if v5 { "/mqtt" } else { "/" }).await;
    let mut body = b"\0\x04MQTT".to_vec();
    body.extend([if v5 { 5 } else { 4 }, 0xc0 | (u8::from(clean) << 1), 0, 30]);
    if v5 {
        body.extend([5, 0x11, 0, 0, 0, 60]);
    }
    for t in [id, user, password] {
        put_utf8(&mut body, t);
    }
    s.send(Message::Binary(packet(0x10, body).into()))
        .await
        .unwrap();
    let ack = read_packet(&mut s).await;
    let (_, n) = decode_remaining(&ack[1..]);
    assert_eq!(ack[0], 0x20);
    assert_eq!(
        &ack[1 + n..3 + n],
        &[u8::from(present), 0],
        "{id}, {user}, v5={v5}, clean={clean}"
    );
    s
}

async fn protocol_subscribe(s: &mut Socket, filter: &str, v5: bool, qos: u8) -> u8 {
    let mut body = vec![0, 1];
    if v5 {
        body.push(0);
    }
    put_utf8(&mut body, filter);
    body.push(qos);
    s.send(Message::Binary(packet(0x82, body).into()))
        .await
        .unwrap();
    let ack = read_packet(s).await;
    assert_eq!(ack[0], 0x90);
    *ack.last().unwrap()
}

#[tokio::test]
async fn same_identity_resumes_and_cross_identity_discards_all_protocol_state() {
    use rmqtt::codec::types::QoS;
    use rmqtt::types::From;
    for v5 in [false, true] {
        let broker = start_broker_with_heartbeat(None).await;
        for (previous, next, clean) in [
            ("admin", "limited", false),
            ("limited", "regional", false),
            ("regional", "admin", true),
            ("limited", "admin", false),
        ] {
            let client = format!("{previous}-{next}");
            let mut first = persistent_connect(
                broker.port,
                &client,
                previous,
                broker.password.as_str(),
                v5,
                false,
                false,
            )
            .await;
            let name = format!("meshcore/STO/{}/vendor/extension", observer_identity().0);
            assert_eq!(protocol_subscribe(&mut first, &name, v5, 2).await, 2);
            let dest = session(&broker, &client).await;
            let from = From::from_system(dest.id.clone());
            let emit = |qos, bytes| {
                let from = from.clone();
                let name = name.clone();
                let scx = broker.scx.clone();
                async move {
                    scx.extends
                        .shared()
                        .await
                        .forwards(None, from, local_publish(&name, qos, bytes))
                        .await
                        .unwrap();
                }
            };
            emit(QoS::AtLeastOnce, b"unacked").await;
            let qos1 = read_packet(&mut first).await;
            assert_eq!(qos1[0], 0x32);
            emit(QoS::ExactlyOnce, b"await-pubrec").await;
            assert_eq!(read_packet(&mut first).await[0], 0x34);
            emit(QoS::ExactlyOnce, b"await-pubcomp").await;
            let id = wire_packet_id(&read_packet(&mut first).await).to_be_bytes();
            first
                .send(Message::Binary(vec![0x50, 2, id[0], id[1]].into()))
                .await
                .unwrap();
            assert_eq!(read_packet(&mut first).await[0], 0x62);
            drop(first);
            timeout(Duration::from_secs(2), async {
                while dest.connected().await.unwrap() {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .unwrap();
            emit(QoS::AtLeastOnce, b"offline").await;
            let mut resumed = persistent_connect(
                broker.port,
                &client,
                previous,
                broker.password.as_str(),
                v5,
                false,
                true,
            )
            .await;
            let mut headers = Vec::new();
            for _ in 0..4 {
                headers.push(read_packet(&mut resumed).await[0]);
            }
            headers.sort();
            assert_eq!(headers, [0x32, 0x3a, 0x3c, 0x62]);
            drop(resumed);
            let offline = session(&broker, &client).await;
            timeout(Duration::from_secs(2), async {
                while offline.connected().await.unwrap() {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .unwrap();
            emit(QoS::AtLeastOnce, b"old-queue").await;
            let mut replaced = persistent_connect(
                broker.port,
                &client,
                next,
                broker.password.as_str(),
                v5,
                clean,
                false,
            )
            .await;
            let new_session = session(&broker, &client).await;
            assert_eq!(
                new_session
                    .subscriptions()
                    .await
                    .unwrap()
                    .read()
                    .await
                    .len(),
                0
            );
            assert_eq!(new_session.out_inflight().read().await.len(), 0);
            emit(QoS::AtLeastOnce, b"old-subscription").await;
            assert_eq!(protocol_subscribe(&mut replaced, &name, v5, 0).await, 0);
            emit(QoS::AtMostOnce, b"sentinel").await;
            let data = read_packet(&mut replaced).await;
            assert_eq!(data[0], 0x30);
            assert!(data.ends_with(b"sentinel"));
        }
    }
}

#[tokio::test]
async fn mqtt5_will_retain_flag_is_ignored_even_with_rap() {
    let broker = start_broker_with_heartbeat(None).await;
    let (key, token) = observer_identity();
    let username = format!("v1_{key}");
    let topic = format!("meshcore/STO/{key}/status");
    let payload = format!(r#"{{"origin_id":"{key}","state":"offline"}}"#);
    let mut subscriber =
        observer_connect_v5(broker.port, "will-rap", "full", broker.password.as_str()).await;
    assert_eq!(
        protocol_subscribe(&mut subscriber, &topic, true, 0x08).await,
        0
    );
    for retain in [false, true] {
        let mut observer = websocket_path(broker.port, "/mqtt").await;
        observer
            .send(Message::Binary(
                mqtt_connect_v5_with_will(
                    if retain { "will-retain" } else { "will-plain" },
                    &username,
                    &token,
                    &topic,
                    payload.as_bytes(),
                    retain,
                )
                .into(),
            ))
            .await
            .unwrap();
        let ack = read_packet(&mut observer).await;
        assert_eq!(ack[0], 0x20);
        assert_eq!(ack[3], 0);
        drop(observer);
        let wire = read_packet(&mut subscriber).await;
        assert_eq!(wire[0], 0x30);
        let (actual, body) = decode_publish(&wire);
        assert_eq!(actual, topic);
        let (properties, offset) = decode_remaining(&body);
        assert_eq!(&body[properties + offset..], payload.as_bytes());
    }
    let mut late = observer_connect_v5(
        broker.port,
        "will-rap-late",
        "full",
        broker.password.as_str(),
    )
    .await;
    assert_eq!(protocol_subscribe(&mut late, &topic, true, 0x08).await, 0);
    assert_no_packet(&mut late).await;
}

#[tokio::test]
async fn mqtt5_qos2_publish_retain_flag_is_ignored_even_with_rap() {
    let broker = start_broker_with_heartbeat(None).await;
    let (key, token) = observer_identity();
    let topic = format!("meshcore/STO/{key}/status");
    let payload = format!(r#"{{"origin_id":"{key}"}}"#);
    let mut observer =
        observer_connect_v5(broker.port, "qos2-source", &format!("v1_{key}"), &token).await;
    let mut subscriber =
        observer_connect_v5(broker.port, "qos2-rap", "full", broker.password.as_str()).await;
    assert_eq!(
        protocol_subscribe(&mut subscriber, &topic, true, 0x0a).await,
        2
    );
    for (id, retain) in [(1u16, false), (2, true)] {
        let mut body = Vec::new();
        put_utf8(&mut body, &topic);
        body.extend(id.to_be_bytes());
        body.push(0); // no MQTT 5 properties
        body.extend_from_slice(payload.as_bytes());
        observer
            .send(Message::Binary(
                packet(if retain { 0x35 } else { 0x34 }, body).into(),
            ))
            .await
            .unwrap();
        let rec = read_packet(&mut observer).await;
        assert_eq!(rec[0], 0x50);
        let (_, offset) = decode_remaining(&rec[1..]);
        assert_eq!(&rec[1 + offset..3 + offset], &id.to_be_bytes());
        assert_eq!(rec.get(3 + offset).copied().unwrap_or(0), 0);
        observer
            .send(Message::Binary(
                packet(0x62, id.to_be_bytes().to_vec()).into(),
            ))
            .await
            .unwrap();
        let comp = read_packet(&mut observer).await;
        assert_eq!(comp[0], 0x70);
        let (_, offset) = decode_remaining(&comp[1..]);
        assert_eq!(&comp[1 + offset..3 + offset], &id.to_be_bytes());
        assert_eq!(comp.get(3 + offset).copied().unwrap_or(0), 0);

        let wire = read_packet(&mut subscriber).await;
        assert_eq!(wire[0], 0x34);
        let dest_id = wire_packet_id(&wire);
        let (actual, body) = decode_publish(&wire);
        assert_eq!(actual, topic);
        let (properties, offset) = decode_remaining(&body);
        assert_eq!(&body[properties + offset..], payload.as_bytes());
        subscriber
            .send(Message::Binary(
                packet(0x50, dest_id.to_be_bytes().to_vec()).into(),
            ))
            .await
            .unwrap();
        assert_eq!(read_packet(&mut subscriber).await[0], 0x62);
        subscriber
            .send(Message::Binary(
                packet(0x70, dest_id.to_be_bytes().to_vec()).into(),
            ))
            .await
            .unwrap();
    }
    assert_no_packet(&mut subscriber).await;
    let mut late =
        observer_connect_v5(broker.port, "qos2-late", "full", broker.password.as_str()).await;
    assert_eq!(protocol_subscribe(&mut late, &topic, true, 0x0a).await, 2);
    assert_no_packet(&mut late).await;
}

#[tokio::test]
async fn mqtt5_resume_honors_reduced_receive_maximum() {
    use rmqtt::codec::types::QoS;
    use rmqtt::types::From;
    let broker = start_broker_with_heartbeat(None).await;
    let name = "resume-credit";
    let topic = format!("meshcore/STO/{}/vendor/extension", observer_identity().0);
    let mut first = persistent_connect(
        broker.port,
        name,
        "full",
        broker.password.as_str(),
        true,
        false,
        false,
    )
    .await;
    assert_eq!(protocol_subscribe(&mut first, &topic, true, 1).await, 1);
    let dest = session(&broker, name).await;
    let mut ids = Vec::new();
    for _ in 0..3 {
        broker
            .scx
            .extends
            .shared()
            .await
            .forwards(
                None,
                From::from_system(dest.id.clone()),
                local_publish(&topic, QoS::AtLeastOnce, b"unacked"),
            )
            .await
            .unwrap();
        let data = read_packet(&mut first).await;
        assert_eq!(data[0], 0x32);
        ids.push(wire_packet_id(&data));
    }
    drop(first);
    timeout(Duration::from_secs(2), async {
        while dest.connected().await.unwrap() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    broker
        .scx
        .extends
        .shared()
        .await
        .forwards(
            None,
            From::from_system(dest.id.clone()),
            local_publish(&topic, QoS::AtLeastOnce, b"offline"),
        )
        .await
        .unwrap();
    let mut resumed = websocket_path(broker.port, "/mqtt").await;
    let mut body = b"\0\x04MQTT\x05\xc0\0\x1e".to_vec();
    body.extend([8, 0x11, 0, 0, 0, 60, 0x21, 0, 1]);
    for value in [name, "full", broker.password.as_str()] {
        put_utf8(&mut body, value);
    }
    resumed
        .send(Message::Binary(packet(0x10, body).into()))
        .await
        .unwrap();
    let ack = read_packet(&mut resumed).await;
    let (_, n) = decode_remaining(&ack[1..]);
    assert_eq!(&ack[1 + n..3 + n], &[1, 0]);
    for id in ids {
        let replay = read_packet(&mut resumed).await;
        assert_eq!(replay[0], 0x3a);
        assert_eq!(wire_packet_id(&replay), id);
        assert_no_packet(&mut resumed).await;
        puback(&mut resumed, id).await;
    }
    let offline = read_packet(&mut resumed).await;
    assert_eq!(offline[0], 0x32);
    assert!(offline.ends_with(b"offline"));
    puback(&mut resumed, wire_packet_id(&offline)).await;
}

#[tokio::test]
async fn stale_replay_callback_and_fanout_snapshot_cannot_enqueue_after_takeover() {
    use rmqtt::codec::types::QoS;
    use rmqtt::types::From;
    let mut broker = start_broker_with_heartbeat(None).await;
    let client = "replay-generation";
    let mut old = connect(broker.port, client, "full", broker.password.as_str()).await;
    assert_eq!(subscribe(&mut old, 1, "#").await, 0);
    let original = session(&broker, client).await;
    let scx = broker.scx.clone();
    let barrier = Arc::new(tokio::sync::Barrier::new(2));
    let callback = {
        let barrier = barrier.clone();
        tokio::spawn(async move {
            let from = From::from_system(original.id.clone());
            let p = local_publish("heartbeat/", QoS::AtLeastOnce, b"stale");
            let routes = scx
                .extends
                .router()
                .await
                .matches(original.id.clone(), &p.topic)
                .await
                .unwrap();
            let rels = routes.into_values().flatten().collect::<Vec<_>>();
            assert_eq!(rels.len(), 1);
            let entry = scx.extends.shared().await.entry(original.id.clone());
            barrier.wait().await;
            barrier.wait().await;
            assert!(entry.publish(from.clone(), p.clone()).await.is_err());
            assert!(
                scx.extends
                    .shared()
                    .await
                    .forwards_to(from, &p, rels, None)
                    .await
                    .is_err()
            );
        })
    };
    barrier.wait().await;
    let mut replacement = connect(broker.port, client, "limited", broker.password.as_str()).await;
    barrier.wait().await;
    callback.await.unwrap();
    assert_eq!(subscribe(&mut replacement, 1, "heartbeat/").await, 0);
    broker.spawn_heartbeat(Duration::from_secs(30));
    let (topic, payload) = decode_publish(&read_packet(&mut replacement).await);
    assert_eq!(topic, "heartbeat/");
    assert_ne!(payload, b"stale");
}

#[tokio::test]
async fn mqtt5_recipient_projection_strips_publisher_properties_on_live_and_replay() {
    let broker = start_broker_with_heartbeat(None).await;
    let (key, token) = observer_identity();
    let mut observer = websocket_path(broker.port, "/mqtt").await;
    let mut body = b"\0\x04MQTT\x05\xc2\0\x1e\0".to_vec();
    for field in ["v5-source", &format!("v1_{key}"), &token] {
        put_utf8(&mut body, field);
    }
    observer
        .send(Message::Binary(packet(0x10, body).into()))
        .await
        .unwrap();
    assert_eq!(read_packet(&mut observer).await[0], 0x20);
    let mut limited = persistent_connect(
        broker.port,
        "private-fields",
        "limited",
        broker.password.as_str(),
        true,
        true,
        false,
    )
    .await;
    let mut full = persistent_connect(
        broker.port,
        "full-fields",
        "full",
        broker.password.as_str(),
        true,
        true,
        false,
    )
    .await;
    let topic = format!("meshcore/STO/{key}/PACKETS");
    for socket in [&mut limited, &mut full] {
        // MQTT 5 subscription option bit 3 = Retain As Published.
        assert_eq!(protocol_subscribe(socket, "#", true, 0x08).await, 0);
    }
    let mut props = vec![2, 0, 0, 0, 60, 0x26]; // Message Expiry Interval and User Property
    put_utf8(&mut props, "annotation");
    put_utf8(&mut props, "private text");
    props.push(8);
    put_utf8(&mut props, "private/reply");
    props.push(9);
    put_bytes(&mut props, b"private correlation");
    let payload = format!(r#"{{"origin_id":"{key}","rSsI":-3,"RSSI":-2,"ok":true}}"#);
    let mut msg = vec![];
    put_utf8(&mut msg, &topic);
    encode_remaining(props.len(), &mut msg);
    msg.extend(props);
    msg.extend_from_slice(payload.as_bytes());
    observer
        .send(Message::Binary(packet(0x31, msg).into()))
        .await
        .unwrap();
    let full_pkt = read_packet(&mut full).await;
    assert_eq!(full_pkt[0] & 1, 0);
    let (_, body) = decode_publish(&full_pkt);
    let (n, i) = decode_remaining(&body);
    assert_eq!(&body[n + i..], payload.as_bytes());
    for name in [&b"annotation"[..], b"private/reply", b"private correlation"] {
        assert!(body[i..i + n].windows(name.len()).any(|w| w == name));
    }
    // Retained messages are disabled: live delivery keeps projection,
    // late subscribers receive nothing.
    let pkt = read_packet(&mut limited).await;
    assert_eq!(pkt[0] & 1, 0);
    let (actual, body) = decode_publish(&pkt);
    assert_eq!(actual, topic);
    assert_eq!(&body[..2], &[5, 2]);
    assert!((1..=60).contains(&u32::from_be_bytes(body[2..6].try_into().unwrap())));
    assert_eq!(
        serde_json::from_slice::<Value>(&body[6..]).unwrap(),
        serde_json::json!({"origin_id":key,"ok":true})
    );
    let mut replay = persistent_connect(
        broker.port,
        "v5-replay",
        "limited",
        broker.password.as_str(),
        true,
        true,
        false,
    )
    .await;
    assert_eq!(protocol_subscribe(&mut replay, &topic, true, 0).await, 0);
    assert_no_packet(&mut replay).await;
    let mut writer = persistent_connect(
        broker.port,
        "v5-writer",
        "writer",
        broker.password.as_str(),
        true,
        true,
        false,
    )
    .await;
    assert_eq!(protocol_subscribe(&mut writer, "#", true, 1).await, 0x87);
}

#[tokio::test]
async fn scoped_subscriber_wills_enforce_command_acl_before_retention() {
    let broker = start_broker_with_heartbeat(None).await;
    let key = observer_identity().0;
    let allowed = format!("meshcore/STO/{key}/serial/commands");
    let denied = format!("meshcore/GOT/{key}/serial/commands");
    let mut monitor = connect(
        broker.port,
        "will-monitor",
        "admin",
        broker.password.as_str(),
    )
    .await;
    assert_eq!(subscribe(&mut monitor, 1, "#").await, 0);
    for (id, user, topic) in [
        ("wrong-region", "regional", &denied),
        ("read-only", "limited", &allowed),
        ("command", "regional", &allowed),
    ] {
        let mut s = websocket(broker.port).await;
        s.send(Message::Binary(
            mqtt_connect_with_will(
                id,
                user,
                broker.password.as_str(),
                topic,
                id.as_bytes(),
                true,
            )
            .into(),
        ))
        .await
        .unwrap();
        assert_eq!(read_packet(&mut s).await, vec![0x20, 2, 0, 0]);
        let dest = session(&broker, id).await;
        drop(s);
        timeout(Duration::from_secs(2), async {
            while broker
                .scx
                .extends
                .shared()
                .await
                .entry(dest.id.clone())
                .id_same()
                == Some(true)
            {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
    }
    assert_eq!(
        decode_publish(&read_packet(&mut monitor).await),
        (allowed.clone(), b"command".to_vec())
    );
    // Retained messages are disabled: the live will was delivered above,
    // but nothing is stored for late subscribers.
    let values = broker
        .scx
        .extends
        .retain()
        .await
        .get(&"#".into())
        .await
        .unwrap();
    assert!(values.is_empty());
}

#[tokio::test]
async fn malformed_retained_projection_is_dropped_without_replay() {
    // Retained messages are disabled: live delivery still applies
    // recipient-specific projection, but nothing is replayed late.
    let broker = start_broker_with_heartbeat(None).await;
    let (key, token) = observer_identity();
    let mut obs = connect(broker.port, "shape-source", &format!("v1_{key}"), &token).await;
    let bad = format!("meshcore/STO/{key}/neighbors");
    let good = format!("meshcore/STO/{key}/status");
    let malformed = format!(r#"{{"origin_id":"{key}","Neighbors":42}}"#);
    let status = format!(r#"{{"origin_id":"{key}"}}"#);
    let mut limited = connect(
        broker.port,
        "shape-reader",
        "limited",
        broker.password.as_str(),
    )
    .await;
    assert_eq!(subscribe(&mut limited, 1, "#").await, 0);
    qos1_publish(&mut obs, &bad, malformed.as_bytes(), true).await;
    qos1_publish(&mut obs, &good, status.as_bytes(), true).await;
    // Live delivery: malformed neighbors are dropped for limited, status passes.
    assert_eq!(
        decode_publish(&read_packet(&mut limited).await),
        (good.clone(), status.into_bytes())
    );
    // Late subscriber receives nothing: no retained replay.
    let mut full = connect(
        broker.port,
        "shape-control",
        "full",
        broker.password.as_str(),
    )
    .await;
    assert_eq!(subscribe(&mut full, 1, "#").await, 0);
    assert_no_packet(&mut full).await;
    assert_eq!(broker.scx.extends.retain().await.count().await, 0);
}

async fn start_small_queue_broker() -> Broker {
    start_broker_inner(None, None, None, Some(2), 4096).await
}

async fn unsubscribe(socket: &mut Socket, packet_id: u16, topic: &str) {
    let mut body = packet_id.to_be_bytes().to_vec();
    put_utf8(&mut body, topic);
    socket
        .send(Message::Binary(packet(0xa2, body).into()))
        .await
        .unwrap();
    let ack = read_packet(socket).await;
    assert_eq!(ack[0], 0xb0, "expected UNSUBACK");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn topic_depth_and_subscription_limits_are_enforced() {
    use meshcore_mqtt_broker::config::MAX_SUBSCRIPTIONS_PER_SESSION;
    let broker = start_broker_with_heartbeat(None).await;
    // Filters sit under meshcore/ so they overlap the account's read grant;
    // a filter overlapping no grant is refused regardless of its depth.
    let depth = |n: usize| format!("meshcore/{}", vec!["d"; n - 1].join("/"));
    // A filter with exactly the permitted number of levels is accepted.
    let mut probe = connect(
        broker.port,
        "depth-client",
        "full",
        broker.password.as_str(),
    )
    .await;
    assert_eq!(subscribe(&mut probe, 1, &depth(32)).await, 0);
    // A filter exceeding the limit is rejected without closing the connection.
    assert_eq!(subscribe(&mut probe, 2, &depth(33)).await, 0x80);
    // A deeply nested malicious filter cannot crash the broker.
    assert_eq!(subscribe(&mut probe, 3, &depth(2000)).await, 0x80);
    assert_eq!(subscribe(&mut probe, 4, "meshcore/#").await, 0);

    // Exactly 256 bytes, mostly multi-byte characters, is accepted.
    let longest = format!("meshcore/x{}", "é".repeat(123));
    assert_eq!(longest.len(), 256);
    assert_eq!(subscribe(&mut probe, 5, &longest).await, 0);
    assert_eq!(subscribe(&mut probe, 6, &"x".repeat(257)).await, 0x80);
    // Topic depth is enforced on the publish path for both MQTT versions.
    // Every message below is an otherwise valid retained observer
    // publication; only the topic depth differs between the two cases.
    for v5 in [false, true] {
        let (public_key, token) = observer_identity();
        let mut observer = if v5 {
            observer_connect_v5(
                broker.port,
                "depth-obs-v5",
                &format!("v1_{public_key}"),
                &token,
            )
            .await
        } else {
            connect(
                broker.port,
                "depth-observer",
                &format!("v1_{public_key}"),
                &token,
            )
            .await
        };
        let accepted = format!("meshcore/STO/{public_key}/{}", vec!["x"; 29].join("/"));
        let rejected = format!("meshcore/STO/{public_key}/{}", vec!["x"; 30].join("/"));
        assert_eq!(meshcore_mqtt_broker::config::topic_levels(&accepted), 32);
        assert_eq!(meshcore_mqtt_broker::config::topic_levels(&rejected), 33);
        let payload = |id: u8| format!(r#"{{"origin_id":"{public_key}","id":{id}}}"#);
        let too_long = format!("meshcore/STO/{public_key}/{}", "x".repeat(179));
        assert_eq!(too_long.len(), 257);
        publish_observer(&mut observer, v5, &too_long, payload(0).as_bytes()).await;
        assert_no_packet(&mut probe).await;
        // Exactly 32 levels: accepted and delivered live, never retained.
        if v5 {
            publish_v5(&mut observer, &accepted, payload(1).as_bytes(), true).await;
        } else {
            qos1_publish(&mut observer, &accepted, payload(1).as_bytes(), true).await;
        }
        assert_eq!(
            decode_publish(&read_packet(&mut probe).await),
            (accepted.clone(), payload(1).into_bytes())
        );
        {
            use rmqtt::types::TopicFilter;
            let stored = broker
                .scx
                .extends
                .retain()
                .await
                .get(&TopicFilter::from(accepted.clone()))
                .await
                .unwrap();
            assert!(stored.is_empty(), "32-level publish must not be retained");
        }
        // Exactly 33 levels: rejected before routing or retention, with the
        // connection remaining usable afterwards.
        if v5 {
            publish_v5(&mut observer, &rejected, payload(2).as_bytes(), true).await;
        } else {
            publish_with_retain(&mut observer, &rejected, payload(2).as_bytes(), true).await;
        }
        assert_no_packet(&mut probe).await;
        {
            use rmqtt::types::TopicFilter;
            let stored = broker
                .scx
                .extends
                .retain()
                .await
                .get(&TopicFilter::from(rejected.clone()))
                .await
                .unwrap();
            assert!(stored.is_empty(), "33-level publish must not be retained");
        }
    }
    drop(probe);

    // Last Will depth is enforced for both MQTT versions. Each observer uses
    // its own identity so ownership takeover cannot interfere. Both wills
    // carry valid JSON payloads; only the topic depth differs.
    let mut watcher = connect(
        broker.port,
        "will-watcher",
        "full",
        broker.password.as_str(),
    )
    .await;
    assert_eq!(subscribe(&mut watcher, 1, "meshcore/#").await, 0);
    // Retained messages are disabled: no replay for late subscribers.
    assert_no_packet(&mut watcher).await;
    for v5 in [false, true] {
        let (key, tok) = observer_with_seed(if v5 { 21 } else { 20 });
        let username = format!("v1_{key}");
        let will_32 = format!("meshcore/STO/{key}/{}", vec!["w"; 29].join("/"));
        let will_33 = format!("meshcore/STO/{key}/{}", vec!["w"; 30].join("/"));
        assert_eq!(meshcore_mqtt_broker::config::topic_levels(&will_32), 32);
        assert_eq!(meshcore_mqtt_broker::config::topic_levels(&will_33), 33);
        let will_payload = format!(r#"{{"origin_id":"{key}","will":1}}"#);
        // Negative control first: a 33-level retained will is neither
        // routed nor retained.
        {
            let will_client = if v5 { "will-deep-v5" } else { "will-deep" };
            let mut will_conn = websocket_path(broker.port, if v5 { "/mqtt" } else { "/" }).await;
            let connect_packet = if v5 {
                mqtt_connect_v5_with_will(
                    will_client,
                    &username,
                    &tok,
                    &will_33,
                    will_payload.as_bytes(),
                    true,
                )
            } else {
                mqtt_connect_with_will(
                    will_client,
                    &username,
                    &tok,
                    &will_33,
                    will_payload.as_bytes(),
                    true,
                )
            };
            will_conn
                .send(Message::Binary(connect_packet.into()))
                .await
                .unwrap();
            let ack = read_packet(&mut will_conn).await;
            assert_eq!(ack[0], 0x20, "will connection must be accepted");
            if v5 {
                assert_eq!(ack[3], 0x00, "v5 will CONNACK must succeed");
            }
            drop(will_conn);
            // Wait until the disconnect has been processed, then give the
            // synchronous will handling a bounded window to run.
            timeout(Duration::from_secs(5), async {
                loop {
                    let gone = broker
                        .scx
                        .extends
                        .shared()
                        .await
                        .entry(rmqtt::types::Id::from(0, will_client.to_owned().into()))
                        .session()
                        .is_none_or(|s| {
                            s.connected()
                                .now_or_never()
                                .is_some_and(|r| !matches!(r, Ok(true)))
                        });
                    if gone {
                        break;
                    }
                    tokio::task::yield_now().await;
                }
            })
            .await
            .unwrap();
            tokio::time::sleep(Duration::from_millis(300)).await;
            assert_no_packet(&mut watcher).await;
            {
                use rmqtt::types::TopicFilter;
                let stored = broker
                    .scx
                    .extends
                    .retain()
                    .await
                    .get(&TopicFilter::from(will_33.clone()))
                    .await
                    .unwrap();
                assert!(stored.is_empty(), "33-level will must not be retained");
            }
        }
        // Positive control: an otherwise identical 32-level will is
        // published live on disconnect; nothing is retained.
        {
            let client = if v5 { "will-ok-v5" } else { "will-ok" };
            let mut will_conn = websocket_path(broker.port, if v5 { "/mqtt" } else { "/" }).await;
            let connect_packet = if v5 {
                mqtt_connect_v5_with_will(
                    client,
                    &username,
                    &tok,
                    &will_32,
                    will_payload.as_bytes(),
                    true,
                )
            } else {
                mqtt_connect_with_will(
                    client,
                    &username,
                    &tok,
                    &will_32,
                    will_payload.as_bytes(),
                    true,
                )
            };
            will_conn
                .send(Message::Binary(connect_packet.into()))
                .await
                .unwrap();
            let ack = read_packet(&mut will_conn).await;
            assert_eq!(ack[0], 0x20, "will connection must be accepted");
            drop(will_conn);
            // The live will delivery proves disconnect processing
            // (including will handling) has completed.
            assert_eq!(
                decode_publish(
                    &timeout(Duration::from_secs(5), read_packet(&mut watcher))
                        .await
                        .unwrap()
                ),
                (will_32.clone(), will_payload.clone().into_bytes())
            );
            {
                use rmqtt::types::TopicFilter;
                let stored = broker
                    .scx
                    .extends
                    .retain()
                    .await
                    .get(&TopicFilter::from(will_32.clone()))
                    .await
                    .unwrap();
                assert!(stored.is_empty(), "32-level will must not be retained");
            }
        }
    }

    // Subscription counts are enforced per unique filter.
    let mut cap = connect(broker.port, "cap-client", "full", broker.password.as_str()).await;
    for i in 0..MAX_SUBSCRIPTIONS_PER_SESSION {
        assert_eq!(
            subscribe(&mut cap, 1, &format!("meshcore/cap/{i}")).await,
            0,
            "subscription {i}"
        );
    }
    assert_eq!(subscribe(&mut cap, 2, "meshcore/cap/overflow").await, 0x80);
    // Resubscribing to an existing filter updates it without new capacity.
    assert_eq!(subscribe(&mut cap, 3, "meshcore/cap/0").await, 0);
    assert_eq!(subscribe(&mut cap, 4, "meshcore/cap/overflow").await, 0x80);
    // Unsubscribing releases capacity.
    unsubscribe(&mut cap, 5, "meshcore/cap/0").await;
    assert_eq!(subscribe(&mut cap, 6, "meshcore/cap/overflow").await, 0);
    drop(cap);

    // Persistent-session restoration keeps the count and the bound.
    let mut persistent = persistent_connect(
        broker.port,
        "persist-cap",
        "full",
        broker.password.as_str(),
        false,
        false,
        false,
    )
    .await;
    for i in 0..MAX_SUBSCRIPTIONS_PER_SESSION {
        assert_eq!(
            protocol_subscribe(&mut persistent, &format!("meshcore/restore/{i}"), false, 0).await,
            0,
            "restore subscription {i}"
        );
    }
    drop(persistent);
    let restored = session(&broker, "persist-cap").await;
    timeout(Duration::from_secs(2), async {
        while restored.connected().await.unwrap() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let mut resumed = persistent_connect(
        broker.port,
        "persist-cap",
        "full",
        broker.password.as_str(),
        false,
        false,
        true,
    )
    .await;
    // Restoration is applied asynchronously after CONNACK; wait for it.
    timeout(Duration::from_secs(5), async {
        loop {
            let len = session(&broker, "persist-cap")
                .await
                .subscriptions()
                .await
                .unwrap()
                .read()
                .await
                .len();
            if len == MAX_SUBSCRIPTIONS_PER_SESSION {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert_eq!(
        session(&broker, "persist-cap")
            .await
            .subscriptions()
            .await
            .unwrap()
            .read()
            .await
            .len(),
        MAX_SUBSCRIPTIONS_PER_SESSION
    );
    assert_eq!(
        protocol_subscribe(&mut resumed, "meshcore/restore/overflow", false, 0).await,
        0x80
    );
    // The broker remains responsive after every rejected request above.
    let (public_key, token) = observer_identity();
    let mut observer = connect(
        broker.port,
        "depth-responsive",
        &format!("v1_{public_key}"),
        &token,
    )
    .await;
    let live = format!("meshcore/STO/{public_key}/packets");
    let responsive = format!(r#"{{"origin_id":"{public_key}","id":2}}"#);
    publish(&mut observer, &live, responsive.as_bytes()).await;
    assert_eq!(decode_publish(&read_packet(&mut watcher).await).0, live);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn persistent_session_restoration_enforces_over_limit_state() {
    use rmqtt::types::{SubscriptionOptions, TopicFilter};
    let broker = start_broker_with_heartbeat(None).await;
    // Start a persistent session with valid subscriptions.
    let mut first = persistent_connect(
        broker.port,
        "restore-over",
        "full",
        broker.password.as_str(),
        false,
        false,
        false,
    )
    .await;
    for i in 0..3 {
        assert_eq!(
            protocol_subscribe(&mut first, &format!("meshcore/restore/{i}"), false, 0).await,
            0
        );
    }
    // Inject over-limit state directly, bypassing admission: a deep filter
    // (33 levels) plus enough extra valid filters to exceed 128 unique
    // subscriptions, planted both in the session map and in router relations
    // to simulate stale previous-generation state.
    let deep = vec!["z"; 33].join("/");
    let dest = session(&broker, "restore-over").await;
    let router = broker.scx.extends.router().await;
    router
        .add(&deep, dest.id.clone(), SubscriptionOptions::default())
        .await
        .unwrap();
    dest.subscriptions_extend(vec![(
        TopicFilter::from(deep.as_str()),
        SubscriptionOptions::default(),
    )])
    .await
    .unwrap();
    let mut injected = Vec::with_capacity(129);
    for i in 3..132 {
        let filter = format!("meshcore/restore/{i}");
        router
            .add(&filter, dest.id.clone(), SubscriptionOptions::default())
            .await
            .unwrap();
        injected.push((
            TopicFilter::from(filter.as_str()),
            SubscriptionOptions::default(),
        ));
    }
    dest.subscriptions_extend(injected).await.unwrap();
    assert_eq!(
        dest.subscriptions().await.unwrap().read().await.len(),
        3 + 1 + 129
    );
    // Disconnect without a clean session so the over-limit state is kept
    // for restoration, then reconnect the same identity.
    drop(first);
    timeout(Duration::from_secs(2), async {
        while session(&broker, "restore-over")
            .await
            .connected()
            .await
            .unwrap_or(false)
        {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let mut resumed = persistent_connect(
        broker.port,
        "restore-over",
        "full",
        broker.password.as_str(),
        false,
        false,
        true,
    )
    .await;
    // Wait until the restored subscription set is visible.
    timeout(Duration::from_secs(5), async {
        loop {
            let current = session(&broker, "restore-over").await;
            let subs = current.subscriptions().await.unwrap();
            let len = subs.read().await.len();
            if len == 128 {
                break;
            }
            // Restoration must converge at exactly the listener bound, never
            // above it; fail fast on any other stable outcome.
            assert!(
                len < 128,
                "restored {len} subscriptions, expected convergence at 128"
            );
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    // The deep filter is gone from both the session map and router
    // relations, and the total never exceeds the limit.
    let current = session(&broker, "restore-over").await;
    let filters = current
        .subscriptions()
        .await
        .unwrap()
        .to_topic_filters()
        .await;
    assert_eq!(filters.len(), 128);
    assert!(!filters.iter().any(|f: &rmqtt::types::TopicFilter| {
        <rmqtt::types::TopicFilter as AsRef<str>>::as_ref(f) == deep.as_str()
    }));
    let relations = broker
        .scx
        .extends
        .router()
        .await
        .query_subscriptions(&rmqtt::types::SubsSearchParams {
            _limit: usize::MAX,
            clientid: Some("restore-over".into()),
            ..Default::default()
        })
        .await;
    assert_eq!(
        relations.len(),
        128,
        "router relations must match restored subs"
    );
    assert!(!relations.iter().any(|r| topic_filter_str(&r.topic) == deep));
    // The final delivery gate stays active: the deep filter is still denied
    // at admission, while a held filter keeps working. Restoration may drop
    // any three of the 131 valid filters, so re-subscribe one it kept; a
    // fixed name such as restore/0 would be a 129th filter when dropped.
    let held = filters
        .iter()
        .map(|f: &rmqtt::types::TopicFilter| {
            <rmqtt::types::TopicFilter as AsRef<str>>::as_ref(f).to_owned()
        })
        .next()
        .expect("restoration keeps 128 filters");
    assert_eq!(
        protocol_subscribe(&mut resumed, &deep, false, 0).await,
        0x80
    );
    assert_eq!(protocol_subscribe(&mut resumed, &held, false, 0).await, 0);
    drop(resumed);
}

fn topic_filter_str(filter: &rmqtt::types::TopicFilter) -> &str {
    <rmqtt::types::TopicFilter as AsRef<str>>::as_ref(filter)
}

#[tokio::test]
async fn retained_store_drops_direct_injection_and_wire_publishes() {
    // Retained messages are disabled: direct store injection stores nothing
    // and late subscribers receive nothing.
    let broker = start_small_queue_broker().await;
    let (a, t) = observer_identity();
    let mut obs = connect(broker.port, "queue-obs", &format!("v1_{a}"), &t).await;
    let mut regional = connect(
        broker.port,
        "queue-regional",
        "regional",
        broker.password.as_str(),
    )
    .await;
    {
        use rmqtt::codec::types::QoS;
        use rmqtt::types::{CodecPublish, From, Retain};
        use rmqtt::types::{TopicFilter, TopicName};
        let injector = rmqtt::types::Id::from(0, "queue-injector".into());
        let topic = format!("meshcore/ABC/{a}/packets0");
        broker
            .scx
            .extends
            .retain()
            .await
            .set(
                &TopicName::from(topic.clone()),
                Retain {
                    msg_id: None,
                    from: From::from_custom(injector.clone()),
                    publish: CodecPublish {
                        dup: false,
                        retain: true,
                        qos: QoS::AtMostOnce,
                        topic: TopicName::from(topic.clone()),
                        packet_id: None,
                        payload: format!(r#"{{"origin_id":"{a}","n":0}}"#).into(),
                        properties: None,
                    }
                    .into(),
                },
                None,
            )
            .await
            .unwrap();
        let stored = broker
            .scx
            .extends
            .retain()
            .await
            .get(&TopicFilter::from(topic))
            .await
            .unwrap();
        assert!(stored.is_empty());
    }
    let packets = format!("meshcore/STO/{a}/packets");
    let packets_payload = format!(r#"{{"origin_id":"{a}","rssi":-40,"id":7}}"#);
    publish_with_retain(&mut obs, &packets, packets_payload.as_bytes(), true).await;
    assert_eq!(subscribe(&mut regional, 1, "#").await, 0);
    assert_no_packet(&mut regional).await;
    assert_eq!(broker.scx.extends.retain().await.count().await, 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn subscriber_command_case_wire_denies_mixed_case() {
    let broker = start_broker_with_heartbeat(None).await;
    let (a, t) = observer_identity();
    let (b, u) = observer_with_seed(11);
    let mut obs_a = connect(broker.port, "case-obs-a", &format!("v1_{a}"), &t).await;
    let mut obs_b = connect(broker.port, "case-obs-b", &format!("v1_{b}"), &u).await;
    assert_eq!(
        subscribe(&mut obs_a, 1, &format!("meshcore/STO/{a}/serial/commands")).await,
        0
    );
    assert_eq!(
        subscribe(&mut obs_b, 1, &format!("meshcore/GOT/{b}/serial/commands")).await,
        0
    );
    let mut admin = connect(broker.port, "case-admin", "admin", broker.password.as_str()).await;
    let mut regional = connect(
        broker.port,
        "case-regional",
        "regional",
        broker.password.as_str(),
    )
    .await;
    let mut full = connect(broker.port, "case-full", "full", broker.password.as_str()).await;
    // Mixed-case command subtopics are denied even for policy 1: the grant
    // is the canonical lowercase filter and ACL matching is case-sensitive.
    for topic in [
        format!("meshcore/STO/{a}/SERIAL/COMMANDS"),
        format!("meshcore/STO/{a}/Serial/Commands"),
    ] {
        publish(&mut admin, &topic, b"upper").await;
        publish(&mut regional, &topic, b"upper").await;
    }
    // Read-only policies cannot publish commands at all.
    publish(
        &mut full,
        &format!("meshcore/STO/{a}/serial/commands"),
        b"reader",
    )
    .await;
    // A regional policy cannot command outside its authorized IATA.
    publish(
        &mut regional,
        &format!("meshcore/GOT/{b}/serial/commands"),
        b"remote",
    )
    .await;
    assert_no_packet(&mut obs_a).await;
    assert_no_packet(&mut obs_b).await;
    // The canonical command still works, proving the connection is usable.
    publish(
        &mut admin,
        &format!("meshcore/STO/{a}/serial/commands"),
        b"canonical",
    )
    .await;
    assert_eq!(
        decode_publish(&read_packet(&mut obs_a).await),
        (
            format!("meshcore/STO/{a}/serial/commands"),
            b"canonical".to_vec()
        )
    );
    assert_no_packet(&mut obs_b).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn failed_authentication_cannot_remove_valid_session() {
    let broker = start_broker_with_heartbeat(None).await;
    let (public_key, token) = observer_identity();
    let mut victim = connect(broker.port, "victim", "full", broker.password.as_str()).await;
    assert_eq!(subscribe(&mut victim, 1, "meshcore/#").await, 0);
    // Same client ID, wrong password: CONNACK 5 and the socket closes.
    let mut attacker = websocket(broker.port).await;
    attacker
        .send(Message::Binary(
            mqtt_connect("victim", "full", &wrong_password(&broker)).into(),
        ))
        .await
        .unwrap();
    assert_eq!(
        read_packet(&mut attacker).await,
        vec![0x20, 0x02, 0x00, 0x05]
    );
    // A failed MQTT 5 handshake for the same client ID is equally isolated:
    // CONNACK Not Authorized (0x87) without touching the live session.
    let mut attacker_v5 = websocket(broker.port).await;
    let mut v5_body = b"\0\x04MQTT".to_vec();
    v5_body.extend([5, 0xc2, 0, 30]);
    v5_body.extend([5, 0x11, 0, 0, 0, 60]);
    let v5_wrong = wrong_password(&broker);
    for part in ["victim", "full", v5_wrong.as_str()] {
        put_utf8(&mut v5_body, part);
    }
    attacker_v5
        .send(Message::Binary(packet(0x10, v5_body).into()))
        .await
        .unwrap();
    let v5_ack = read_packet(&mut attacker_v5).await;
    assert_eq!(v5_ack[0], 0x20);
    assert_eq!(v5_ack[3], 0x87);
    // The valid session survives the failed takeover with state intact.
    let mut observer = connect(
        broker.port,
        "survivor-obs",
        &format!("v1_{public_key}"),
        &token,
    )
    .await;
    let topic = format!("meshcore/STO/{public_key}/packets");
    let payload = format!(r#"{{"origin_id":"{public_key}","id":3}}"#);
    publish(&mut observer, &topic, payload.as_bytes()).await;
    assert_eq!(
        decode_publish(&read_packet(&mut victim).await),
        (topic, payload.into_bytes())
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn repeated_failed_handshakes_do_not_exhaust_connection_limit() {
    let broker = start_broker_with_heartbeat(None).await;
    // `device` allows two simultaneous connections by default.
    let first = connect(broker.port, "limit-a", "device", broker.password.as_str()).await;
    let mut second = connect(broker.port, "limit-b", "device", broker.password.as_str()).await;
    // Failed password attempts never consume reservations.
    for attempt in 0..3 {
        let mut bad = websocket(broker.port).await;
        bad.send(Message::Binary(
            mqtt_connect(
                &format!("limit-bad-{attempt}"),
                "device",
                &wrong_password(&broker),
            )
            .into(),
        ))
        .await
        .unwrap();
        assert_eq!(read_packet(&mut bad).await, vec![0x20, 0x02, 0x00, 0x05]);
    }
    // At capacity: a third valid connection is still refused.
    let mut overflow = websocket(broker.port).await;
    overflow
        .send(Message::Binary(
            mqtt_connect("limit-c", "device", broker.password.as_str()).into(),
        ))
        .await
        .unwrap();
    assert_eq!(
        read_packet(&mut overflow).await,
        vec![0x20, 0x02, 0x00, 0x05]
    );
    // Releasing one generation frees exactly one slot.
    drop(first);
    let mut replacement = connect(broker.port, "limit-c", "device", broker.password.as_str()).await;
    assert_eq!(subscribe(&mut replacement, 1, "meshcore/#").await, 0);
    assert_no_packet(&mut second).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn handshake_failure_after_authentication_releases_reservation() {
    use rmqtt::types::Id;
    // `solo` allows exactly one simultaneous connection.
    for v5 in [false, true] {
        let broker = start_broker_with_heartbeat(None).await;
        for _ in 0..3 {
            // Hold the shared client-ID entry lock so the handshake fails
            // *after* successful authentication: the lock attempt happens
            // after ClientAuthenticate in both the v3 and v5 paths. The
            // attempt is retried until any previous disconnect has been
            // processed server-side; a limit refusal meanwhile only proves
            // the slot is still draining and consumes no reservation.
            let failed_ack = timeout(Duration::from_secs(5), async {
                loop {
                    let _guard = broker
                        .scx
                        .extends
                        .shared()
                        .await
                        .entry(Id::from(0, "hs-solo".into()))
                        .try_lock()
                        .await
                        .expect("test entry lock");
                    let ack = if v5 {
                        let mut bad = websocket_path(broker.port, "/mqtt").await;
                        bad.send(Message::Binary(
                            raw_connect_v5("hs-solo", "solo", broker.password.as_str()).into(),
                        ))
                        .await
                        .unwrap();
                        read_packet(&mut bad).await
                    } else {
                        let mut bad = websocket(broker.port).await;
                        bad.send(Message::Binary(
                            mqtt_connect("hs-solo", "solo", broker.password.as_str()).into(),
                        ))
                        .await
                        .unwrap();
                        read_packet(&mut bad).await
                    };
                    // ServiceUnavailable proves authentication succeeded: an
                    // authentication failure would be 0x05 (v3) or 0x87 (v5).
                    // The failed handshake therefore consumed the single
                    // reservation before failing.
                    let expected = if v5 { 0x88 } else { 0x03 };
                    if ack.len() > 3 && ack[0] == 0x20 && ack[3] == expected {
                        break ack;
                    }
                    assert_eq!(ack[0], 0x20);
                    assert_eq!(
                        ack[3],
                        if v5 { 0x87 } else { 0x05 },
                        "unexpected CONNACK while waiting for slot drain"
                    );
                    drop(_guard);
                    tokio::task::yield_now().await;
                }
            })
            .await
            .expect("handshake never failed post-auth");
            assert_eq!(failed_ack[0], 0x20);
            // The guard is dropped here, so the real HandshakeFailed hook
            // has already released the reservation (cleanup runs before the
            // CONNACK above is sent): connecting with valid credentials
            // succeeds again.
            let ok = if v5 {
                persistent_connect(
                    broker.port,
                    "hs-solo",
                    "solo",
                    broker.password.as_str(),
                    true,
                    true,
                    false,
                )
                .await
            } else {
                connect(broker.port, "hs-solo", "solo", broker.password.as_str()).await
            };
            drop(ok);
        }
        // The limit itself still works after the churn.
        let held = timeout(Duration::from_secs(5), async {
            loop {
                let mut candidate = if v5 {
                    websocket_path(broker.port, "/mqtt").await
                } else {
                    websocket(broker.port).await
                };
                let connect_packet = if v5 {
                    raw_connect_v5("hs-solo", "solo", broker.password.as_str())
                } else {
                    mqtt_connect("hs-solo", "solo", broker.password.as_str())
                };
                candidate
                    .send(Message::Binary(connect_packet.into()))
                    .await
                    .unwrap();
                let ack = read_packet(&mut candidate).await;
                if ack.len() > 3 && ack[0] == 0x20 && ack[3] == 0x00 {
                    break candidate;
                }
                assert_eq!(ack[0], 0x20);
                assert_eq!(
                    ack[3],
                    if v5 { 0x87 } else { 0x05 },
                    "unexpected CONNACK while waiting for slot drain"
                );
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("slot never drained");
        if v5 {
            let mut extra = websocket_path(broker.port, "/mqtt").await;
            extra
                .send(Message::Binary(
                    raw_connect_v5("hs-extra", "solo", broker.password.as_str()).into(),
                ))
                .await
                .unwrap();
            let ack = read_packet(&mut extra).await;
            assert_eq!(ack[3], 0x87, "limit must still be enforced");
        } else {
            let mut extra = websocket(broker.port).await;
            extra
                .send(Message::Binary(
                    mqtt_connect("hs-extra", "solo", broker.password.as_str()).into(),
                ))
                .await
                .unwrap();
            assert_eq!(read_packet(&mut extra).await, vec![0x20, 0x02, 0x00, 0x05]);
        }
        drop(held);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn failed_observer_handshake_preserves_surviving_owner() {
    use rmqtt::types::Id;
    for v5 in [false, true] {
        let broker = start_broker_with_heartbeat(None).await;
        let (public_key, token) = observer_identity();
        let username = format!("v1_{public_key}");
        // A connects and owns the key.
        let mut owner = if v5 {
            observer_connect_v5(broker.port, "ownerc", &username, &token).await
        } else {
            connect(broker.port, "ownerc", &username, &token).await
        };
        let mut watcher = connect(
            broker.port,
            "owner-watcher",
            "full",
            broker.password.as_str(),
        )
        .await;
        assert_eq!(subscribe(&mut watcher, 1, "meshcore/#").await, 0);
        let topic = format!("meshcore/STO/{public_key}/packets");
        let payload = |id: u8| format!(r#"{{"origin_id":"{public_key}","id":{id}}}"#);
        if v5 {
            publish_v5(&mut owner, &topic, payload(1).as_bytes(), false).await;
        } else {
            publish(&mut owner, &topic, payload(1).as_bytes()).await;
        }
        assert_eq!(
            decode_publish(&read_packet(&mut watcher).await),
            (topic.clone(), payload(1).into_bytes())
        );
        // B attempts the same client ID and key with a valid JWT but the
        // handshake is forced to fail afterwards by holding the entry lock.
        // Credential verification assigns nothing, so the failed handshake
        // must leave A (still connected; the same client ID was never
        // kicked) owning the key.
        let _guard = broker
            .scx
            .extends
            .shared()
            .await
            .entry(Id::from(0, "ownerc".into()))
            .try_lock()
            .await
            .expect("test entry lock");
        if v5 {
            let mut failed = websocket_path(broker.port, "/mqtt").await;
            failed
                .send(Message::Binary(
                    raw_connect_v5("ownerc", &username, &token).into(),
                ))
                .await
                .unwrap();
            let ack = read_packet(&mut failed).await;
            assert_eq!(ack[0], 0x20);
            assert_eq!(ack[3], 0x88, "v5 takeover must fail post-auth");
        } else {
            let mut failed = websocket(broker.port).await;
            failed
                .send(Message::Binary(
                    mqtt_connect("ownerc", &username, &token).into(),
                ))
                .await
                .unwrap();
            assert_eq!(read_packet(&mut failed).await, vec![0x20, 0x02, 0x00, 0x03]);
        }
        // A is still connected (same client ID was never kicked) and owns
        // the key again: its publications are delivered, proving no ghost
        // owner was left behind and the survivor was not stranded.
        if v5 {
            publish_v5(&mut owner, &topic, payload(2).as_bytes(), false).await;
        } else {
            publish(&mut owner, &topic, payload(2).as_bytes()).await;
        }
        assert_eq!(
            decode_publish(&read_packet(&mut watcher).await),
            (topic.clone(), payload(2).into_bytes())
        );
        drop(_guard);
        // An ordinary successful reconnect still takes over ownership: the
        // previous generation is kicked and the new one publishes.
        let mut replacement = if v5 {
            observer_connect_v5(broker.port, "ownerc", &username, &token).await
        } else {
            connect(broker.port, "ownerc", &username, &token).await
        };
        if v5 {
            publish_v5(&mut replacement, &topic, payload(3).as_bytes(), false).await;
        } else {
            publish(&mut replacement, &topic, payload(3).as_bytes()).await;
        }
        assert_eq!(
            decode_publish(&read_packet(&mut watcher).await),
            (topic.clone(), payload(3).into_bytes())
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn delayed_close_of_old_generation_cannot_kill_replacement() {
    for v5 in [false, true] {
        let broker = start_broker_with_heartbeat(None).await;
        let (public_key, token) = observer_identity();
        let username = format!("v1_{public_key}");
        // A connects and triggers a delayed close by subscribing to a
        // reserved topic (100ms flush delay in the notifier).
        let mut old = if v5 {
            observer_connect_v5(broker.port, "oldgen", &username, &token).await
        } else {
            connect(broker.port, "oldgen", &username, &token).await
        };
        let denied = if v5 {
            protocol_subscribe(
                &mut old,
                &format!("meshcore/STO/{public_key}/status"),
                true,
                0,
            )
            .await
        } else {
            subscribe(&mut old, 1, &format!("meshcore/STO/{public_key}/status")).await
        };
        assert_eq!(
            denied,
            if v5 { 0x87 } else { 0x80 },
            "reserved subscribe must be denied"
        );
        // B takes over the same client ID before the delayed close fires.
        // The takeover kick is intended; the delayed cleanup of the old
        // generation afterwards must be a generation-pinned no-op.
        let mut replacement = if v5 {
            observer_connect_v5(broker.port, "oldgen", &username, &token).await
        } else {
            connect(broker.port, "oldgen", &username, &token).await
        };
        // The old generation is gone via takeover, not via the delayed close.
        let closed = timeout(Duration::from_secs(2), old.next())
            .await
            .expect("old session was not closed after takeover");
        assert!(
            closed.is_none()
                || closed.is_some_and(|message| message.is_err() || message.unwrap().is_close())
        );
        // Wait out the delayed close, then prove the replacement is still
        // connected, still owns the key, and still publishes.
        tokio::time::sleep(Duration::from_millis(500)).await;
        let mut watcher = connect(
            broker.port,
            "oldgen-watcher",
            "full",
            broker.password.as_str(),
        )
        .await;
        assert_eq!(subscribe(&mut watcher, 1, "meshcore/#").await, 0);
        let topic = format!("meshcore/STO/{public_key}/packets");
        let payload = format!(r#"{{"origin_id":"{public_key}","id":4}}"#);
        if v5 {
            publish_v5(&mut replacement, &topic, payload.as_bytes(), false).await;
        } else {
            publish(&mut replacement, &topic, payload.as_bytes()).await;
        }
        assert_eq!(
            decode_publish(&read_packet(&mut watcher).await),
            (topic, payload.into_bytes())
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn observer_takeover_churn_keeps_single_owner() {
    // Repeated same-key takeovers must never strand ownership: every
    // generation publishes successfully immediately after taking over,
    // proving no ghost owner blocks its successor.
    let broker = start_broker_with_heartbeat(None).await;
    let (public_key, token) = observer_identity();
    let username = format!("v1_{public_key}");
    let mut watcher = connect(
        broker.port,
        "churn-watcher",
        "full",
        broker.password.as_str(),
    )
    .await;
    assert_eq!(subscribe(&mut watcher, 1, "meshcore/#").await, 0);
    let topic = format!("meshcore/STO/{public_key}/packets");
    for generation in 0..5u8 {
        let mut owner = connect(broker.port, "churn-obs", &username, &token).await;
        let payload = format!(r#"{{"origin_id":"{public_key}","id":{generation}}}"#);
        publish(&mut owner, &topic, payload.as_bytes()).await;
        assert_eq!(
            decode_publish(&read_packet(&mut watcher).await),
            (topic.clone(), payload.into_bytes()),
            "generation {generation} must own the key immediately"
        );
    }
    // The final generation still owns the key after all the churn.
    let mut owner = connect(broker.port, "churn-obs", &username, &token).await;
    let payload = format!(r#"{{"origin_id":"{public_key}","id":9}}"#);
    publish(&mut owner, &topic, payload.as_bytes()).await;
    assert_eq!(
        decode_publish(&read_packet(&mut watcher).await),
        (topic, payload.into_bytes())
    );
}

/// Non-panicking session lookup: `None` once the generation is gone.
async fn session_opt(broker: &Broker, client: &str) -> Option<rmqtt::session::Session> {
    broker
        .scx
        .extends
        .shared()
        .await
        .entry(rmqtt::types::Id::from(0, client.to_owned().into()))
        .session()
}

/// Wait until a generation is gone or, for persistent (v5) sessions,
/// retained offline: either way the generation can no longer publish.
async fn wait_session_ended(broker: &Broker, client: &str) {
    timeout(Duration::from_secs(5), async {
        loop {
            match session_opt(broker, client).await {
                Some(session) if session.connected().await.unwrap_or(false) => {
                    sleep(Duration::from_millis(20)).await;
                }
                _ => break,
            }
        }
    })
    .await
    .expect("session never ended");
}

/// A raw observer handshake attempt that is expected to be refused: sends
/// CONNECT and returns the socket with the unread-refused CONNACK bytes.
async fn refused_observer_attempt(
    port: u16,
    v5: bool,
    client: &str,
    username: &str,
    token: &str,
) -> (Socket, Vec<u8>) {
    let mut socket = websocket_path(port, if v5 { "/mqtt" } else { "/" }).await;
    let packet = if v5 {
        raw_connect_v5(client, username, token)
    } else {
        mqtt_connect(client, username, token)
    };
    socket.send(Message::Binary(packet.into())).await.unwrap();
    let ack = read_packet(&mut socket).await;
    (socket, ack)
}

fn assert_post_auth_refusal(ack: &[u8], v5: bool, context: &str) {
    assert_eq!(ack[0], 0x20, "{context}: expected CONNACK, got {ack:02X?}");
    // The entry lock fails after credential verification: ServiceUnavailable
    // (v3 0x03 / v5 0x88). An authentication failure would be 0x05 / 0x87.
    assert_eq!(
        ack[3],
        if v5 { 0x88 } else { 0x03 },
        "{context}: must fail after auth, got {ack:02X?}"
    );
}

async fn assert_socket_closed(socket: &mut Socket, context: &str) {
    let closed = timeout(Duration::from_secs(2), socket.next())
        .await
        .expect("{context}: no close after refused handshake");
    assert!(
        closed.is_none()
            || closed.is_some_and(|message| message.is_err() || message.unwrap().is_close()),
        "{context}: expected connection close"
    );
}

/// Test-only gate parked in the `PostAuthenticate` hook: it blocks one
/// targeted handshake after credential verification but before any session
/// state changes, enforcing exact interleavings without sleeps.
/// Non-targeted handshakes pass through.
#[derive(Clone)]
struct HandshakeGate {
    client_id: String,
    username: String,
    entered: Arc<tokio::sync::Barrier>,
    release: Arc<tokio::sync::Barrier>,
    armed: Arc<AtomicBool>,
}

#[async_trait]
impl rmqtt::hook::Handler for HandshakeGate {
    async fn hook(
        &self,
        param: &rmqtt::hook::Parameter,
        acc: Option<rmqtt::hook::HookResult>,
    ) -> rmqtt::hook::ReturnType {
        if let rmqtt::hook::Parameter::PostAuthenticate(info) = param
            && self.armed.load(Ordering::SeqCst)
            && info.id().client_id.as_bytes() == self.client_id.as_bytes()
            && info.id().username_ref() == self.username
        {
            timeout(Duration::from_secs(5), self.entered.wait())
                .await
                .expect("gated handshake never reached post-auth");
            // The second barrier parks the handshake until the test has
            // performed the racy step and is ready for the outcome.
            let _ = timeout(Duration::from_secs(5), self.release.wait()).await;
        }
        (true, acc)
    }
}

impl HandshakeGate {
    fn post_auth(client_id: &str, username: &str) -> Self {
        Self {
            client_id: client_id.into(),
            username: username.into(),
            entered: Arc::new(tokio::sync::Barrier::new(2)),
            release: Arc::new(tokio::sync::Barrier::new(2)),
            armed: Arc::new(AtomicBool::new(true)),
        }
    }

    fn disarm(&self) {
        self.armed.store(false, Ordering::SeqCst);
    }

    async fn install(&self, broker: &Broker) -> Box<dyn rmqtt::hook::Register> {
        let register = broker.scx.extends.hook_mgr().register();
        register
            .add_priority(
                rmqtt::hook::Type::PostAuthenticate,
                u32::MAX,
                Box::new(self.clone()),
            )
            .await;
        register.start().await;
        register
    }
}

// The pending-handshake tests gate on the post-authentication hook.
type PostAuthGate = HandshakeGate;

async fn connect_observer(
    port: u16,
    v5: bool,
    client: &str,
    username: &str,
    token: &str,
) -> Socket {
    if v5 {
        observer_connect_v5(port, client, username, token).await
    } else {
        connect(port, client, username, token).await
    }
}

fn observer_payload(public_key: &str, n: u8) -> String {
    format!(r#"{{"origin_id":"{public_key}","SNR":{n}}}"#)
}

async fn publish_observer(socket: &mut Socket, v5: bool, topic: &str, payload: &[u8]) {
    if v5 {
        publish_v5(socket, topic, payload, false).await;
    } else {
        publish(socket, topic, payload).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pending_observer_handshake_never_invalidates_the_survivor() {
    // Exact interleaving enforced by a PostAuthenticate gate (no sleeps):
    // 1. A is established with a valid JWT. 2. A publishes. 3. B (same
    // public key AND same client ID, valid JWT) verifies credentials and
    // parks before any session state changes. 4. While B is parked, A
    // publishes again. 5. B is forced to fail at the entry lock. 6. A must
    // still be connected, still own the key, and publish again; B must
    // never have become an established owner.
    for v5 in [false, true] {
        let broker = start_broker_with_heartbeat(None).await;
        let (public_key, token) = observer_identity();
        let username = format!("v1_{public_key}");
        let topic = format!("meshcore/STO/{public_key}/packets");
        let mut watcher = connect(
            broker.port,
            "pending-watcher",
            "full",
            broker.password.as_str(),
        )
        .await;
        assert_eq!(subscribe(&mut watcher, 1, "meshcore/#").await, 0);
        let mut survivor = connect_observer(broker.port, v5, "shared", &username, &token).await;
        let error_topic = format!("meshcore/STO/{public_key}/error");
        assert_eq!(
            protocol_subscribe(&mut survivor, &error_topic, v5, 0).await,
            0,
            "survivor subscribes to its error topic"
        );
        publish_observer(
            &mut survivor,
            v5,
            &topic,
            observer_payload(&public_key, 1).as_bytes(),
        )
        .await;
        assert_eq!(
            decode_publish(&read_packet(&mut watcher).await),
            (topic.clone(), observer_payload(&public_key, 1).into_bytes())
        );
        // Park B after successful authentication, before session changes.
        let gate = PostAuthGate::post_auth("shared", &username);
        let _registration = gate.install(&broker).await;
        let mut pending = websocket_path(broker.port, if v5 { "/mqtt" } else { "/" }).await;
        let connect_packet = if v5 {
            raw_connect_v5("shared", &username, &token)
        } else {
            mqtt_connect("shared", &username, &token)
        };
        pending
            .send(Message::Binary(connect_packet.into()))
            .await
            .unwrap();
        timeout(Duration::from_secs(5), gate.entered.wait())
            .await
            .expect("B never reached post-auth");
        // The survivor publishes while B is parked post-auth: this must be
        // accepted (pending authentication alone invalidates nothing) and
        // must trigger no denial on the survivor.
        publish_observer(
            &mut survivor,
            v5,
            &topic,
            observer_payload(&public_key, 2).as_bytes(),
        )
        .await;
        assert_eq!(
            decode_publish(&read_packet(&mut watcher).await),
            (topic.clone(), observer_payload(&public_key, 2).into_bytes()),
            "v5={v5}: survivor publish during pending takeover must be accepted"
        );
        assert_no_packet(&mut survivor).await;
        // Force B's handshake to fail at the entry lock.
        let guard = broker
            .scx
            .extends
            .shared()
            .await
            .entry(rmqtt::types::Id::from(0, "shared".into()))
            .try_lock()
            .await
            .expect("test entry lock");
        timeout(Duration::from_secs(5), gate.release.wait())
            .await
            .expect("B never released");
        let ack = read_packet(&mut pending).await;
        assert_post_auth_refusal(&ack, v5, "pending observer");
        assert_socket_closed(&mut pending, "pending observer").await;
        drop(guard);
        // The survivor is still connected, still owns the key, and the
        // failed handshake left no ghost owner behind.
        publish_observer(
            &mut survivor,
            v5,
            &topic,
            observer_payload(&public_key, 3).as_bytes(),
        )
        .await;
        assert_eq!(
            decode_publish(&read_packet(&mut watcher).await),
            (topic.clone(), observer_payload(&public_key, 3).into_bytes()),
            "v5={v5}: survivor must own the key after the failed takeover"
        );
        assert!(session_opt(&broker, "shared").await.is_some());
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn failed_handshake_cannot_overwrite_a_newer_successful_owner() {
    // B verifies credentials for a key owned by an established generation
    // and then fails at the entry lock. The failure cleanup must neither
    // clear nor overwrite the newer owner's registration, whichever order
    // the failure and the takeover happen in.
    for v5 in [false, true] {
        for newer_first in [false, true] {
            let broker = start_broker_with_heartbeat(None).await;
            let (public_key, token) = observer_identity();
            let username = format!("v1_{public_key}");
            let topic = format!("meshcore/STO/{public_key}/packets");
            let mut watcher = connect(
                broker.port,
                "restore-watcher",
                "full",
                broker.password.as_str(),
            )
            .await;
            assert_eq!(subscribe(&mut watcher, 1, "meshcore/#").await, 0);
            let mut first = connect_observer(broker.port, v5, "first", &username, &token).await;
            publish_observer(
                &mut first,
                v5,
                &topic,
                observer_payload(&public_key, 1).as_bytes(),
            )
            .await;
            assert_eq!(
                decode_publish(&read_packet(&mut watcher).await),
                (topic.clone(), observer_payload(&public_key, 1).into_bytes())
            );
            if newer_first {
                // The newer generation takes over before B attempts.
                let mut newer =
                    connect_observer(broker.port, v5, "second", &username, &token).await;
                publish_observer(
                    &mut newer,
                    v5,
                    &topic,
                    observer_payload(&public_key, 2).as_bytes(),
                )
                .await;
                assert_eq!(
                    decode_publish(&read_packet(&mut watcher).await),
                    (topic.clone(), observer_payload(&public_key, 2).into_bytes())
                );
                // B verifies credentials after the takeover, then fails.
                let guard = broker
                    .scx
                    .extends
                    .shared()
                    .await
                    .entry(rmqtt::types::Id::from(0, "intruder".into()))
                    .try_lock()
                    .await
                    .expect("test entry lock");
                let (mut intruder, ack) =
                    refused_observer_attempt(broker.port, v5, "intruder", &username, &token).await;
                assert_post_auth_refusal(&ack, v5, "intruder after takeover");
                assert_socket_closed(&mut intruder, "intruder after takeover").await;
                drop(guard);
                // The newer owner is untouched by the failed attempt.
                publish_observer(
                    &mut newer,
                    v5,
                    &topic,
                    observer_payload(&public_key, 3).as_bytes(),
                )
                .await;
                assert_eq!(
                    decode_publish(&read_packet(&mut watcher).await),
                    (topic.clone(), observer_payload(&public_key, 3).into_bytes()),
                    "v5={v5} newer_first: newer owner must survive the failed attempt"
                );
                assert!(session_opt(&broker, "second").await.is_some());
                assert!(session_opt(&broker, "intruder").await.is_none());
            } else {
                // B fails first, then the newer generation takes over.
                let guard = broker
                    .scx
                    .extends
                    .shared()
                    .await
                    .entry(rmqtt::types::Id::from(0, "intruder".into()))
                    .try_lock()
                    .await
                    .expect("test entry lock");
                let (mut intruder, ack) =
                    refused_observer_attempt(broker.port, v5, "intruder", &username, &token).await;
                assert_post_auth_refusal(&ack, v5, "intruder before takeover");
                assert_socket_closed(&mut intruder, "intruder before takeover").await;
                drop(guard);
                // The first owner is untouched by the failed attempt.
                publish_observer(
                    &mut first,
                    v5,
                    &topic,
                    observer_payload(&public_key, 2).as_bytes(),
                )
                .await;
                assert_eq!(
                    decode_publish(&read_packet(&mut watcher).await),
                    (topic.clone(), observer_payload(&public_key, 2).into_bytes())
                );
                // Takeover afterwards works exactly once.
                let mut newer =
                    connect_observer(broker.port, v5, "second", &username, &token).await;
                publish_observer(
                    &mut newer,
                    v5,
                    &topic,
                    observer_payload(&public_key, 3).as_bytes(),
                )
                .await;
                assert_eq!(
                    decode_publish(&read_packet(&mut watcher).await),
                    (topic.clone(), observer_payload(&public_key, 3).into_bytes()),
                    "v5={v5} newer_first=false: takeover after failure must own the key"
                );
                assert!(session_opt(&broker, "second").await.is_some());
                assert!(session_opt(&broker, "intruder").await.is_none());
            }
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn old_disconnect_during_failed_handshake_leaves_no_ghost_owner() {
    // The old generation disconnects while a same-client-ID replacement is
    // parked post-auth, then the replacement is forced to fail. No
    // disconnected generation may be restored as the active owner, and the
    // next generation must take over cleanly.
    for v5 in [false, true] {
        let broker = start_broker_with_heartbeat(None).await;
        let (public_key, token) = observer_identity();
        let username = format!("v1_{public_key}");
        let topic = format!("meshcore/STO/{public_key}/packets");
        let mut watcher = connect(
            broker.port,
            "ghost-watcher",
            "full",
            broker.password.as_str(),
        )
        .await;
        assert_eq!(subscribe(&mut watcher, 1, "meshcore/#").await, 0);
        let mut old = connect_observer(broker.port, v5, "shared", &username, &token).await;
        publish_observer(
            &mut old,
            v5,
            &topic,
            observer_payload(&public_key, 1).as_bytes(),
        )
        .await;
        assert_eq!(
            decode_publish(&read_packet(&mut watcher).await),
            (topic.clone(), observer_payload(&public_key, 1).into_bytes())
        );
        // Park the replacement after credential verification.
        let gate = PostAuthGate::post_auth("shared", &username);
        let _registration = gate.install(&broker).await;
        let mut pending = websocket_path(broker.port, if v5 { "/mqtt" } else { "/" }).await;
        let connect_packet = if v5 {
            raw_connect_v5("shared", &username, &token)
        } else {
            mqtt_connect("shared", &username, &token)
        };
        pending
            .send(Message::Binary(connect_packet.into()))
            .await
            .unwrap();
        timeout(Duration::from_secs(5), gate.entered.wait())
            .await
            .expect("replacement never reached post-auth");
        // The old generation disconnects while the replacement is pending.
        // (v5 handshakes carry a session-expiry interval, so the old
        // generation may linger as an offline session: that is exactly the
        // disconnected peer the failed-handshake restore must skip.)
        drop(old);
        wait_session_ended(&broker, "shared").await;
        // Force the pending replacement to fail at the entry lock.
        let guard = broker
            .scx
            .extends
            .shared()
            .await
            .entry(rmqtt::types::Id::from(0, "shared".into()))
            .try_lock()
            .await
            .expect("test entry lock");
        timeout(Duration::from_secs(5), gate.release.wait())
            .await
            .expect("replacement never released");
        let ack = read_packet(&mut pending).await;
        assert_post_auth_refusal(&ack, v5, "pending replacement");
        assert_socket_closed(&mut pending, "pending replacement").await;
        drop(guard);
        // Disarm the gate so the next generation handshakes normally.
        gate.disarm();
        // No ghost owner persists: the next generation takes over the key
        // cleanly and publishes immediately.
        let mut next = connect_observer(broker.port, v5, "shared", &username, &token).await;
        publish_observer(
            &mut next,
            v5,
            &topic,
            observer_payload(&public_key, 2).as_bytes(),
        )
        .await;
        assert_eq!(
            decode_publish(&read_packet(&mut watcher).await),
            (topic.clone(), observer_payload(&public_key, 2).into_bytes()),
            "v5={v5}: next generation must own the key with no ghost owner"
        );
        assert!(session_opt(&broker, "shared").await.is_some());
    }
}

/// Abortively destroy a client socket: the kernel sends RST, so the next
/// server-side write fails deterministically (a graceful FIN would let one
/// small write succeed first).
async fn abort_socket(socket: Socket) {
    match socket.into_inner() {
        MaybeTlsStream::Plain(tcp) => {
            let std_tcp = tcp.into_std().expect("plain test socket");
            socket2::SockRef::from(&std_tcp)
                .set_linger(Some(Duration::ZERO))
                .expect("abortive linger");
            // Dropped here: RST goes out immediately.
        }
        _ => panic!("expected a plain TCP test socket"),
    }
}
/// Poll a socket once without blocking: true when the peer has closed it.
async fn poll_closed(socket: &mut Socket) -> bool {
    match timeout(Duration::from_millis(50), socket.next()).await {
        Ok(None) => true,
        Ok(Some(Err(_))) => true,
        Ok(Some(Ok(message))) => message.is_close(),
        Err(_) => false,
    }
}

/// Wait until at least `count` of the sockets are closed.
async fn wait_until_closed(sockets: &mut [Socket], count: usize, context: &str) {
    timeout(Duration::from_secs(10), async {
        loop {
            let mut closed = 0;
            for socket in sockets.iter_mut() {
                if poll_closed(socket).await {
                    closed += 1;
                }
            }
            if closed >= count {
                return;
            }
            sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect(context);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_takeovers_converge_on_exactly_one_owner() {
    // Four generations race the same observer key with different client
    // IDs. Whatever the interleaving, the single atomic registry converges
    // on exactly one owner: exactly one publish is accepted, the observer
    // count agrees with the registry, and every other generation is gone.
    for v5 in [false, true] {
        let broker = start_broker_with_heartbeat(None).await;
        let (public_key, token) = observer_identity();
        let username = format!("v1_{public_key}");
        let topic = format!("meshcore/STO/{public_key}/packets");
        let mut watcher = connect(
            broker.port,
            "storm-watcher",
            "full",
            broker.password.as_str(),
        )
        .await;
        assert_eq!(subscribe(&mut watcher, 1, "meshcore/#").await, 0);
        let port = broker.port;
        let mut handles = Vec::new();
        for n in 0..4u8 {
            let (username, token) = (username.clone(), token.clone());
            handles.push(tokio::spawn(async move {
                let socket =
                    connect_observer(port, v5, &format!("storm-{n}"), &username, &token).await;
                (n, socket)
            }));
        }
        let mut contenders = Vec::new();
        for handle in handles {
            let (_, socket) = handle.await.expect("concurrent connect");
            contenders.push(socket);
        }
        assert_eq!(broker.handler.observer_count(), 1);
        // Settle first: three kicks observed means every activation ran, so
        // ownership is final before anyone publishes. (A CONNACK receipt
        // alone does not prove the establishment hook ran yet: a straggler
        // could otherwise accept a second publish.)
        wait_until_closed(&mut contenders, 3, "losers must be kicked").await;
        // Every generation publishes; only the registry owner is accepted.
        // Losers are already disconnected: their sends fail or vanish.
        for (n, socket) in contenders.iter_mut().enumerate() {
            let payload = observer_payload(&public_key, 10 + n as u8);
            let packet = if v5 {
                mqtt_publish_v5_qos0(&topic, payload.as_bytes(), false)
            } else {
                mqtt_publish(&topic, payload.as_bytes(), false)
            };
            let _ = socket.send(Message::Binary(packet.into())).await;
        }
        // Exactly one of the four payloads reaches the watcher.
        let (delivered_topic, delivered) = decode_publish(&read_packet(&mut watcher).await);
        assert_eq!(delivered_topic, topic);
        let delivered: Value = serde_json::from_slice(&delivered).unwrap();
        let snr = delivered["SNR"].as_u64().expect("SNR payload");
        assert!((10..14).contains(&snr), "unexpected survivor payload {snr}");
        assert_no_packet(&mut watcher).await;
        // The three losers were kicked by later activations: their sessions
        // are gone and the count still agrees.
        assert_eq!(broker.handler.observer_count(), 1);
        let winner = format!("storm-{}", snr - 10);
        assert!(session_opt(&broker, &winner).await.is_some());
        for n in 0..4u8 {
            let client = format!("storm-{n}");
            if client != winner {
                assert!(session_opt(&broker, &client).await.is_none());
            }
        }
        // The surviving generation still owns the key.
        let survivor = contenders
            .get_mut((snr - 10) as usize)
            .expect("survivor socket");
        publish_observer(
            survivor,
            v5,
            &topic,
            observer_payload(&public_key, 42).as_bytes(),
        )
        .await;
        assert_eq!(
            decode_publish(&read_packet(&mut watcher).await),
            (topic, observer_payload(&public_key, 42).into_bytes())
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn failed_connack_cannot_transfer_ownership() {
    // A gated handshake is released only after its socket died: CONNACK
    // transmission fails, so the establishment hook never runs and the
    // failed generation must never own the key — even though its session
    // was briefly stored.
    for v5 in [false, true] {
        let broker = start_broker_with_heartbeat(None).await;
        let (public_key, token) = observer_identity();
        let username = format!("v1_{public_key}");
        let topic = format!("meshcore/STO/{public_key}/packets");
        let mut watcher = connect(
            broker.port,
            "connack-watcher",
            "full",
            broker.password.as_str(),
        )
        .await;
        assert_eq!(subscribe(&mut watcher, 1, "meshcore/#").await, 0);
        let mut keeper = connect_observer(broker.port, v5, "kept", &username, &token).await;
        publish_observer(
            &mut keeper,
            v5,
            &topic,
            observer_payload(&public_key, 1).as_bytes(),
        )
        .await;
        assert_eq!(
            decode_publish(&read_packet(&mut watcher).await),
            (topic.clone(), observer_payload(&public_key, 1).into_bytes())
        );
        // Park the contender after credential verification, then kill its
        // socket before letting it proceed.
        let gate = PostAuthGate::post_auth("doomed", &username);
        let _registration = gate.install(&broker).await;
        let mut doomed = websocket_path(broker.port, if v5 { "/mqtt" } else { "/" }).await;
        let connect_packet = if v5 {
            raw_connect_v5("doomed", &username, &token)
        } else {
            mqtt_connect("doomed", &username, &token)
        };
        doomed
            .send(Message::Binary(connect_packet.into()))
            .await
            .unwrap();
        timeout(Duration::from_secs(5), gate.entered.wait())
            .await
            .expect("doomed handshake never reached post-auth");
        // Abort the socket and let the RST arrive before releasing the
        // handshake: the CONNACK write below the test gate then fails for
        // certain. (Not an ordering sleep — the handshake is parked.)
        abort_socket(doomed).await;
        sleep(Duration::from_millis(300)).await;
        timeout(Duration::from_secs(5), gate.release.wait())
            .await
            .expect("doomed handshake never released");
        // The failed generation leaves no session and no ownership behind:
        // the keeper still publishes and the count still agrees.
        timeout(Duration::from_secs(5), async {
            while session_opt(&broker, "doomed").await.is_some() {
                sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("failed handshake session was not cleaned up");
        publish_observer(
            &mut keeper,
            v5,
            &topic,
            observer_payload(&public_key, 2).as_bytes(),
        )
        .await;
        assert_eq!(
            decode_publish(&read_packet(&mut watcher).await),
            (topic.clone(), observer_payload(&public_key, 2).into_bytes()),
            "v5={v5}: keeper must own the key after the failed CONNACK"
        );
        assert_eq!(broker.handler.observer_count(), 1);
        assert!(session_opt(&broker, "kept").await.is_some());
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stale_disconnect_cannot_remove_the_current_owner() {
    // A owns, B (different client ID) takes over and kicks A, then A's
    // disconnect cleanup lands. The pinned release must not disturb B:
    // B keeps publishing and the count still agrees.
    for v5 in [false, true] {
        let broker = start_broker_with_heartbeat(None).await;
        let (public_key, token) = observer_identity();
        let username = format!("v1_{public_key}");
        let topic = format!("meshcore/STO/{public_key}/packets");
        let mut watcher = connect(
            broker.port,
            "stale-watcher",
            "full",
            broker.password.as_str(),
        )
        .await;
        assert_eq!(subscribe(&mut watcher, 1, "meshcore/#").await, 0);
        let mut old = connect_observer(broker.port, v5, "old-a", &username, &token).await;
        publish_observer(
            &mut old,
            v5,
            &topic,
            observer_payload(&public_key, 1).as_bytes(),
        )
        .await;
        assert_eq!(
            decode_publish(&read_packet(&mut watcher).await),
            (topic.clone(), observer_payload(&public_key, 1).into_bytes())
        );
        assert_eq!(broker.handler.observer_count(), 1);
        let mut newer = connect_observer(broker.port, v5, "new-b", &username, &token).await;
        // The old generation is kicked and fully disconnected.
        wait_session_ended(&broker, "old-a").await;
        publish_observer(
            &mut newer,
            v5,
            &topic,
            observer_payload(&public_key, 2).as_bytes(),
        )
        .await;
        assert_eq!(
            decode_publish(&read_packet(&mut watcher).await),
            (topic.clone(), observer_payload(&public_key, 2).into_bytes()),
            "v5={v5}: takeover must own the key after stale cleanup"
        );
        assert_eq!(broker.handler.observer_count(), 1);
        assert!(session_opt(&broker, "new-b").await.is_some());
        assert!(session_opt(&broker, "old-a").await.is_none());
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stale_established_callback_cannot_overwrite_newer_generation() {
    // A ("shared") establishes and owns the key; its session handle is
    // captured. B ("shared") then takes over: A is kicked and B activates.
    // The older ClientEstablished callback for A's generation is driven
    // directly through the production handler — once with a free entry
    // lock (currency check must skip) and once with the entry lock held
    // by the test (contention must skip). Neither may overwrite B: B keeps
    // publishing and the count still agrees.
    for v5 in [false, true] {
        let broker = start_broker_with_heartbeat(None).await;
        let (public_key, token) = observer_identity();
        let username = format!("v1_{public_key}");
        let topic = format!("meshcore/STO/{public_key}/packets");
        let mut watcher = connect(
            broker.port,
            "stale-callback-watcher",
            "full",
            broker.password.as_str(),
        )
        .await;
        assert_eq!(subscribe(&mut watcher, 1, "meshcore/#").await, 0);
        let mut old = connect_observer(broker.port, v5, "shared", &username, &token).await;
        let stale = session_opt(&broker, "shared")
            .await
            .expect("old generation session");
        publish_observer(
            &mut old,
            v5,
            &topic,
            observer_payload(&public_key, 1).as_bytes(),
        )
        .await;
        assert_eq!(
            decode_publish(&read_packet(&mut watcher).await),
            (topic.clone(), observer_payload(&public_key, 1).into_bytes())
        );
        let mut newer = connect_observer(broker.port, v5, "shared", &username, &token).await;
        // The old generation is kicked by the takeover.
        assert_socket_closed(&mut old, "superseded generation").await;
        // Stale callback, free entry lock: skipped by the currency check.
        broker
            .handler
            .hook(&rmqtt::hook::Parameter::ClientEstablished(&stale), None)
            .await;
        publish_observer(
            &mut newer,
            v5,
            &topic,
            observer_payload(&public_key, 2).as_bytes(),
        )
        .await;
        assert_eq!(
            decode_publish(&read_packet(&mut watcher).await),
            (topic.clone(), observer_payload(&public_key, 2).into_bytes()),
            "v5={v5}: newer generation must own the key after stale callback"
        );
        // Stale callback, contended entry lock: skipped without waiting.
        let _guard = broker
            .scx
            .extends
            .shared()
            .await
            .entry(rmqtt::types::Id::from(0, "shared".into()))
            .try_lock()
            .await
            .expect("test entry lock");
        broker
            .handler
            .hook(&rmqtt::hook::Parameter::ClientEstablished(&stale), None)
            .await;
        drop(_guard);
        publish_observer(
            &mut newer,
            v5,
            &topic,
            observer_payload(&public_key, 3).as_bytes(),
        )
        .await;
        assert_eq!(
            decode_publish(&read_packet(&mut watcher).await),
            (topic.clone(), observer_payload(&public_key, 3).into_bytes()),
            "v5={v5}: newer generation must own the key under contention"
        );
        assert_eq!(broker.handler.observer_count(), 1);
        assert!(session_opt(&broker, "shared").await.is_some());
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stale_observer_handshake_cannot_steal_ownership() {
    let broker = start_broker_with_heartbeat(None).await;
    let (public_key, token) = observer_identity();
    let username = format!("v1_{public_key}");
    let mut owner = connect(broker.port, "owner-conn", &username, &token).await;
    assert_eq!(
        subscribe(&mut owner, 1, &format!("meshcore/STO/{public_key}/error")).await,
        0
    );
    // A stale connection with a bad token cannot take over the key.
    let mut stale = websocket(broker.port).await;
    stale
        .send(Message::Binary(
            mqtt_connect("stale-conn", &username, &format!("{token}-invalid")).into(),
        ))
        .await
        .unwrap();
    assert_eq!(read_packet(&mut stale).await, vec![0x20, 0x02, 0x00, 0x05]);
    // The owner keeps publishing and subscribers keep receiving.
    let mut watcher = connect(
        broker.port,
        "owner-watcher",
        "full",
        broker.password.as_str(),
    )
    .await;
    assert_eq!(subscribe(&mut watcher, 1, "meshcore/#").await, 0);
    let topic = format!("meshcore/STO/{public_key}/packets");
    let payload = format!(r#"{{"origin_id":"{public_key}","id":9}}"#);
    publish(&mut owner, &topic, payload.as_bytes()).await;
    assert_eq!(
        decode_publish(&read_packet(&mut watcher).await),
        (topic, payload.into_bytes())
    );
}

#[tokio::test]
async fn restored_inflight_respects_new_credit_and_keeps_packet_ids() {
    use rmqtt::codec::types::QoS;
    use rmqtt::inflight::{MomentStatus, OutInflight, OutInflightMessage};
    use rmqtt::types::From;
    let mut window = OutInflight::new(1, 0, 0);
    let from = From::from_system(rmqtt::types::Id::from(0, "source".into()));
    let mut messages = Vec::new();
    for id in 1..=3 {
        let mut publish = local_publish("heartbeat/", QoS::ExactlyOnce, b"old");
        publish.packet_id = std::num::NonZeroU16::new(id);
        messages.push(OutInflightMessage::new(
            MomentStatus::UnComplete,
            from.clone(),
            publish,
        ));
    }
    window.restore(messages);
    assert_eq!(window.len(), 3);
    assert!(window.has_credit());
    assert!(![1, 2, 3].contains(&window.next_id().unwrap()));
    for id in 1..=3 {
        let replay = window.pop_resume().unwrap();
        assert_eq!(replay.publish.packet_id.unwrap().get(), id);
        window.push_back(replay);
        assert!(window.pop_resume().is_none());
        assert!(!window.has_credit());
        assert!(window.remove(&id).is_some());
    }
    assert!(window.is_empty());
}

#[tokio::test]
async fn observer_budget_is_shared_across_iatas_and_sessions() {
    let gate = meshcore_mqtt_broker::config::IngressConfig {
        mode: meshcore_mqtt_broker::config::IngressMode::Enforce,
        publish_rate_per_key: 1,
        publish_burst_per_key: 1,
        ..Default::default()
    };
    let broker = start_configured(None, None, None, None, 4096, gate).await;
    let (key, token) = observer_identity();
    let username = format!("v1_{key}");
    let mut sub = connect(broker.port, "watcher", "full", &broker.password).await;
    assert_eq!(subscribe(&mut sub, 1, "meshcore/#").await, 0);
    let mut first = connect(broker.port, "first", &username, &token).await;
    qos1_publish(
        &mut first,
        &format!("meshcore/STO/{key}/packets"),
        b"{}",
        false,
    )
    .await;
    assert_eq!(decode_publish(&read_packet(&mut sub).await).1, b"{}");
    let mut next = connect(broker.port, "next", &username, &token).await;
    publish(&mut next, &format!("meshcore/GOT/{key}/packets"), b"{}").await;
    assert_socket_closed(&mut next, "exhausted observer").await;
    assert_no_packet(&mut sub).await;
}

async fn forwarded_socket(
    broker: &Broker,
    source: &'static str,
    trusted: bool,
    tasks: &mut tokio::task::JoinSet<std::io::Result<()>>,
) -> Socket {
    try_forwarded_socket(broker, source, trusted, tasks)
        .await
        .unwrap()
}
async fn try_forwarded_socket(
    broker: &Broker,
    source: &'static str,
    trusted: bool,
    tasks: &mut tokio::task::JoinSet<std::io::Result<()>>,
) -> Result<Socket, u16> {
    use meshcore_mqtt_broker::frontend::{StatusState, handle_frontend_connection};
    let tcp = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    let port = tcp.local_addr().unwrap().port();
    let upstream = (Ipv4Addr::LOCALHOST, broker.port).into();
    let status = StatusState::new(
        "frontend".to_owned(),
        broker.handler.clone(),
        MemoryRetainStorage::new(broker.scx.clone()),
        None,
        None,
        false,
    );
    let ingress = broker.handler.ingress();
    let proxies = if trusted {
        vec!["127.0.0.1".parse().unwrap()]
    } else {
        vec![]
    };
    tasks.spawn(async move {
        let (stream, _) = tcp.accept().await?;
        handle_frontend_connection(stream, upstream, status, 65536, proxies.into(), ingress).await
    });
    let mut req = format!("ws://127.0.0.1:{port}/mqtt")
        .into_client_request()
        .unwrap();
    req.headers_mut()
        .insert("Sec-WebSocket-Protocol", HeaderValue::from_static("mqtt"));
    req.headers_mut()
        .insert("X-Forwarded-For", HeaderValue::from_static(source));
    match connect_async(req).await {
        Ok((socket, _)) => Ok(socket),
        Err(tokio_tungstenite::tungstenite::Error::Http(response)) => {
            Err(response.status().as_u16())
        }
        Err(err) => panic!("unexpected upgrade error: {err}"),
    }
}

#[tokio::test]
async fn frontend_proxy_address_governs_real_publish_acl() {
    for trusted in [true, false] {
        let mut tasks = tokio::task::JoinSet::new();
        let limits = meshcore_mqtt_broker::config::IngressConfig {
            mode: meshcore_mqtt_broker::config::IngressMode::Enforce,
            publish_rate_per_ip: 1,
            publish_burst_per_ip: 1,
            ..Default::default()
        };
        let broker = start_listener(None, None, None, None, 4096, limits, true).await;
        for (seed, ip) in [(1, "192.0.2.1"), (2, "::ffff:192.0.2.1"), (3, "192.0.2.2")] {
            let (key, token) = observer_with_seed(seed);
            let mut s = forwarded_socket(&broker, ip, trusted, &mut tasks).await;
            let connect = mqtt_connect(&format!("ip-{seed}"), &format!("v1_{key}"), &token);
            s.send(Message::Binary(connect.into())).await.unwrap();
            assert_eq!(read_packet(&mut s).await, [0x20, 2, 0, 0]);
            let topic = format!("meshcore/STO/{key}/packets");
            if seed == 1 || (seed == 3 && trusted) {
                qos1_publish(&mut s, &topic, b"{}", false).await;
            } else {
                publish(&mut s, &topic, b"{}").await;
                assert_socket_closed(&mut s, "shared address").await;
            }
        }
        tasks.shutdown().await;
    }
}

#[tokio::test]
async fn registration_counts_only_verified_distinct_keys() {
    for v5 in [false, true] {
        let cfg = meshcore_mqtt_broker::config::IngressConfig {
            mode: meshcore_mqtt_broker::config::IngressMode::Enforce,
            new_keys_per_ip_per_hour: 1,
            ..Default::default()
        };
        let broker = start_listener(None, None, None, None, 4096, cfg, false).await;
        let (first, token) = observer_with_seed(1);
        let (second, other) = observer_with_seed(2);
        let a = format!("v1_{first}");
        let b = format!("v1_{second}");
        let (_, bad) = refused_observer_attempt(broker.port, v5, "invalid", &b, &token).await;
        assert_eq!(bad[3], if v5 { 0x87 } else { 5 });
        let _one = connect_observer(broker.port, v5, "first", &a, &token).await;
        let (_, full) = refused_observer_attempt(broker.port, v5, "second", &b, &other).await;
        assert_eq!(full[3], if v5 { 0x87 } else { 5 });
        let _again = connect_observer(broker.port, v5, "again", &a, &token).await;
    }
}

#[tokio::test]
async fn failed_login_hold_does_not_close_established_peers() {
    for v5 in [false, true] {
        let cfg = meshcore_mqtt_broker::config::IngressConfig {
            mode: meshcore_mqtt_broker::config::IngressMode::Enforce,
            failed_logins_per_minute: 2,
            ..Default::default()
        };
        let broker = start_listener(None, None, None, None, 4096, cfg, false).await;
        let (key, token) = observer_with_seed(1);
        let a = format!("v1_{key}");
        // A post-auth local refusal must leave both failure credits intact.
        let guard = broker
            .scx
            .extends
            .shared()
            .await
            .entry(rmqtt::types::Id::from(0, "busy".into()))
            .try_lock()
            .await
            .unwrap();
        let (_, ack) = refused_observer_attempt(broker.port, v5, "busy", &a, &token).await;
        assert_post_auth_refusal(&ack, v5, "busy");
        drop(guard);
        // Runtime-generated wrong token: no credential literal in test code.
        let wrong = format!("wrong-{}", uuid::Uuid::new_v4());
        let _ = refused_observer_attempt(broker.port, v5, "invalid", &a, &wrong).await;
        let mut peer = connect_observer(broker.port, v5, "first", &a, &token).await;
        let _ = refused_observer_attempt(broker.port, v5, "invalid2", &a, &wrong).await;
        let (_, ack) = refused_observer_attempt(broker.port, v5, "later", &a, &token).await;
        assert_eq!(ack[3], if v5 { 0x87 } else { 5 });
        let topic = format!("meshcore/STO/{key}/packets");
        if v5 {
            assert!(qos1_v5_with_retain(&mut peer, &topic, b"{}", None, false).await < 128);
        } else {
            qos1_publish(&mut peer, &topic, b"{}", false).await;
        }
    }
}

struct AbandonNotice(tokio::sync::mpsc::Sender<IpAddr>);

#[async_trait]
impl Handler for AbandonNotice {
    async fn hook(
        &self,
        param: &rmqtt::hook::Parameter,
        acc: Option<rmqtt::hook::HookResult>,
    ) -> rmqtt::hook::ReturnType {
        if let rmqtt::hook::Parameter::ConnectAbandoned(addr) = param {
            self.0.try_send(addr.ip()).unwrap();
        }
        (true, acc)
    }
}

#[tokio::test]
async fn abandoned_upgrades_use_the_verified_source_once() {
    let mut tasks = tokio::task::JoinSet::new();
    let cfg = meshcore_mqtt_broker::config::IngressConfig {
        mode: meshcore_mqtt_broker::config::IngressMode::Enforce,
        failed_logins_per_minute: 2,
        ..Default::default()
    };
    let broker = start_listener(None, None, None, None, 4096, cfg, true).await;
    // The production handler runs at maximum priority. Observe its completion.
    let register = broker.scx.extends.hook_mgr().register();
    let (tx, mut rx) = tokio::sync::mpsc::channel(2);
    register
        .add(
            rmqtt::hook::Type::ConnectAbandoned,
            Box::new(AbandonNotice(tx)),
        )
        .await;
    register.start().await;
    for _ in 0..2 {
        drop(forwarded_socket(&broker, "192.0.2.1", true, &mut tasks).await);
        tasks.join_next().await.unwrap().unwrap().ok();
        let source = timeout(Duration::from_secs(5), rx.recv()).await.unwrap();
        assert_eq!(source, Some("192.0.2.1".parse().unwrap()));
    }
    assert!(rx.try_recv().is_err());
    assert_eq!(
        try_forwarded_socket(&broker, "192.0.2.1", true, &mut tasks)
            .await
            .err(),
        Some(429)
    );
    let mut s = forwarded_socket(&broker, "192.0.2.2", true, &mut tasks).await;
    let (key, token) = observer_with_seed(1);
    s.send(Message::Binary(
        mqtt_connect("neighbor", &format!("v1_{key}"), &token).into(),
    ))
    .await
    .unwrap();
    assert_eq!(read_packet(&mut s).await, [0x20, 2, 0, 0]);
    tasks.shutdown().await;
}

#[tokio::test]
async fn blocklist_reload_revokes_live_keys_and_keeps_last_good_rules() {
    let cfg = meshcore_mqtt_broker::config::IngressConfig {
        mode: meshcore_mqtt_broker::config::IngressMode::Off,
        ..Default::default()
    };
    let broker = start_listener(None, None, None, None, 4096, cfg, false).await;
    let (key, token) = observer_with_seed(1);
    let a = format!("v1_{key}");
    let mut peer = connect(broker.port, "live", &a, &token).await;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("blocked");
    std::fs::write(&path, key.to_ascii_lowercase()).unwrap();
    broker.handler.reload_blocklist(&path).await.unwrap();
    assert_socket_closed(&mut peer, "key revoked").await;
    std::fs::write(&path, "bad rule").unwrap();
    assert!(broker.handler.reload_blocklist(&path).await.is_err());
    std::fs::remove_file(&path).unwrap();
    assert!(broker.handler.reload_blocklist(&path).await.is_err());
    let (_, ack) = refused_observer_attempt(broker.port, true, "later", &a, &token).await;
    assert_eq!(ack[3], 0x87);
    let empty = dir.path().join("next");
    std::fs::write(&empty, "").unwrap();
    std::fs::rename(empty, &path).unwrap();
    broker.handler.reload_blocklist(&path).await.unwrap();
    let _next = connect(broker.port, "live", &a, &token).await;
}

#[tokio::test]
async fn blocklist_cancels_idle_and_subscriber_transports_by_host() {
    let broker = start_listener(None, None, None, None, 4096, Default::default(), true).await;
    let mut tasks = tokio::task::JoinSet::new();
    let ip = "2001:db8::1";
    let mut idle = forwarded_socket(&broker, ip, true, &mut tasks).await;
    let mut sub = forwarded_socket(&broker, ip, true, &mut tasks).await;
    sub.send(Message::Binary(
        mqtt_connect("read", "full", &broker.password).into(),
    ))
    .await
    .unwrap();
    assert_eq!(read_packet(&mut sub).await, [0x20, 2, 0, 0]);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("blocked");
    // The observer matches both rules, the subscriber and idle socket only IP.
    let mut observer = forwarded_socket(&broker, ip, true, &mut tasks).await;
    let (key, token) = observer_identity();
    let packet = mqtt_connect("both", &format!("v1_{key}"), &token);
    observer.send(Message::Binary(packet.into())).await.unwrap();
    assert_eq!(read_packet(&mut observer).await, [0x20, 2, 0, 0]);
    std::fs::write(&path, format!("{ip}\n{key}\n")).unwrap();
    broker.handler.reload_blocklist(&path).await.unwrap();
    assert_socket_closed(&mut observer, "both rules").await;
    assert_socket_closed(&mut idle, "idle").await;
    assert_socket_closed(&mut sub, "subscriber").await;
    assert_eq!(
        try_forwarded_socket(&broker, ip, true, &mut tasks)
            .await
            .err(),
        Some(403)
    );
    let _other = forwarded_socket(&broker, "2001:db8::2", true, &mut tasks).await;
    tasks.shutdown().await;
}

async fn check_will_delivery(
    v5: bool,
    cfg: meshcore_mqtt_broker::config::IngressConfig,
    expect_will: bool,
    revoke: bool,
) {
    let sink = Arc::new(RecordingTarget::default());
    sink.connected.store(true, Ordering::Release);
    let target = TargetBridge::with_sink(sink.clone());
    let mesh = MeshcoreIoRuntime::with_poster(
        MeshcoreIoConfig {
            enabled: true,
            ..Default::default()
        },
        Arc::new(NoopPoster),
        false,
    );
    let broker = start_configured(
        None,
        Some(target.clone()),
        Some(mesh.clone()),
        None,
        4096,
        cfg,
    )
    .await;
    let (key, token) = observer_identity();
    let user = format!("v1_{key}");
    let topic = format!("meshcore/STO/{key}/status");
    let status = |s: &str| format!(r#"{{"origin_id":"{key}","status":"{s}"}}"#).into_bytes();
    let online = status("online");
    let offline = status("offline");
    let mut sub = connect(broker.port, "reader", "full", &broker.password).await;
    assert_eq!(subscribe(&mut sub, 1, &topic).await, 0);
    let mut peer = websocket(broker.port).await;
    let connect = if v5 {
        mqtt_connect_v5_with_will
    } else {
        mqtt_connect_with_will
    };
    let packet = connect("owner", &user, &token, &topic, &offline, true);
    peer.send(Message::Binary(packet.into())).await.unwrap();
    assert_eq!(read_packet(&mut peer).await[3], 0);
    publish_observer(&mut peer, v5, &topic, &online).await;
    assert_eq!(decode_publish(&read_packet(&mut sub).await).1, online);
    if revoke {
        // Keep the entry busy through both reloads. Revocation must persist
        // after removing the matching key and before the retry can kick.
        let guard = broker
            .scx
            .extends
            .shared()
            .await
            .entry(rmqtt::types::Id::from(0, "owner".into()))
            .try_lock()
            .await
            .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("blocked");
        std::fs::write(&path, &key).unwrap();
        broker.handler.reload_blocklist(&path).await.unwrap();
        std::fs::write(&path, "").unwrap();
        broker.handler.reload_blocklist(&path).await.unwrap();
        drop(guard);
    }
    drop(peer);
    timeout(Duration::from_secs(5), async {
        while broker.handler.observer_count() != 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let mut expected = vec![(topic.clone(), online, false)];
    if expect_will {
        assert_eq!(decode_publish(&read_packet(&mut sub).await).1, offline);
        expected.push((topic, offline, false));
    }
    assert_no_packet(&mut sub).await;
    assert_eq!(mesh.stats().ingress_pending, expected.len());
    target.stop().await;
    assert_eq!(*sink.writes.lock().unwrap(), expected);
    mesh.stop().await;
}

#[tokio::test]
async fn key_budget_charges_publish_and_will_once_each() {
    for v5 in [false, true] {
        for burst in [1, 2] {
            let cfg = meshcore_mqtt_broker::config::IngressConfig {
                mode: meshcore_mqtt_broker::config::IngressMode::Enforce,
                publish_rate_per_key: 1,
                publish_burst_per_key: burst,
                ..Default::default()
            };
            check_will_delivery(v5, cfg, burst == 2, false).await;
        }
    }
}

#[tokio::test]
async fn address_budget_charges_publish_and_will_once_each() {
    for v5 in [false, true] {
        for burst in [1, 2] {
            let cfg = meshcore_mqtt_broker::config::IngressConfig {
                mode: meshcore_mqtt_broker::config::IngressMode::Enforce,
                publish_rate_per_key: 0,
                publish_rate_per_ip: 1,
                publish_burst_per_ip: burst,
                ..Default::default()
            };
            check_will_delivery(v5, cfg, burst == 2, false).await;
        }
    }
}

#[tokio::test]
async fn blocklist_suppresses_will_even_after_rule_removal() {
    for v5 in [false, true] {
        check_will_delivery(v5, Default::default(), false, true).await;
    }
}

#[tokio::test]
async fn revoked_pending_generation_cannot_activate_or_displace_its_replacement() {
    for v5 in [false, true] {
        let broker = start_broker_with_heartbeat(None).await;
        let (key, token) = observer_identity();
        let user = format!("v1_{key}");
        let gate = PostAuthGate::post_auth("pending", &user);
        let _registration = gate.install(&broker).await;
        let mut pending = websocket(broker.port).await;
        let packet = if v5 {
            raw_connect_v5("pending", &user, &token)
        } else {
            mqtt_connect("pending", &user, &token)
        };
        pending.send(Message::Binary(packet.into())).await.unwrap();
        timeout(Duration::from_secs(5), gate.entered.wait())
            .await
            .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("blocked");
        std::fs::write(&path, &key).unwrap();
        broker.handler.reload_blocklist(&path).await.unwrap();
        std::fs::write(&path, "").unwrap();
        broker.handler.reload_blocklist(&path).await.unwrap();
        gate.disarm();
        timeout(Duration::from_secs(5), gate.release.wait())
            .await
            .unwrap();
        assert_eq!(read_packet(&mut pending).await[3], 0);
        let filter = format!("meshcore/STO/{key}/error");
        assert!(protocol_subscribe(&mut pending, &filter, v5, 0).await >= 128);
        assert_eq!(broker.handler.observer_count(), 0);

        // A fresh generation with the same client ID must survive a retry.
        let mut next = connect_observer(broker.port, v5, "pending", &user, &token).await;
        assert_socket_closed(&mut pending, "replacement").await;
        broker.handler.reload_blocklist(&path).await.unwrap();
        assert_eq!(protocol_subscribe(&mut next, &filter, v5, 0).await, 0);
        assert_eq!(broker.handler.observer_count(), 1);
    }
}

#[test]
fn shutdown_cancels_pending_blocklist_installation() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .max_blocking_threads(1)
        .build()
        .unwrap();
    runtime.block_on(async {
        let broker = start_broker_with_heartbeat(None).await;
        let (key, token) = observer_identity();
        let user = format!("v1_{key}");
        let mut peer = connect(broker.port, "live", &user, &token).await;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("blocked");
        std::fs::write(&path, &key).unwrap();

        // Occupy the only blocking worker so shutdown wins before file I/O.
        let (release, wait) = std::sync::mpsc::channel();
        let worker = tokio::task::spawn_blocking(move || wait.recv());
        let reload = broker.handler.reload_blocklist(&path);
        tokio::pin!(reload);
        assert!(futures_util::poll!(&mut reload).is_pending());
        broker.handler.ingress().stop();
        release.send(()).unwrap();
        worker.await.unwrap().unwrap();
        assert_eq!(
            reload.await.unwrap_err().kind(),
            std::io::ErrorKind::Interrupted
        );
        let filter = format!("meshcore/STO/{key}/error");
        assert_eq!(subscribe(&mut peer, 1, &filter).await, 0);
        peer.close(None).await.unwrap();
        wait_session_ended(&broker, "live").await;
    });
}

/// Run the real broker binary, optionally leave a live or persistent offline
/// MQTT session behind, send SIGTERM, and require a clean exit that reaches
/// the end of shutdown (after integration cleanup) within an external limit.
async fn sigterm_case(session: Option<bool>) {
    let port = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    // Runtime-generated credential: no secret literal in test code.
    let password = format!("shutdown-{}", uuid::Uuid::new_v4());
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("config.yaml");
    std::fs::write(
        &config,
        format!(
            "mqtt:\n  ws_port: {port}\n  host: 127.0.0.1\n\
             broker:\n  stats_log: false\n\
             auth:\n  expected_audience: integration\n\
             subscribers:\n  default_max_connections: 4\n  users:\n    \
             - username: reader\n      password: {password}\n      role: 1\n\
             iata:\n  allowlist_enabled: true\n\
             allowed_iata:\n  STO: {{}}\n"
        ),
    )
    .unwrap();
    let log = dir.path().join("broker.log");
    let mut child = std::process::Command::new(env!("CARGO_BIN_EXE_meshcore-mqtt-broker"))
        .env("MESHCORE_CONFIG", &config)
        .stdout(std::fs::File::create(&log).unwrap())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let ready = async {
        while tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .is_err()
        {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    };
    timeout(Duration::from_secs(20), ready)
        .await
        .expect("broker did not start");
    let mut live = None;
    match session {
        None => {}
        Some(true) => {
            let mut socket = connect(port, "shutdown-live", "reader", &password).await;
            assert_eq!(subscribe(&mut socket, 1, "meshcore/#").await, 0);
            live = Some(socket);
        }
        Some(false) => {
            let mut socket = persistent_connect(
                port,
                "shutdown-offline",
                "reader",
                &password,
                false,
                false,
                false,
            )
            .await;
            assert_eq!(subscribe(&mut socket, 1, "meshcore/#").await, 0);
            socket.close(None).await.unwrap();
            drop(socket);
            // Let the broker notice the close and keep the session offline.
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
    }
    let status = std::process::Command::new("kill")
        .args(["-TERM", &child.id().to_string()])
        .status()
        .unwrap();
    assert!(status.success());
    let exited = tokio::task::spawn_blocking(move || {
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        loop {
            if let Some(status) = child.try_wait().unwrap() {
                return Some(status);
            }
            if std::time::Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    })
    .await
    .unwrap();
    drop(live);
    let output = std::fs::read_to_string(&log).unwrap();
    let status =
        exited.unwrap_or_else(|| panic!("broker hung after SIGTERM ({session:?}):\n{output}"));
    assert!(status.success(), "exit {status:?} ({session:?}):\n{output}");
    assert!(
        output.contains("shutdown: broker stopped"),
        "shutdown did not finish ({session:?}):\n{output}"
    );
}

#[tokio::test]
async fn sigterm_shutdown_without_sessions_exits_cleanly() {
    sigterm_case(None).await;
}

#[tokio::test]
async fn sigterm_shutdown_with_a_live_session_exits_cleanly() {
    sigterm_case(Some(true)).await;
}

#[tokio::test]
async fn sigterm_shutdown_with_a_persistent_offline_session_exits_cleanly() {
    sigterm_case(Some(false)).await;
}

/// MQTT 5 CONNECT for a persistent session (60 s expiry) with Receive
/// Maximum 1, expecting the given Session Present flag.
async fn receive_max_one_connect(broker: &Broker, name: &str, present: bool) -> Socket {
    let mut s = websocket_path(broker.port, "/mqtt").await;
    let mut body = b"\0\x04MQTT\x05\xc0\0\x1e".to_vec();
    body.extend([8, 0x11, 0, 0, 0, 60, 0x21, 0, 1]);
    for value in [name, "full", broker.password.as_str()] {
        put_utf8(&mut body, value);
    }
    s.send(Message::Binary(packet(0x10, body).into()))
        .await
        .unwrap();
    let ack = read_packet(&mut s).await;
    let (_, n) = decode_remaining(&ack[1..]);
    assert_eq!(&ack[1 + n..3 + n], &[u8::from(present), 0]);
    s
}

#[tokio::test]
async fn mqtt5_negative_pubrec_ends_the_exchange_and_frees_credit() {
    use rmqtt::codec::types::QoS;
    use rmqtt::types::From;
    let broker = start_broker_with_heartbeat(None).await;
    let name = "negative-pubrec";
    let topic = format!("meshcore/STO/{}/vendor/extension", observer_identity().0);
    let mut first = receive_max_one_connect(&broker, name, false).await;
    assert_eq!(protocol_subscribe(&mut first, &topic, true, 2).await, 2);
    let dest = session(&broker, name).await;
    let send = |payload: &'static [u8]| {
        let scx = broker.scx.clone();
        let id = dest.id.clone();
        let topic = topic.clone();
        async move {
            scx.extends
                .shared()
                .await
                .forwards(
                    None,
                    From::from_system(id),
                    local_publish(&topic, QoS::ExactlyOnce, payload),
                )
                .await
                .unwrap();
        }
    };

    // Reject the first QoS 2 delivery with PUBREC 0x97 (Quota exceeded).
    send(b"rejected").await;
    let rejected = read_packet(&mut first).await;
    assert_eq!(rejected[0], 0x34);
    let rejected_id = wire_packet_id(&rejected);
    let mut pubrec = rejected_id.to_be_bytes().to_vec();
    pubrec.push(0x97);
    first
        .send(Message::Binary(packet(0x50, pubrec).into()))
        .await
        .unwrap();

    // The single delivery credit is free again: the next publication goes
    // out, and no PUBREL is sent for the rejected packet.
    send(b"second").await;
    let second = read_packet(&mut first).await;
    assert_eq!(
        second[0], 0x34,
        "expected the next PUBLISH, got {second:02x?}"
    );
    assert!(second.ends_with(b"second"));
    let second_id = wire_packet_id(&second);
    assert_no_packet(&mut first).await;

    // Resume before acknowledging the second: only it is retransmitted.
    drop(first);
    timeout(Duration::from_secs(2), async {
        while dest.connected().await.unwrap() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let mut resumed = receive_max_one_connect(&broker, name, true).await;
    let replay = read_packet(&mut resumed).await;
    assert_eq!(
        replay[0], 0x3c,
        "expected a DUP QoS 2 PUBLISH, got {replay:02x?}"
    );
    assert_eq!(wire_packet_id(&replay), second_id);
    assert!(replay.ends_with(b"second"));
    assert_no_packet(&mut resumed).await;

    // A successful PUBREC still leads to PUBREL and PUBCOMP.
    resumed
        .send(Message::Binary(
            packet(0x50, second_id.to_be_bytes().to_vec()).into(),
        ))
        .await
        .unwrap();
    let pubrel = read_packet(&mut resumed).await;
    assert_eq!(pubrel[0], 0x62);
    let (_, n) = decode_remaining(&pubrel[1..]);
    assert_eq!(&pubrel[1 + n..3 + n], &second_id.to_be_bytes());
    resumed
        .send(Message::Binary(
            packet(0x70, second_id.to_be_bytes().to_vec()).into(),
        ))
        .await
        .unwrap();
    send(b"third").await;
    let third = read_packet(&mut resumed).await;
    assert_eq!(third[0], 0x34);
    assert!(third.ends_with(b"third"));
}

/// MQTT 5 DISCONNECT then transport close. Reason 0x04 (Disconnect with
/// Will Message) must publish the Will through the normal checks exactly
/// once; reason 0x00 (normal disconnection) must suppress it.
async fn check_disconnect_reason_will(reason: u8, expect_will: bool) {
    let sink = Arc::new(RecordingTarget::default());
    sink.connected.store(true, Ordering::Release);
    let target = TargetBridge::with_sink(sink.clone());
    let mesh = MeshcoreIoRuntime::with_poster(
        MeshcoreIoConfig {
            enabled: true,
            ..Default::default()
        },
        Arc::new(NoopPoster),
        false,
    );
    let broker = start_configured(
        None,
        Some(target.clone()),
        Some(mesh.clone()),
        None,
        4096,
        Default::default(),
    )
    .await;
    let (key, token) = observer_identity();
    let user = format!("v1_{key}");
    let topic = format!("meshcore/STO/{key}/status");
    let status = |s: &str| format!(r#"{{"origin_id":"{key}","status":"{s}"}}"#).into_bytes();
    let online = status("online");
    let offline = status("offline");
    let mut sub = connect(broker.port, "reader", "full", &broker.password).await;
    assert_eq!(subscribe(&mut sub, 1, &topic).await, 0);
    let mut peer = websocket(broker.port).await;
    let packet = mqtt_connect_v5_with_will("owner", &user, &token, &topic, &offline, true);
    peer.send(Message::Binary(packet.into())).await.unwrap();
    assert_eq!(read_packet(&mut peer).await[3], 0);
    publish_observer(&mut peer, true, &topic, &online).await;
    assert_eq!(decode_publish(&read_packet(&mut sub).await).1, online);
    // DISCONNECT: fixed header 0xE0, remaining length 1, reason code.
    peer.send(Message::Binary(vec![0xe0, 0x01, reason].into()))
        .await
        .unwrap();
    peer.close(None).await.ok();
    drop(peer);
    timeout(Duration::from_secs(5), async {
        while broker.handler.observer_count() != 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let mut expected = vec![(topic.clone(), online, false)];
    if expect_will {
        assert_eq!(decode_publish(&read_packet(&mut sub).await).1, offline);
        expected.push((topic, offline, false));
    }
    assert_no_packet(&mut sub).await;
    assert_eq!(mesh.stats().ingress_pending, expected.len());
    target.stop().await;
    assert_eq!(*sink.writes.lock().unwrap(), expected);
    mesh.stop().await;
}

#[tokio::test]
async fn mqtt5_disconnect_with_will_message_publishes_the_will_once() {
    check_disconnect_reason_will(0x04, true).await;
}

#[tokio::test]
async fn mqtt5_normal_disconnect_suppresses_the_will() {
    check_disconnect_reason_will(0x00, false).await;
}

/// QoS 2 observer PUBLISH with an explicit packet ID and DUP flag.
fn observer_qos2(v5: bool, topic: &str, id: u16, dup: bool, payload: &[u8]) -> Vec<u8> {
    let mut body = Vec::new();
    put_utf8(&mut body, topic);
    body.extend(id.to_be_bytes());
    if v5 {
        body.push(0);
    }
    body.extend_from_slice(payload);
    packet(if dup { 0x3c } else { 0x34 }, body)
}

/// Read a PUBREC/PUBCOMP-style acknowledgement and check type, ID and that
/// any MQTT 5 reason code is success.
async fn expect_ack(socket: &mut Socket, kind: u8, id: u16) {
    let ack = read_packet(socket).await;
    assert_eq!(ack[0], kind, "expected {kind:#04x}, got {ack:02x?}");
    let (_, n) = decode_remaining(&ack[1..]);
    assert_eq!(&ack[1 + n..3 + n], &id.to_be_bytes());
    assert_eq!(
        ack.get(3 + n).copied().unwrap_or(0),
        0,
        "negative ack {ack:02x?}"
    );
}

async fn inbound_qos2_resume_case(v5: bool) {
    let sink = Arc::new(RecordingTarget::default());
    sink.connected.store(true, Ordering::Release);
    let target = TargetBridge::with_sink(sink.clone());
    let broker = start_broker_with_integrations(None, Some(target.clone()), None).await;
    let (key, token) = observer_identity();
    let user = format!("v1_{key}");
    let topic = format!("meshcore/STO/{key}/status");
    let status =
        |n: u8| format!(r#"{{"origin_id":"{key}","status":"online","n":{n}}}"#).into_bytes();
    let mut sub = connect(broker.port, "qos2-watch", "full", &broker.password).await;
    assert_eq!(subscribe(&mut sub, 1, &topic).await, 0);
    let client = format!("qos2-publisher-{v5}");

    // Lost acknowledgement: PUBLISH is delivered, PUBREC never read.
    let mut first = persistent_connect(broker.port, &client, &user, &token, v5, false, false).await;
    first
        .send(Message::Binary(
            observer_qos2(v5, &topic, 7, false, &status(1)).into(),
        ))
        .await
        .unwrap();
    assert_eq!(decode_publish(&read_packet(&mut sub).await).1, status(1));
    drop(first);
    let owner = session(&broker, &client).await;
    timeout(Duration::from_secs(2), async {
        while owner.connected().await.unwrap() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();

    // Resume and resend with DUP and the original ID: PUBREC, no redelivery.
    let mut resumed =
        persistent_connect(broker.port, &client, &user, &token, v5, false, true).await;
    resumed
        .send(Message::Binary(
            observer_qos2(v5, &topic, 7, true, &status(1)).into(),
        ))
        .await
        .unwrap();
    expect_ack(&mut resumed, 0x50, 7).await;
    assert_no_packet(&mut sub).await;
    resumed
        .send(Message::Binary(
            packet(0x62, 7u16.to_be_bytes().to_vec()).into(),
        ))
        .await
        .unwrap();
    expect_ack(&mut resumed, 0x70, 7).await;

    // After completion the ID is free for a new publication.
    resumed
        .send(Message::Binary(
            observer_qos2(v5, &topic, 7, false, &status(2)).into(),
        ))
        .await
        .unwrap();
    expect_ack(&mut resumed, 0x50, 7).await;
    assert_eq!(decode_publish(&read_packet(&mut sub).await).1, status(2));
    // Leave this exchange pending, then start a fresh session.
    drop(resumed);
    timeout(Duration::from_secs(2), async {
        while session(&broker, &client).await.connected().await.unwrap() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let mut fresh = persistent_connect(broker.port, &client, &user, &token, v5, true, false).await;
    fresh
        .send(Message::Binary(
            observer_qos2(v5, &topic, 7, false, &status(3)).into(),
        ))
        .await
        .unwrap();
    expect_ack(&mut fresh, 0x50, 7).await;
    assert_eq!(decode_publish(&read_packet(&mut sub).await).1, status(3));
    assert_no_packet(&mut sub).await;

    target.stop().await;
    let writes: Vec<_> = sink
        .writes
        .lock()
        .unwrap()
        .iter()
        .map(|w| w.1.clone())
        .collect();
    assert_eq!(writes, vec![status(1), status(2), status(3)]);
}

#[tokio::test]
async fn mqtt311_resumed_publisher_qos2_duplicate_is_suppressed() {
    inbound_qos2_resume_case(false).await;
}

#[tokio::test]
async fn mqtt5_resumed_publisher_qos2_duplicate_is_suppressed() {
    inbound_qos2_resume_case(true).await;
}

/// A local QoS 2 publication created now with a one-second MQTT 5 Message
/// Expiry Interval.
fn expiring_qos2(topic: &str, data: &'static [u8]) -> rmqtt::types::Publish {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    let publish: rmqtt::types::Publish = rmqtt::types::CodecPublish {
        topic: topic.to_owned().into(),
        payload: Bytes::from_static(data),
        qos: rmqtt::codec::types::QoS::ExactlyOnce,
        retain: false,
        dup: false,
        packet_id: None,
        properties: Some(rmqtt::codec::v5::PublishProperties {
            message_expiry_interval: std::num::NonZeroU32::new(1),
            ..Default::default()
        }),
    }
    .into();
    publish.create_time(now)
}

#[tokio::test]
async fn mqtt5_started_qos2_exchange_survives_message_expiry_on_resume() {
    use rmqtt::types::From;
    let broker = start_broker_with_heartbeat(None).await;
    let name = "expiry-qos2";
    let topic = format!("meshcore/STO/{}/vendor/extension", observer_identity().0);
    let mut first = persistent_connect(
        broker.port,
        name,
        "full",
        broker.password.as_str(),
        true,
        false,
        false,
    )
    .await;
    assert_eq!(protocol_subscribe(&mut first, &topic, true, 2).await, 2);
    let dest = session(&broker, name).await;
    let forward = |publish: rmqtt::types::Publish| {
        let scx = broker.scx.clone();
        let id = dest.id.clone();
        async move {
            scx.extends
                .shared()
                .await
                .forwards(None, From::from_system(id), publish)
                .await
                .unwrap();
        }
    };

    // Sent, never acknowledged: the exchange has started.
    forward(expiring_qos2(&topic, b"started")).await;
    let started = read_packet(&mut first).await;
    assert_eq!(started[0], 0x34);
    let started_id = wire_packet_id(&started);
    // Control: already past PUBREC, waiting for PUBCOMP.
    forward(expiring_qos2(&topic, b"received")).await;
    let received = read_packet(&mut first).await;
    let received_id = wire_packet_id(&received);
    first
        .send(Message::Binary(
            packet(0x50, received_id.to_be_bytes().to_vec()).into(),
        ))
        .await
        .unwrap();
    assert_eq!(read_packet(&mut first).await[0], 0x62);
    drop(first);
    timeout(Duration::from_secs(2), async {
        while dest.connected().await.unwrap() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    // Queued while offline and never sent: still discarded once expired.
    forward(expiring_qos2(&topic, b"queued")).await;
    // Resume after message expiry, well before session expiry.
    tokio::time::sleep(Duration::from_millis(2_100)).await;
    let mut resumed = persistent_connect(
        broker.port,
        name,
        "full",
        broker.password.as_str(),
        true,
        false,
        true,
    )
    .await;

    let mut replay = None;
    let mut rerelease = false;
    for _ in 0..2 {
        let p = read_packet(&mut resumed).await;
        match p[0] {
            0x3c => replay = Some(p),
            0x62 => {
                let (_, n) = decode_remaining(&p[1..]);
                assert_eq!(&p[1 + n..3 + n], &received_id.to_be_bytes());
                rerelease = true;
            }
            other => panic!("unexpected packet {other:#04x}: {p:02x?}"),
        }
    }
    assert!(rerelease, "PUBREL was not resent for the received exchange");
    let replay = replay.expect("the started QoS 2 PUBLISH was not retransmitted");
    assert_eq!(wire_packet_id(&replay), started_id);
    assert!(replay.ends_with(b"started"));

    resumed
        .send(Message::Binary(
            packet(0x70, received_id.to_be_bytes().to_vec()).into(),
        ))
        .await
        .unwrap();
    resumed
        .send(Message::Binary(
            packet(0x50, started_id.to_be_bytes().to_vec()).into(),
        ))
        .await
        .unwrap();
    let pubrel = read_packet(&mut resumed).await;
    assert_eq!(pubrel[0], 0x62);
    let (_, n) = decode_remaining(&pubrel[1..]);
    assert_eq!(&pubrel[1 + n..3 + n], &started_id.to_be_bytes());
    resumed
        .send(Message::Binary(
            packet(0x70, started_id.to_be_bytes().to_vec()).into(),
        ))
        .await
        .unwrap();
    // The expired queued message was never sent and stays discarded.
    assert_no_packet(&mut resumed).await;
}

/// CONNECT with explicit lifetime: MQTT 3.1.1 uses `clean`; MQTT 5 uses
/// Clean Start = `clean` and Session Expiry Interval = `expiry` seconds.
/// Returns the socket and the CONNACK Session Present flag.
async fn lifetime_connect(
    broker: &Broker,
    id: &str,
    v5: bool,
    clean: bool,
    expiry: u32,
) -> (Socket, bool) {
    let mut s = websocket_path(broker.port, if v5 { "/mqtt" } else { "/" }).await;
    let mut body = b"\0\x04MQTT".to_vec();
    body.extend([if v5 { 5 } else { 4 }, 0xc0 | (u8::from(clean) << 1), 0, 30]);
    if v5 {
        body.push(5);
        body.push(0x11);
        body.extend(expiry.to_be_bytes());
    }
    for t in [id, "full", broker.password.as_str()] {
        put_utf8(&mut body, t);
    }
    s.send(Message::Binary(packet(0x10, body).into()))
        .await
        .unwrap();
    let ack = read_packet(&mut s).await;
    let (_, n) = decode_remaining(&ack[1..]);
    assert_eq!(ack[0], 0x20);
    assert_eq!(ack[2 + n], 0, "CONNACK refused for {id}");
    (s, ack[1 + n] == 1)
}

/// Replace a live, subscribed session holding one unacknowledged QoS 1
/// delivery with the same username and client ID requesting resume.
/// Returns whether the session was resumed with its state.
async fn takeover_transfers_state(v5: bool, original: (bool, u32)) -> bool {
    use rmqtt::codec::types::QoS;
    use rmqtt::types::From;
    let broker = start_broker_with_heartbeat(None).await;
    let id = format!("takeover-{v5}-{}-{}", original.0, original.1);
    let topic = format!("meshcore/STO/{}/vendor/extension", observer_identity().0);
    let (mut first, present) = lifetime_connect(&broker, &id, v5, original.0, original.1).await;
    assert!(!present);
    assert_eq!(protocol_subscribe(&mut first, &topic, v5, 1).await, 1);
    let dest = session(&broker, &id).await;
    broker
        .scx
        .extends
        .shared()
        .await
        .forwards(
            None,
            From::from_system(dest.id.clone()),
            local_publish(&topic, QoS::AtLeastOnce, b"pending"),
        )
        .await
        .unwrap();
    assert_eq!(read_packet(&mut first).await[0] & 0xf0, 0x30);

    // The replacement asks to resume a persistent session.
    let (mut second, present) = lifetime_connect(&broker, &id, v5, false, 60).await;
    drop(first);
    if !present {
        // Nothing transferred: no retransmission, no subscription.
        assert_no_packet(&mut second).await;
        let replacement = session(&broker, &id).await;
        broker
            .scx
            .extends
            .shared()
            .await
            .forwards(
                None,
                From::from_system(replacement.id.clone()),
                local_publish(&topic, QoS::AtMostOnce, b"after"),
            )
            .await
            .ok();
        assert_no_packet(&mut second).await;
        return false;
    }
    // Resumed: the inflight delivery is retransmitted and the subscription works.
    let replay = read_packet(&mut second).await;
    assert_eq!(
        replay[0] & 0xf8,
        0x38,
        "expected a DUP QoS 1 PUBLISH, got {replay:02x?}"
    );
    assert!(replay.ends_with(b"pending"));
    true
}

#[tokio::test]
async fn takeover_never_restores_a_temporary_live_session() {
    // MQTT 3.1.1 Clean Session=1, and MQTT 5 Session Expiry Interval=0 with
    // either Clean Start value.
    assert!(!takeover_transfers_state(false, (true, 0)).await);
    assert!(!takeover_transfers_state(true, (false, 0)).await);
    assert!(!takeover_transfers_state(true, (true, 0)).await);
}

#[tokio::test]
async fn takeover_still_resumes_a_persistent_live_session() {
    assert!(takeover_transfers_state(false, (false, 0)).await);
    assert!(takeover_transfers_state(true, (false, 60)).await);
    // MQTT 5 Clean Start=1 with a positive expiry establishes a persistent session.
    assert!(takeover_transfers_state(true, (true, 60)).await);
}

/// Per-account regions and `{A,B}` level sets, as in the reference broker:
/// wildcard subscriptions are admitted but deliver only the listed regions,
/// and a filter that cannot deliver anything is refused with SUBACK 0x80.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn regions_and_level_sets_limit_delivery_and_subscription() {
    let broker = start_broker_with_heartbeat(None).await;
    let mut west = connect(
        broker.port,
        "regions-west",
        "west",
        broker.password.as_str(),
    )
    .await;
    let mut pairs = connect(
        broker.port,
        "regions-pairs",
        "pairs",
        broker.password.as_str(),
    )
    .await;
    let mut full = connect(
        broker.port,
        "regions-full",
        "full",
        broker.password.as_str(),
    )
    .await;
    // Admitted: overlaps a grant within the account's regions.
    assert_eq!(subscribe(&mut west, 1, "meshcore/#").await, 0);
    assert_eq!(subscribe(&mut west, 2, "heartbeat/").await, 0);
    assert_eq!(subscribe(&mut pairs, 1, "meshcore/+/+/+").await, 0);
    assert_eq!(subscribe(&mut full, 1, "meshcore/#").await, 0);
    // Refused without closing: outside the regions or the set.
    assert_eq!(subscribe(&mut west, 3, "meshcore/STO/#").await, 0x80);
    assert_eq!(
        subscribe(&mut pairs, 2, "meshcore/STO/+/packets").await,
        0x80
    );
    assert_eq!(
        subscribe(&mut pairs, 3, "meshcore/GOT/+/status").await,
        0x80
    );

    let (sto_key, sto_token) = observer_with_seed(31);
    let (got_key, got_token) = observer_with_seed(32);
    let mut sto = connect(
        broker.port,
        "regions-sto",
        &format!("v1_{sto_key}"),
        &sto_token,
    )
    .await;
    let mut got = connect(
        broker.port,
        "regions-got",
        &format!("v1_{got_key}"),
        &got_token,
    )
    .await;
    let sto_packets = format!("meshcore/STO/{sto_key}/packets");
    let got_packets = format!("meshcore/GOT/{got_key}/packets");
    let got_status = format!("meshcore/GOT/{got_key}/status");
    let body = |key: &str| format!(r#"{{"origin_id":"{key}"}}"#);

    publish(&mut sto, &sto_packets, body(&sto_key).as_bytes()).await;
    // An account without regions still receives every region.
    assert_eq!(decode_publish(&read_packet(&mut full).await).0, sto_packets);
    assert_no_packet(&mut west).await;
    assert_no_packet(&mut pairs).await;

    publish(&mut got, &got_packets, body(&got_key).as_bytes()).await;
    assert_eq!(decode_publish(&read_packet(&mut full).await).0, got_packets);
    assert_eq!(decode_publish(&read_packet(&mut west).await).0, got_packets);
    assert_eq!(
        decode_publish(&read_packet(&mut pairs).await).0,
        got_packets
    );

    // The set grants packets only; status in the same region is not sent.
    publish(&mut got, &got_status, body(&got_key).as_bytes()).await;
    assert_eq!(decode_publish(&read_packet(&mut west).await).0, got_status);
    assert_no_packet(&mut pairs).await;
}

/// Descriptor exhaustion makes `accept()` fail. That is transient: the real
/// binary must log it, keep its listener and serve `/status` again once
/// descriptors are free, instead of shutting down and losing all state.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn frontend_accept_errors_do_not_stop_the_broker() {
    let port = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("config.yaml");
    std::fs::write(
        &config,
        format!(
            "mqtt:\n  ws_port: {port}\n  host: 127.0.0.1\n\
             broker:\n  stats_log: false\n\
             auth:\n  expected_audience: integration\n\
             subscribers:\n  default_max_connections: 4\n\
             iata:\n  allowlist_enabled: true\n\
             allowed_iata:\n  STO: {{}}\n"
        ),
    )
    .unwrap();
    let log = dir.path().join("broker.log");
    // A low descriptor limit so a modest number of idle connections
    // exhausts it. Loopback peers are exempt from the per-address header
    // cap, so every connection reaches accept().
    let mut child = std::process::Command::new("sh")
        .args(["-c", "ulimit -n 64 && exec \"$0\""])
        .arg(env!("CARGO_BIN_EXE_meshcore-mqtt-broker"))
        .env("MESHCORE_CONFIG", &config)
        .stdout(std::fs::File::create(&log).unwrap())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let status = || async {
        let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", port)).await?;
        tokio::io::AsyncWriteExt::write_all(
            &mut stream,
            b"GET /status HTTP/1.1\r\nHost: localhost\r\n\r\n",
        )
        .await?;
        let mut reply = Vec::new();
        tokio::io::AsyncReadExt::read_to_end(&mut stream, &mut reply).await?;
        Ok::<_, std::io::Error>(reply.starts_with(b"HTTP/1.1 200 "))
    };
    timeout(Duration::from_secs(20), async {
        while !matches!(status().await, Ok(true)) {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("broker never served /status");

    // Hold more idle connections than the broker has descriptors left.
    let mut idle = Vec::new();
    for _ in 0..120 {
        if let Ok(Ok(stream)) = timeout(
            Duration::from_millis(500),
            tokio::net::TcpStream::connect(("127.0.0.1", port)),
        )
        .await
        {
            idle.push(stream);
        }
    }
    let exhausted = timeout(Duration::from_secs(10), async {
        while !std::fs::read_to_string(&log)
            .unwrap_or_default()
            .contains("frontend accept failed")
        {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await;
    drop(idle);

    let recovered = timeout(Duration::from_secs(10), async {
        while !matches!(status().await, Ok(true)) {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await;
    let still_running = child.try_wait().unwrap().is_none();
    let _ = child.kill();
    let _ = child.wait();
    let output = std::fs::read_to_string(&log).unwrap_or_default();
    assert!(
        exhausted.is_ok(),
        "descriptor exhaustion was not reached:\n{output}"
    );
    assert!(
        still_running,
        "broker exited after accept errors:\n{output}"
    );
    assert!(
        recovered.is_ok(),
        "/status did not recover after accept errors:\n{output}"
    );
}
