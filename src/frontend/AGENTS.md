# Frontend module instructions

This directory owns the shared plaintext listener in front of RMQTT. Follow
`src/AGENTS.md`; public TLS remains the responsibility of the trusted reverse proxy; edge blocking/rate limits may use CrowdSec.

- `server.rs` dispatches unauthenticated `GET /status`, rejects other HTTP
  routes and forwards WebSocket upgrades to RMQTT (which handles `/` and `/mqtt` negotiation) without changing MQTT bytes or subprotocol headers. Keep status method rejection and `Cache-Control: no-store`; do not turn status into an integration-readiness guarantee.
- `proxy.rs` trusts `X-Forwarded-For` only from configured proxy networks,
  walks the chain from the right and emits the RMQTT PROXY protocol source.
  Never trust an untrusted transport peer's forwarding headers; malformed chains fall back to the transport address. Keep the PROXY-enabled RMQTT listener loopback-only.
- `websocket.rs` enforces the configured complete-message limit across
  fragmented frames, preserves control frames and already-read trailing bytes, uses checked lengths and streaming buffers, and bounds header reads to 16 KiB/10 seconds. Keep the 4096 external connection semaphore and configured RMQTT packet limit in `main.rs` aligned with frontend limits.
- `status.rs` preserves the documented stateless JSON shape and must not
  expose credentials. `health.rs` requires HTTP 200 and `status=ok`, `storage=stateless` and
  owns portable shutdown-signal handling.
- Changes require focused HTTP/proxy/frame tests, MQTT-over-WebSocket wire
  tests and the container/Compose smoke checks. Keep request parsing bounded
  and do not add a second public listener.

The status response includes aggregate retained usage and rejection counts, derived from the same authoritative retained store. Acquire its async snapshot without holding other locks; never expose retained topic names, keys or contents.

Reserve ingress capacity for the effective client address before opening a loopback WebSocket. Keep its permit through transport close. HTTP status remains outside this quota.

Subscribe to blocklist updates before admission. Race each transport against address revocation, including sockets still waiting for CONNECT.

Count one socket per successful HTTP 101 upgrade through transport drop. Measure pending encoded bytes including the next write, and preserve streaming backpressure and the existing status schema.
