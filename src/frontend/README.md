# HTTP and WebSocket frontend

[Source map](../README.md) · [Deployment](../../docs/deployment.md) · [Operations](../../docs/operations.md)

This is the external transport boundary. It accepts plain HTTP, serves status and proxies WebSocket bytes to RMQTT on loopback. It does not implement MQTT authentication, TLS termination or subscription routing.

## Files

| File | Responsibility |
| --- | --- |
| [server.rs](server.rs) | `handle_frontend_connection`, `handle_admitted_connection`, status response and upgrade forwarding |
| [admission.rs](admission.rs) | `PendingHeaders`: per-address cap on connections still sending their HTTP header |
| [proxy.rs](proxy.rs) | `forwarded_source` and PROXY protocol v1 line |
| [websocket.rs](websocket.rs) | Header parsing, chained reader and bounded frame copying |
| [status.rs](status.rs) | `StatusState` and JSON counter snapshot |
| [health.rs](health.rs) | HTTP healthcheck, typed errors and shutdown signals |
| [tests.rs](tests.rs) | HTTP, proxy, upgrade and fragmentation tests |

## Connection flow

runtime.rs admits each external TCP stream with a `Semaphore` permit held for the lifetime of the task. When all 4096 are taken, loopback peers may use 8 reserved slots so the local healthcheck still reaches `/status`. A failed `accept()` (descriptor exhaustion, an aborted peer) is logged and retried after 100 ms; it never shuts the broker down. Before the header is read, `PendingHeaders` (in [admission.rs](admission.rs)) caps each transport address (IPv6 /64) at 16 connections awaiting their header; trusted proxies and loopback are not counted, and `handle_admitted_connection` releases the slot as soon as the header arrives. `read_header` uses a 16 KiB limit and ten-second timeout. It returns both the header and any bytes read beyond the delimiter, because an MQTT/WebSocket client may pipeline data.

GET /status is handled locally with HTTP 200, JSON and `Cache-Control: no-store`; other methods on that exact path return 405. A GET with WebSocket upgrade is forwarded to the loopback listener (RMQTT handles the MQTT upgrade/path negotiation). Other requests return 404.

For a trusted TCP peer, `forwarded_source` walks the `X-Forwarded-For` entries right-to-left, one hop at a time, until the first untrusted address, which is the source. Entries further left are client-controlled and never parsed, so malformed values there cannot hide the client behind the proxy. An unparsable entry reached during the walk (inside the trusted chain) falls back to the transport address. Untrusted transport peers always use the transport address. The selected source and local destination become a PROXY line written before the original HTTP request. The loopback listener must remain inaccessible externally.

`proxy_websocket` splits both streams and uses `tokio::select!`: upstream-to-client is a byte copy; client-to-upstream checks frame lengths and aggregate fragmented-message size. `Cursor::new(client_trailing).chain(...)` replays already-read bytes using Tokio's standard reader composition. Continuation frames share the accumulated budget, control frames do not count, and checked addition prevents overflow. Payloads stream through an 8 KiB buffer rather than allocating the declared length. RMQTT still enforces the MQTT packet limit and protocol validation. Keep the frontend frame limit and trusted-proxy/status boundary until equivalent support exists at the RMQTT listener; removing the loopback transport alone would remove protections.

## Status and health

`StatusState` shares the handler and optional integration handles; `body()` produces a fresh snapshot with uptime and instance ID. It is not a readiness test of every integration. `run_healthcheck` uses reqwest with configured timeout, requires HTTP 200 and verifies status=ok and storage=stateless. `shutdown_signal` waits for Ctrl-C or Unix SIGTERM.

See [frontend invariants](AGENTS.md) before changing proxy trust, buffering or admission.

Reserve ingress capacity for the effective client address before opening a loopback WebSocket. Keep its permit through transport close. HTTP status remains outside this quota.

Subscribe to blocklist updates before admission. Race each transport against address revocation, including sockets still waiting for CONNECT.

Count one socket per successful HTTP 101 upgrade through transport drop. Use the same streaming copy path in both statistics modes.
