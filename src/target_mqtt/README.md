# Target MQTT implementation

[Source map](../README.md) · [Operator guide](../../docs/integrations.md#target-mqtt)

The optional bridge forwards accepted observer telemetry to an independent broker. It intentionally offers at-most-once behavior, not a durable queue or remote delivery guarantee.

| File | Responsibility |
| --- | --- |
| [forwarding.rs](forwarding.rs) | `TargetBridge`, bounded FIFO, allowlist, counters and shutdown |
| [connection.rs](connection.rs) | `RumqttTarget` implements `TargetSink`, eventloop, TLS and reconnect |
| [types.rs](types.rs) | `TargetSink` trait, `TargetError`, `TargetStatus` |

## Data flow and ownership

`TargetBridge::start` returns None when disabled. Otherwise `RumqttTarget::connect` constructs rumqttc MQTT options, native TLS for mqtts, separately resolved credentials and a background eventloop. The outgoing packet limit is sized from `mqtt::policy::max_accepted_payload_bytes` plus the longest topic and MQTT framing, so every accepted message (including a raised `mqtt.json_publish_max_bytes`) can be encoded; a rejected encode would otherwise drop the connection. `TargetBridge` shares `Arc<Inner>` with a sink, atomics, queue and worker handle. `TargetSink` is the seam for deterministic test doubles.

`offer_publish_with_retain` checks the observer-key binding and public-topic boundary (default exact status/packets/neighbors, matching leaf case-insensitively while preserving topic; explicit opt-in for public extensions; reserved roots always excluded), readiness and queue capacity. A `ForwardMessage` owns topic, Bytes payload and a retain flag that is always false. The bounded Tokio mpsc FIFO (1000 pending in production) is drained by one `worker_loop`, preserving channel enqueue order. No worker waits in the MQTT ingress hook for the remote network.

The worker calls publish with a five-second timeout; successful outgoing writes increment success, failures increment dropped. A write callback is not a remote acknowledgement (QoS 0).

`TargetStatus` contains only the four fields used by the HTTP status response: enabled, connected, dropped messages and successful messages. `TargetBridge` retains no redundant destination URL, client ID or credential-bearing configuration after constructing its sink. Publish callers pass retain explicitly, but the bridge always forwards false so this bridge never creates retained values. Existing remote retained values are not cleared.

## Completion tracking

Rumqttc `Outgoing::Publish` does not identify the originating QoS 0 request. `ConnectionState` has one pending oneshot completion and the currently connected `AsyncClient`. The only forwarding worker submits via nonblocking `try_publish` under the same short lock that protects callbacks. If the caller times out and its slot is still abandoned, disconnect the state and signal the eventloop to replace the entire connection. No later write may consume the old callback. Every connection error discards the entire old client/eventloop and its slot before creating a fresh pair. No request IDs, FIFO callback tracker or replay across connection generations.

TLS verifies certificate chain and hostname; configuration forbids disabling validation. URL credentials are percent-decoded without form-style plus conversion. Reconnect is bounded by the configured period and can be disabled. Runtime status reads connection state and counters without exposing credentials.

`stop` takes the only sender (the admission gate) and joins the worker within a five-second drain deadline (otherwise aborts it), then aborts and joins the sink eventloop and clears its state. New admission stops immediately, but the connected worker may drain accepted messages until the deadline. Remaining pending messages are counted as dropped; shutdown is not a guarantee of successful transmission. Pending sends cannot become durable retries; restart discards everything locally. See [Target network tests](../../tests/target_network.rs) and [external TLS checks](../../tests/external/README.md).

The status response also includes `pendingMessages`, the active and queued count. Remote plaintext is rejected by configuration validation unless explicitly opted in.
