# MQTT clients and protocol

[Home](../README.md) · [All documentation](README.md)

## Connect a client

Any client supporting **MQTT 3.1.1 or MQTT 5 over WebSocket** can connect. For example, use an MQTT desktop client such as [MQTTX](https://mqttx.app/).

For the [local Docker setup](deployment.md#quick-start-with-docker-compose), use:

| Setting | Value |
| --- | --- |
| Connection type | MQTT over **WebSocket** (`ws`) |
| Host | `127.0.0.1` |
| Port | `8883` |
| WebSocket path | `/mqtt` (also supports `/`) |
| Username | `viewer` |
| Password | The password you set in `config.yaml` |
| MQTT version | 3.1.1 or 5 |
| TLS / SSL | **Off** for this local test |

After connecting, subscribe to:

| Topic | What you get |
| --- | --- |
| `heartbeat/` | Periodic broker heartbeat (normally every 30 seconds) |
| `meshcore/#` | Public MeshCore messages available to your account |
| `meshcore/JKG/#` | Public messages for the JKG area, if they are being published |

You can also subscribe to an individual device topic. The normal topic structure is:

```text
meshcore/<IATA>/<64-character-public-key>/<subtopic>
```

Common subtopics include `status`, `packets`, and `neighbors`. A heartbeat confirms that the connection and that topic's permissions work. To receive telemetry, an observer must be publishing and your [policy](policies.md) must permit the messages.

**Important:** A normal TCP-only MQTT connection will not work. This broker's client-facing listener supports **MQTT over WebSocket**, not ordinary MQTT over TCP. Port `8883` is just the default port number here; **it does not mean TLS is enabled**.

### Connect a MeshCore observer

Configure the observer to use the broker's WebSocket URL (for a public deployment, `wss://YOUR_HOST/mqtt`), its own signed MeshCore credentials and an allowed primary IATA. The broker's `auth.expected_audience` must match the token audience. Observer firmware supplies the signed identity; do not create an ordinary subscriber account for the observer. Exact setup menus depend on the firmware. See [configuration](configuration.md) for the broker-side settings and the authentication contract below for client implementations.

## Protocol reference

The following sections describe the wire contract for developers implementing MQTT clients. Both MQTT versions use the same MeshCore topic and authorization rules. Request the mqtt WebSocket subprotocol; use WSS through a trusted TLS proxy in production.

## Authentication and sessions

Subscribers use configured username/password; MQTT 3.1.1 rejection uses CONNACK 5 and MQTT 5 Not Authorized (0x87). A connection limit applies per account; no anonymous access.

Observers use username `v1_<64-hex-public-key>` and the signed token as MQTT password. The prefix is lowercase v1_; key is normalized to uppercase. MeshCore-specific token:
- Three dot-separated components. Header and claims are unpadded base64url JSON.
- Header alg must be Ed25519 and typ JWT. Claims publicKey matches the username key (ASCII-insensitive); iat required integer Unix seconds; optional exp integer Unix seconds by default; aud must match configured nonempty audience.
- Signature is **64 bytes encoded as 128 hexadecimal characters**, not a standard base64url JWT signature. Verify Ed25519 over the literal first component, dot and literal second component.
- Observer tokens are limited to 4096 bytes. Require a positive integer iat. Set auth.require_exp to true to require exp. When supplied, exp must be an integer at least as large as iat. Reject now > exp. By default exp minus iat may be at most seven days. The future clock ceiling defaults to unlimited. Set auth.max_iat_ahead_seconds to 300 to retain the previous policy. With unlimited skew, future-dated credentials may remain valid past seven days from login. By default a token without exp has no age cutoff unless auth.token_max_age_seconds is positive. Explicit null is always invalid. Missing exp with auth.require_exp enabled returns AUTH_INVALID_TOKEN.

Use firmware-generated credentials or compatible clients; never share private keys or live tokens. Ownership activation follows successful CONNACK transmission, not credential verification.

The embedded engine handles QoS (Quality of Service) 0, 1 and 2. A persistent MQTT session can resume only under the same exact authenticated username, including observer-key spelling. A live temporary session (MQTT 3.1.1 Clean Session=1, or MQTT 5 Session Expiry Interval 0) ends when it is taken over: the replacement gets Session Present=0 and inherits no subscriptions, queued messages or inflight packets. If another username reuses the client ID, the broker discards the old subscriptions, queued messages and inflight packets and returns Session Present false. The prior connection can still be disconnected. Use distinct client IDs. All session state is held in RAM and lost on restart.

## Topics

Concrete telemetry names are `meshcore/<IATA>/<PUBLIC_KEY>/<subtopic>`. The namespace is lowercase meshcore. The broker normalizes the primary IATA and public key to uppercase (except the special lowercase test area) and preserves the subtopic spelling. Empty or whitespace-only subtopic levels and wildcards in concrete names are rejected. Use configured primary IATA, not secondary alias or XXX placeholder. Subscribe to canonical spelling.

| Subtopic / topic | Publisher | Payload |
| --- | --- | --- |
| status | owning observer | JSON object with string `origin_id` matching key (ASCII case-insensitive) |
| packets | owning observer | JSON object; `origin_id` optional, must match if present; original radio bytes in `raw` |
| neighbors | owning observer | JSON object with origin_id; larger payload floor |
| `polling`, `telemetry`, `battery`, `pollkey` and other public extension subtopics | owning observer | JSON object with matching `origin_id`; application-level signature and freshness checks belong to consumers |
| `serial/commands` | authorized subscriber | arbitrary payload up to 4096 bytes; allowed primary IATA only |
| `serial/responses` | owning observer | three nonempty dot-separated base64url-shaped segments, up to 4096 bytes; shape, not signature, validated |
| error | broker | denial JSON |
| internal | broker-reserved | not client-publishable |
| raw | none | deprecated, denied |
| `heartbeat/` | broker | UTF-8 "Hjärtat slår", QoS 0, non-retained, immediately at start then every 30 seconds |
| `$SYS and $SYS/...` | broker/system | only permitted subscribers; no client publication |

The default JSON payload limit is 8192 bytes (mqtt.json_publish_max_bytes); neighbors messages allow at least 10240 bytes. The separate complete WebSocket message and MQTT packet limit defaults to 65536 bytes. Device timestamps are opaque application data. The broker does not order status by a device clock or retain timestamp history. An authorized offline Last Will generated at connection time must still be delivered after newer online updates.

Observers may subscribe to own error and serial/commands routes; serial requires permitted IATA and ownership. Delivery is restricted to exact authorized error and commands subtopics even where broader observer subscription filters were admitted. A stale observer can receive its own error notification, but not serial commands. See [subscriber policies](policies.md) for other clients.

## Retention and delivery

Retained messages are disabled. The broker accepts MQTT RETAIN=1 at the
protocol layer but treats every PUBLISH and Last Will as RETAIN=0 before
validation and routing, including empty payloads. No retained values are
stored or replayed; the store reports zero entries and zero bytes. MQTT 5
Retain As Published does not change this. For compatibility, MQTT 5 CONNACK
advertises Retain Available so clients can still connect with Will Retain=1.
This deliberately differs from standard MQTT retained-message semantics. Target MQTT always forwards with
RETAIN=0 and does not clear existing retained values on the remote broker.
Last Wills obey the same authorization, payload and integration rules. An MQTT 5 DISCONNECT with reason code 0x04 (Disconnect with Will Message) publishes the Will through those same checks; any other DISCONNECT reason discards it.
Ordinary MQTT session queues, QoS retransmissions and explicit MQTT 5 Message
Expiry Interval remain supported.

The broker checks every outgoing publication against the actual recipient's permissions, including live traffic, queued messages and retransmission. Earlier routing checks reduce unnecessary work but do not replace that final authorization. Shared subscriptions are disabled. Subscriber SUBACK does not guarantee visibility; a filter that overlaps none of the account's read grants or regions is refused with return code 0x80. Limits: 32 topic levels including empty, 128 unique subscriptions per session.

## Denials

Observer error topic is `meshcore/<IATA>/<PUBLIC_KEY>/error`. Notifications use QoS 0, are not retained, are limited to 768 bytes and are not guaranteed to arrive. Subscribe before publishing. JSON contains code, message, at (UTC ISO timestamp with milliseconds), optionally topic and iata. Long text may be shortened or omitted. Some errors trigger delayed socket closure. Authentication rejection happens before ordinary MQTT subscriptions are available; consult logs. See [error reference](operations.md#error-reference).

The broker validates the envelope, origin and selected constraints, not a complete firmware schema for every field. Treat payloads as untrusted. [External test clients](../tests/external/README.md) provide executable integration examples; [legacy wire matrix](../tests/fixtures/legacy-wire-matrix.json) records compatibility differences.

For implementation details, see the [MQTT source guide](../src/mqtt/README.md).

Sources: [JWT parser](../src/mqtt/auth/jwt.rs), [auth](../src/mqtt/auth/mod.rs), [publish](../src/mqtt/policy/publish.rs), [subscribe](../src/mqtt/policy/subscribe.rs), [delivery](../src/mqtt/policy/delivery.rs), [errors](../src/mqtt/errors.rs), [heartbeat](../src/mqtt/broker/heartbeat.rs).

## Client implementation references

These pinned sources describe the observed wire contract, not a claim that every deployed firmware has been tested:

- [Observer firmware payload builder](https://github.com/agessaman/MeshCore/blob/896655d48d0ff927783f1f5dd0c0a5c9bbeeb8ec/src/helpers/MQTTPayloadBuilder.cpp), [radio/status construction](https://github.com/agessaman/MeshCore/blob/896655d48d0ff927783f1f5dd0c0a5c9bbeeb8ec/src/helpers/bridges/MQTTBridge.cpp#L3542-L3556).
- [Packet Capture offline Will and online status](https://github.com/agessaman/meshcore-packet-capture/blob/122d959f047cb1750218abfadbab7e05bc6c9ba2/src/meshcore_packet_capture/packet_capture.py#L2708-L2720).
- [OffbandMesh packet envelope omits origin_id](https://github.com/OffbandMesh/meshcore-firmware/blob/92bc0c8c34837c7d44cc2b32f94dbdc5e2ed9f21/src/helpers/wifi_observer/MqttPayload.cpp#L249-L267).
- [Beacon dispatcher](https://github.com/MeshCore-Beacon/beacon-server/blob/90c9ac5473f7b694ed9c763aa752354e9e6ca3a3/internal/ingest/ingest.go#L420-L473), [status](https://github.com/MeshCore-Beacon/beacon-server/blob/90c9ac5473f7b694ed9c763aa752354e9e6ca3a3/internal/ingest/status.go#L152-L235), [packet parser](https://github.com/MeshCore-Beacon/beacon-server/blob/90c9ac5473f7b694ed9c763aa752354e9e6ca3a3/internal/ingest/packet.go#L285-L320).
- [Observer polling protocol](https://github.com/agessaman/MeshCore/blob/4da3e0a85f281ae6a422897e009ff21a78f74b29/POLLING_PROTOCOL.md), [remote serial bridge](https://github.com/Cisien/meshcoretomqtt/blob/9b4e022e298020ef3359b36d8c364931de058af5/bridge/remote_serial.py).

Offline session expiry is limited to five minutes for MQTT 3.1.1 and MQTT 5 (a shorter MQTT 5 request is honored). MQTT messages do not receive an implicit expiry interval. An explicit MQTT 5 Message Expiry Interval discards a queued message that was never sent, but a PUBLISH already sent and awaiting PUBACK or PUBREC is still retransmitted after a resume so the exchange can complete. Observers must use immediate Last Wills; a nonzero MQTT 5 Will Delay is rejected at CONNECT rather than silently losing a delayed Will after ownership is released.

The broker limits total online and offline MQTT sessions to 4096. Each session has a bounded internal mailbox before RMQTT's bounded delivery queue. Overload can drop subscriber delivery or refuse new sessions. Optional integrations consume ACL-accepted publications independently.

Observer JWTs and ADVERTs use strict Ed25519 verification, rejecting weak keys.

The broker reserves one kick slot independently of data traffic. Resumed inflight messages preserve packet IDs and are retransmitted within the new connection's receive limit. Inbound QoS 2 exchanges that have not reached PUBREL also survive a resume: a publisher that resends the PUBLISH with DUP and the original packet ID gets PUBREC, and subscribers and integrations see the publication once. A kick timeout does not remove a live session from the shared map.

Topic names and subscription filters, including configured policy filters, are limited to 256 UTF-8 bytes. Control characters are rejected before normalization. The same rules apply to Last Wills and resolved MQTT 5 aliases.

Charge observer PUBLISH and Wills once, before payload validation and integration offers. Reconnects do not reset credit. Exhaustion in enforce mode rejects the publication and closes the sender. An over-budget Will is suppressed. Subscriber commands and outbound delivery are exempt.
