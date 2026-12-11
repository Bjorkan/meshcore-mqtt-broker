# Target MQTT module instructions

This directory owns the optional outbound MQTT bridge. Follow `src/AGENTS.md`
and preserve the independently persistent remote broker boundary.

- `connection.rs` owns URL credentials, mandatory TLS verification, rumqttc
  reconnects and event-loop shutdown. Preserve percent decoding (not form decoding) and separate nonempty credential overrides. Never log credentials or disable CA and
  hostname validation.
- Use one pending QoS 0 completion slot in `ConnectionState`, not submission IDs or a callback FIFO. Nonblocking submission and callback consumption share one short lock. A timed-out receiver invalidates its abandoned slot and signals eventloop replacement; never reuse an old eventloop for new sends. Reconnect creates a fresh client/eventloop pair and discards old requests. Do not report queued requests as successful writes.
- `forwarding.rs` owns the bounded FIFO, public-topic boundary, incoming
  RETAIN normalization, timeout/drop/success counters and bounded shutdown (queue close, bounded join/abort, sink stop; do not promise successful delivery of pending work). Only original accepted observer-owned status/packets/neighbors enter forwarding by default; all public extensions require explicit opt-in. Exclude serial, internal, error and raw roots and descendants ASCII-case-insensitively. Preserve nonblocking admission, one worker, 1000 pending production limit and five-second publish timeout. QoS 0 success means an outgoing write callback, not remote acknowledgement or durable receipt. Do not
  add retries, synthetic clears/expiry, persistence or parallel workers.
- Keep the bridge status limited to counters/flags used by `/status`; do not store a second copy of target credentials for unused metadata. Always send RETAIN=0 regardless of the incoming bit.
- Test disconnected admission, queue capacity, timeout cancellation, delayed
  callbacks, reconnect, shutdown and non-retained ordering; use the [external TLS check](../../tests/external/target-tls/README.md) for certificate and hostname boundaries. Run
  `tests/target_network.rs` for connection or forwarding changes.

The optional sender is the sole admission gate; no separate stopping flag. Shutdown closes admission before draining; the worker may continue sending existing work while the sink is connected. Count abandoned pending messages after abort/join. Expose pending depth via `/status`.

Default exact status/packets/neighbors leaf matching is case-insensitive for compatibility; preserve the original topic. Never implicitly export reserved roots.
