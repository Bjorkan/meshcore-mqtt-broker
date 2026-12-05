# Current architecture

[Home](../README.md) · [All documentation](README.md)

This guide is for developers and reviewers. For user-facing behavior, read [protocol](protocol.md) and [subscriber policies](policies.md); for source navigation, see [module map](../src/README.md).

The broker runs as one Rust process. It embeds RMQTT 0.24.0 to handle MQTT protocol state, while the application's own modules handle MeshCore-specific authentication, authorization, integrations and the external HTTP/WebSocket listener. There is no database or distributed coordination.

The external frontend checks connection and message limits, determines trusted proxy addresses and serves /status. It forwards MQTT WebSocket traffic to the embedded engine on loopback.

```mermaid
flowchart TD
    Client[MQTT client] --> Frontend[HTTP and WebSocket frontend]
    Frontend --> RMQTT[Embedded RMQTT]
    Config[Validated immutable configuration] --> Auth[Credential verification]
    RMQTT --> Auth
    Auth --> Establish[CONNACK transmission]
    Establish --> Registry[ObserverRegistry]
    RMQTT --> ACL[Ingress authorization]
    Registry --> ACL
    ACL --> Store[Original retained storage]
    ACL --> Route[Early routing authorization]
    ACL --> Integrations[Independent outbound integrations]
    Store --> Replay[RetainAuthorize before enqueue]
    Route --> Queue[Session delivery queue]
    Replay --> Queue
    Queue --> Gate[BeforeDelivery: authorize and project or drop]
    Registry --> Gate
    Gate --> Client
```

## Follow a message through the broker

- Configuration compiles immutable policy definitions before admission. Authentication verifies subscriber password and reserves slot, or verifies observer JWT. Observer authentication does not own the key.
- ClientEstablished fires after CONNACK send succeeds, before normal session traffic starts. The handler checks generation currency and activates the single ObserverRegistry (key to exact RMQTT Id). Activation replaces/returns previous generation atomically; cleanup removes only exact generation. Kick displaced sessions outside synchronous locks.
- Subscribe admission is distinct from delivery. Concrete publish authorization validates namespace, key, IATA, shape/size and ownership. Last Wills follow equivalent constraints; denied Wills go to inaccessible sink. Device timestamps are application data, not a broker ordering rule.
- Router and RetainAuthorize reduce unnecessary work. BeforeDelivery is mandatory at actual destination send time, before packet-ID allocation and inflight registration, including retained, queued and resumed retransmissions. Redaction fails closed; original storage and integration input unmodified.
- Persistent-session transfer is bound to exact authenticated username. Cross-username collision resets subscriptions, queues and inflight state. Router relations carry exact generation.
- Shutdown stops admission and heartbeat, disconnects sessions with authorization active, joins tracked workers and drains bounded integration work subject to deadlines. Nothing survives restart.

## Limitations

The broker does not provide comprehensive data-loss prevention, durable delivery, high availability or public TLS termination. Retained storage is RAM-only with global and per-observer entry/byte budgets and no capacity eviction. A client-ID collision can disconnect another client. Topic and subscription bounds are enforced, but operators still need edge rate limits and memory monitoring.

At the reviewed post-PR-305 implementation, ClientEstablished uses a nonblocking per-client entry lock and skips activation on contention. A successful CONNACK could be followed by missing ownership if the current session loses that lock; this potential availability issue was identified by source review, not reproduced. Verify lock lifecycle before changes; do not treat the check as proof against all concurrent executions.

See [source module map](../src/README.md), [broker adapter](../src/mqtt/broker/README.md), [security](../SECURITY.md), [third-party notices](../THIRD_PARTY_NOTICES.md) and [development](development.md).
