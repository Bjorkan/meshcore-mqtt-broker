# Outbound integrations

[Home](../README.md) · [All documentation](README.md)

These features are optional. If you have not installed the broker yet, start with [deployment](deployment.md#quick-start-with-docker-compose). Both integrations receive the original accepted observer data, not the redacted copy delivered to a subscriber. Configure their access and destination separately. Their queues are held in memory; they cannot guarantee delivery after a restart.

## Target MQTT

Use Target MQTT when another MQTT broker should receive MeshCore telemetry, for example to feed a separate dashboard or data-processing system. Add the following settings to config.yaml and replace the placeholders.

```yaml
target_mqtt:
  url: "mqtts://mqtt.example.org:8883"
  username: "<target-user>"
  password: "<target-secret>"
  reconnect_period_ms: 5000
  connect_timeout_ms: 30000
```

An empty URL disables forwarding. Use mqtts:// (default port 8883) for TLS or mqtt:// (default port 1883) for plaintext. This outbound connection uses ordinary MQTT over TCP, unlike the inbound WebSocket listener. Separate nonempty username and password settings override the corresponding URL credentials. URL credentials use percent decoding.

Use TLS for remote destinations. Certificate and hostname verification cannot be disabled. Omit the deprecated reject_unauthorized setting; false still prevents startup. For a private certificate authority (CA), mount the appropriate CA bundle and set SSL_CERT_FILE.

The bridge defaults to forwarding exact status, packets and neighbors topics (case-insensitive leaf matching, original topic preserved), preserving original bytes and RETAIN. Set `target_mqtt.forward_public_extensions: true` only if you intend to export polling, telemetry, battery, pollkey and future public extensions to the independently authorized target. It never forwards serial, internal, error or raw roots, including their descendants and case variants. Review downstream access before opting into expanded forwarding. It sends QoS 0 messages in queue order; a successful write is not a remote acknowledgement. A timed-out write cannot be mistaken for a later successful write: an abandoned completion triggers replacement of the connection, without replay. A reconnect uses a fresh connection without replaying old requests. If the destination is offline, the queue is full or a write fails or times out, the message is dropped rather than saved for later retry. The remote broker can keep retained data after this broker restarts.

After restarting with the integration enabled, check target.connected and the droppedMessages/successfulMessages counters in [status](operations.md#health-and-status).

### Beacon and Observer Poll

Connect Beacon directly to the broker over `wss://<broker-host>/mqtt` through a TLS reverse proxy. Use a dedicated Beacon account with the built-in FULL_ACCESS policy (policy `2`), as described in the [subscriber policy guide](policies.md). Beacon subscribes to `meshcore/#`; do not redact fields in signed polling messages. If Beacon connects to a separate Target MQTT broker instead, set `target_mqtt.forward_public_extensions: true` on this broker so the poll topics are forwarded.

The broker passes application signatures through unchanged. Beacon Server [v2.3.4](https://github.com/MeshCore-Beacon/beacon-server/releases/tag/v2.3.4) does not verify the v2 signatures on `polling` and `telemetry` from the [Observer Poll firmware](https://github.com/agessaman/MeshCore/tree/observer-firmware-poll) at commit [`f40e9e3`](https://github.com/agessaman/MeshCore/commit/f40e9e3). The [upstream Beacon fix](https://github.com/MeshCore-Beacon/beacon-server/commit/a2b81b8c092a21d6ca9c834244b7597331690940) adds support for those messages. Use a Beacon build containing that fix for this poll firmware, and verify poller registration and a fresh telemetry reading in staging before upgrading production. MQTT connectivity alone does not confirm that Beacon accepted either message.

## MeshCore.io

Enable this integration if you want to share cryptographically verified repeater, room and sensor adverts with the public MeshCore.io map. First use dry-run mode so you can inspect the behavior without uploading to the public service.

```yaml
meshcore_io:
  enabled: true
  dry_run: true
  private_key: ""
  workers: 1
  max_queued_uploads: 250
```

The integration extracts ADVERT candidates from accepted JSON packet messages using authenticated topic identity and the `raw` field, verifies their signatures, combines them with the four-value `radio` CSV from status messages (frequency, bandwidth, spreading factor, coding rate) and signs an HTTP upload request. Test ingress is not forwarded to MeshCore.io. Decoded `packet`, `payload` and `data` aliases, prefixed hex, labeled radio strings and separate radio fields are not supported by this integration; ordinary MQTT transport still forwards authorized JSON unchanged.

An empty signing key generates a new identity on startup. If you need a stable upload identity, configure a protected key: a 32-byte Ed25519 seed or valid 64-byte expanded MeshCore key, encoded as hexadecimal. The default API URL points to the public map uploader; use HTTPS for live uploads.

The integration accepts only exact non-test status and packets topics. It buffers at most 1024 ingress messages of at most 16 KiB each, limits the upload queue to the configured capacity (maximum 4096), and allows only one outstanding upload per node. A single bounded per-node terminal timestamp history avoids duplicate or premature reuploads, including permanent rejection and dry-run; transient exhausted jobs do not advance it. Both caches evict their oldest entries at capacity. A node's last processed advert stops suppressing uploads after 72 hours of elapsed broker time, so a corrected device clock can recover without a restart; no periodic cleanup is needed. Under sustained overload, optional integration work is dropped without delaying MQTT delivery. Transport errors and HTTP 408, 429 or 5xx can be retried after the configured fixed delay unless the response carries a terminal API code. The API response code `NODES_INSERTED` on a successful HTTP response indicates acceptance; `ERR_ADVERT_*` and `ERR_COORDS_*` indicate permanent rejection. Other successful HTTP responses and other 4xx responses are terminal, not proof of acceptance. Invalid local adverts and signatures are not retried. Only missing radio information causes a short bounded ingress retry while waiting for status data. A full upload queue drops the work immediately; no secondary capacity-retry system. Restart clears the queues, caches and counters. Dry-run signs the request locally but skips the HTTP call; it is counted as a completed job, not an accepted remote upload.

Inspect /status and sanitized logs before disabling dry_run. Verify intended public data exposure. See [configuration](configuration.md), [operations](operations.md), [Target MQTT implementation](../src/target_mqtt/README.md), [MeshCore.io implementation](../src/meshcore_io/README.md) and [external tests](../tests/external/README.md).

Remote plaintext destinations require explicit `allow_insecure_transport: true` in the relevant integration section. Literal loopback IPs and localhost remain available for local tests. Use TLS for production. The bridge stops admitting new messages during shutdown and attempts to drain its existing queue for up to five seconds; remaining messages are counted as dropped before stopping the sink.

MeshCore.io exposes accepted, rejected and dry-run completions and an aggregate `ingressDropped` counter in `/status`; ordinary packet traffic without ADVERT work is not a failure. The first and power-of-two ingress losses log a reason. `NODES_INSERTED` indicates remote acceptance only on successful HTTP status. Signed uploads do not follow redirects.

Radio samples are scoped to IATA, authenticated observer and exact connection generation. After reconnect, send status again; a packet may wait for a late same-generation status, but cannot use a prior connection's radio settings. Each admitted upload contains its radio parameters; there are no capacity retries.

The signing and verified per-node timestamp flow follow the [reference map uploader](https://github.com/recrof/map.meshcore.io-uploader/blob/dc88b71f45e0b900ba35d3e14b270bc4c4a8d536/index.mjs). Unlike that single-companion script, the broker isolates radio samples by session/IATA, bounds its queues and caches, and retries transient HTTP failures. There is no separate MQTT-payload deduplication cache.
