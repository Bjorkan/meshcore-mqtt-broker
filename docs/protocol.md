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
- Header alg must be Ed25519 and typ JWT. Claims publicKey matches the username key (ASCII-insensitive); iat required integer Unix seconds; optional exp integer Unix seconds; aud must match configured nonempty audience.
- Signature is **64 bytes encoded as 128 hexadecimal characters**, not a standard base64url JWT signature. Verify Ed25519 over the literal first component, dot and literal second component.
- Expiry is rejected when now > exp; iat more than 300 seconds in the future is rejected; positive token_max_age_seconds adds an age limit. Zero does not disable expiry or future-clock checks.

Use firmware-generated credentials or compatible clients; never share private keys or live tokens. Ownership activation follows successful CONNACK transmission, not credential verification.

The embedded engine handles QoS (Quality of Service) 0, 1 and 2. A persistent MQTT session can resume only under the same exact authenticated username, including observer-key spelling. If another username reuses the client ID, the broker discards the old subscriptions, queued messages and inflight packets and returns Session Present false. The prior connection can still be disconnected. Use distinct client IDs. All session state is held in RAM and lost on restart.

## Topics

Concrete telemetry names are `meshcore/<IATA>/<PUBLIC_KEY>/<subtopic>`. The namespace is lowercase meshcore. The broker normalizes the primary IATA and public key to uppercase (except the special lowercase test area) and preserves the subtopic spelling. Empty or whitespace-only subtopic levels and wildcards in concrete names are rejected. Use configured primary IATA, not secondary alias or XXX placeholder. Subscribe to canonical spelling.

| Subtopic / topic | Publisher | Payload |
| --- | --- | --- |
| status | owning observer | JSON object with string `origin_id` matching key (ASCII case-insensitive) |
| packets | owning observer | JSON object with origin_id; radio bytes may be embedded |
| neighbors | owning observer | JSON object with origin_id; larger payload floor |
| other public extension subtopics | owning observer | same JSON origin validation |
| `serial/commands` | authorized subscriber | arbitrary payload up to 4096 bytes; allowed primary IATA only |
| `serial/responses` | owning observer | three nonempty dot-separated base64url-shaped segments, up to 4096 bytes; shape, not signature, validated |
| error | broker | denial JSON |
| internal | broker-reserved | not client-publishable |
| raw | none | deprecated, denied |
| `heartbeat/` | broker | UTF-8 "Hjärtat slår", QoS 0, non-retained, immediately at start then every 30 seconds |
| `$SYS and $SYS/...` | broker/system | only permitted subscribers; no client publication |

The default JSON payload limit is 8192 bytes (mqtt.json_publish_max_bytes); neighbors messages allow at least 10240 bytes. The separate complete WebSocket message and MQTT packet limit defaults to 65536 bytes. An authorized empty retained payload clears stored data without needing origin_id. The status freshness guard rejects device timestamps older than latest accepted for that key; equal passes, missing/unparseable skips. The `timestamp` field accepts positive epoch milliseconds (JSON number) or RFC 3339 date/time strings with an explicit timezone (for example `2026-01-02T03:04:05Z`). Numeric strings, offset-less dates, date-only and RFC 2822 strings are no longer interpreted; they skip freshness checks rather than rejecting the publication. The 48-hour receipt-age history is swept on subsequent valid status processing, not a retained-message expiry.

Observers may subscribe to own error and serial/commands routes; serial requires permitted IATA and ownership. Delivery is restricted to exact authorized error and commands subtopics even where broader observer subscription filters were admitted. A stale observer can receive its own error notification, but not serial commands. See [subscriber policies](policies.md) for other clients.

## Retention and delivery

A retained message is the last stored value for a topic. It can be delivered to a client when it subscribes, even if the original publisher is offline.

| Incoming publish | Effect on stored value |
| --- | --- |
| RETAIN=1, nonempty payload | Store or replace |
| RETAIN=0 | Leave any existing value unchanged |
| RETAIN=1, empty payload | Clear |

The broker honors an explicit MQTT 5 Message Expiry Interval. Otherwise there is no automatic 48-hour expiry or fixed topic-count cap. All retained data is lost on restart. Last Wills (messages sent on unexpected disconnection) obey the same authorization, freshness and integration rules; denied Wills are neither delivered nor retained. Retained commands may execute again after reconnect.

The broker checks every outgoing publication against the actual recipient's permissions, including live traffic, retained replay, queued messages and retransmission. Earlier routing checks reduce unnecessary work but do not replace that final authorization. Shared subscriptions are disabled. Subscriber SUBACK does not guarantee visibility. Limits: 32 topic levels including empty, 128 unique subscriptions per session.

## Denials

Observer error topic is `meshcore/<IATA>/<PUBLIC_KEY>/error`. Notifications use QoS 0, are not retained, are limited to 768 bytes and are not guaranteed to arrive. Subscribe before publishing. JSON contains code, message, at (UTC ISO timestamp with milliseconds), optionally topic and iata. Long text may be shortened or omitted. Some errors trigger delayed socket closure. Authentication rejection happens before ordinary MQTT subscriptions are available; consult logs. See [error reference](operations.md#error-reference).

The broker validates the envelope, origin and selected constraints, not a complete firmware schema for every field. Treat payloads as untrusted. [External test clients](../tests/external/README.md) provide executable integration examples; [legacy wire matrix](../tests/fixtures/legacy-wire-matrix.json) records compatibility differences.

For implementation details, see the [MQTT source guide](../src/mqtt/README.md).

Sources: [JWT parser](../src/mqtt/auth/jwt.rs), [auth](../src/mqtt/auth/mod.rs), [publish](../src/mqtt/policy/publish.rs), [subscribe](../src/mqtt/policy/subscribe.rs), [delivery](../src/mqtt/policy/delivery.rs), [errors](../src/mqtt/errors.rs), [heartbeat](../src/mqtt/broker/heartbeat.rs).
