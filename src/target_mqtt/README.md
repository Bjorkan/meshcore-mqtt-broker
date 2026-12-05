# Target MQTT implementation

[Source map](../README.md) · [Operator guide](../../docs/integrations.md#target-mqtt)

The optional bridge forwards accepted observer telemetry to an independent broker. It intentionally offers at-most-once behavior, not a durable queue or remote delivery guarantee.

| File | Responsibility |
| --- | --- |
| [forwarding.rs](forwarding.rs) | `TargetBridge`, bounded FIFO, allowlist, counters and shutdown |
| [connection.rs](connection.rs) | `RumqttTarget` implements `TargetSink`, eventloop, TLS and reconnect |
| [tracker.rs](tracker.rs) | `WriteTracker` pairs QoS 0 outgoing events with submissions |
| [types.rs](types.rs) | `TargetSink` trait, `TargetError`, `TargetStatus` |

## Data flow and ownership

`TargetBridge::start` returns None when disabled. Otherwise `RumqttTarget::connect` constructs rumqttc MQTT options, native TLS for mqtts, separately resolved credentials and a background eventloop. `TargetBridge` shares `Arc<Inner>` with a sink, atomics, queue and worker handle. `TargetSink` is the seam for deterministic test doubles.

`offer_publish_with_retain` checks the exact observer-key/topic allowlist (status, packets, neighbors), readiness and queue capacity. A `ForwardMessage` owns topic, Bytes payload and original retain flag. The bounded Tokio mpsc FIFO (1000 pending in production) is drained by one `worker_loop`, preserving channel enqueue order. No worker waits in the MQTT ingress hook for the remote network.

The worker calls publish with a five-second timeout; successful outgoing writes increment success, failures increment dropped. A write callback is not a remote acknowledgement (QoS 0).

`TargetStatus` contains only the four fields used by the HTTP status response: enabled, connected, dropped messages and successful messages. `TargetBridge` retains no redundant destination URL, client ID or credential-bearing configuration after constructing its sink. All publish callers pass the original retain bit explicitly.

## Completion tracking

Rumqttc `Outgoing::Publish` does not identify the originating QoS 0 request. `WriteTracker` stores `VecDeque<(write ID, oneshot sender)>`; serialized submission registers a completion before handing a request to rumqttc. The eventloop resolves completions in order. Failed submission removes its own ID; connection errors drain outstanding completions. Preserve this pairing and ordering when modifying concurrency.

TLS verifies certificate chain and hostname; configuration forbids disabling validation. URL credentials are percent-decoded without form-style plus conversion. Reconnect is bounded by the configured period and can be disabled. Runtime status reads connection state and counters without exposing credentials.

`stop` marks stopping, closes the sender and joins the worker within a five-second drain deadline (otherwise aborts it), then stops the sink. Readiness checks reject pending sends after stopping begins; shutdown is not a guarantee of successful transmission. Pending sends cannot become durable retries; restart discards everything locally. See [Target network tests](../../tests/target_network.rs) and [external TLS checks](../../tests/external/README.md).
