# Target MQTT module instructions

This directory owns the optional outbound MQTT bridge. Follow `src/AGENTS.md`
and preserve the independently persistent remote broker boundary.

- `connection.rs` owns URL credentials, mandatory TLS verification, rumqttc
  reconnects and event-loop shutdown. Preserve percent decoding (not form decoding) and separate nonempty credential overrides. Never log credentials or disable CA and
  hostname validation.
- `tracker.rs` pairs QoS 0 submissions with unlabelled outgoing callbacks in
  strict FIFO order. Register completion before channel submission, serialize association and release synchronous locks before waiting. A timed-out receiver stays queued until its own callback or connection cleanup;
  a request that never entered the channel removes only its own entry.
- `forwarding.rs` owns the bounded FIFO, exact topic allowlist, incoming
  RETAIN propagation, timeout/drop/success counters and bounded shutdown (queue close, bounded join/abort, sink stop; do not promise successful delivery of pending work). Only original accepted observer-owned exact status/packets/neighbors topics enter forwarding. Preserve nonblocking admission, one worker, 1000 pending production limit and five-second publish timeout. QoS 0 success means an outgoing write callback, not remote acknowledgement or durable receipt. Do not
  add retries, synthetic clears/expiry, persistence or parallel workers.
- Keep the bridge status limited to counters/flags used by `/status`; do not store a second copy of target credentials for unused metadata. Always pass the retain bit explicitly.
- Test disconnected admission, queue capacity, timeout cancellation, delayed
  callbacks, reconnect, shutdown and retained ordering; use the [external TLS check](../../tests/external/target-tls/README.md) for certificate and hostname boundaries. Run
  `tests/target_network.rs` for connection or forwarding changes.
