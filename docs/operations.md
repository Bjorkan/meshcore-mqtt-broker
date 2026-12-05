# Operations and troubleshooting

[Home](../README.md) · [All documentation](README.md)

Use this guide to check whether the broker is running, interpret status counters and diagnose connection or message-delivery problems. For connectivity setup, see [deployment](deployment.md) and [connecting clients](protocol.md#connect-a-client).

## Health and status

Open the broker's /status URL or run curl against it. For the local quick start, use curl http://127.0.0.1:8883/status. The endpoint does not require authentication, so restrict external access if needed.

Example response (illustrative, integrations disabled):

```json
{
  "status": "ok",
  "storage": "stateless",
  "instanceId": "Broker-example",
  "uptimeMs": 3600000,
  "observers": 12,
  "retained": {
    "entries": 0,
    "accountedBytes": 0,
    "maxAccountedBytes": 67108864,
    "capacityRejections": 0
  },
  "target": {"enabled": false},
  "meshcoreIo": {
    "enabled": false,
    "ingressPending": 0,
    "jobsPending": 0,
    "jobsProcessing": 0,
    "jobsRetrying": 0,
    "observerEntries": 0,
    "nodeEntries": 0,
    "completedUploads": 0,
    "acceptedUploads": 0,
    "rejectedUploads": 0,
    "dryRunUploads": 0,
    "ingressDropped": 0,
    "droppedUploads": 0,
    "capacityRejectedUploads": 0
  }
}
```

| Field | Meaning |
| --- | --- |
| status, storage | process reports ok, RAM-only storage |
| instanceId | generated per startup; change indicates restart |
| uptimeMs | elapsed milliseconds since status state initialization |
| observers | number of keys registered as established owners, not all MQTT clients |
| retained.entries, retained.accountedBytes | current retained usage, after expiry purge; accounted bytes are not process RSS |
| retained.maxAccountedBytes | global accounted-byte budget |
| retained.capacityRejections | retained writes rejected at global or observer quota |
| `target.enabled` | outbound bridge enabled |
| `target.connected` | target connection state (when enabled) |
| `target.successfulMessages` | successful outgoing QoS 0 write callbacks, not durable remote receipt |
| `target.droppedMessages` | offline, full queue, timeout, failed publish or shutdown-abandoned drops |
| `target.pendingMessages` | queued and active bridge messages |
| meshcoreIo.enabled | upload integration enabled |
| ingressPending | queued and active ingress work (maximum 1024) |
| jobsPending, jobsProcessing, jobsRetrying | upload job states |
| observerEntries, nodeEntries | radio and accepted-advert cache sizes, not global mesh totals |
| completedUploads | finished jobs, including terminal HTTP rejections and dry-run |
| acceptedUploads, rejectedUploads, dryRunUploads | separate completion outcomes |
| ingressDropped | aggregate ingress losses: oversize, full queue, invalid advert or exhausted missing-radio retry; bounded logs include the reason |
| droppedUploads | dropped upload work |
| capacityRejectedUploads | work rejected at capacity |

When Target MQTT is disabled, only its enabled field is returned. MeshCore.io counters appear even when disabled. Counters and cache state reset on restart.

Compare snapshots over time instead of interpreting a single counter in isolation. If the process is healthy but the observer count is zero, check observer connections. If Target is disconnected or its drop counter rises, check the destination. If MeshCore.io work keeps accumulating or retrying, check the remote endpoint and queue capacity. A healthy status response alone does not prove that fresh telemetry is arriving or integrations are working. Source: [status.rs](../src/frontend/status.rs).

## Troubleshooting

Use docker compose ps, docker compose logs --tail=100, docker compose logs -f, and docker stats. Probe private /status and the 30-second non-retained heartbeat with a permitted account.

| Symptom | Check |
| --- | --- |
| Connection refused / 404 | host/port, WS path / or /mqtt, reverse proxy, TLS |
| CONNACK denied | credentials, subscriber limit, signature, audience and clock |
| Successful SUBACK, no messages | actual publications, canonical IATA/key, concrete grants, protected roots, redaction drop |
| Unexpected missing fields | redact selectors and MQTT 5 property stripping |
| Duplicate observer disconnect | client ID collision, same-key takeover, stale connection errors |
| Status update rejected | observer ownership, IATA, JSON identity or size limits |
| Target disconnected or drops rise | URL, credentials, DNS, CA/hostname, remote availability, FIFO pressure |
| MeshCore.io jobs retry/drop | valid ADVERT, radio status, capacity, endpoint response and signing |
| Retained data disappeared | authorized clear, expiry or restart; remote retention independent |
| Memory growth | retained topic count, payload limits, concurrent sessions and ingress pressure |

Useful maintenance commands (see [upgrade and rollback](deployment.md#upgrades-and-rollback) before changing an image):

```sh
docker compose logs -f
docker compose restart
docker compose pull
docker compose up -d
docker compose down
```

Restarting or stopping the broker loses local runtime state. RUST_LOG defaults to info; enable debug temporarily, protect log access, sanitize before sharing. Usernames/client IDs and topics may be operationally sensitive.

## Error reference

Use the error code (rather than the exact message text) when diagnosing observer failures. Stable code names come from [ObserverErrorCode](../src/mqtt/errors.rs). Auth errors normally appear in logs and CONNACK rejection, not an observer notification before connection. Publish and subscribe denial paths can use the observer's own error topic ([protocol](protocol.md)). Close behavior depends on path; do not infer disconnect from name alone.

| Code | Meaning / corrective action |
| --- | --- |
| `AUTH_INVALID_USERNAME_FORMAT` | use configured subscriber or v1_ identity |
| `AUTH_INVALID_PUBLIC_KEY` | check 64-hex Ed25519 key |
| `AUTH_MISSING_TOKEN` | supply signed observer token |
| `AUTH_INVALID_TOKEN` | verify header, claims, signature and encoding |
| `AUTH_INVALID_PASSWORD` | check subscriber credentials |
| `AUTH_WRONG_AUDIENCE` | align expected audience and token aud |
| `AUTH_STALE_TOKEN` | check exp, iat, age policy and clocks |
| `AUTH_SHUTTING_DOWN` | reserved compatibility code; not currently emitted |
| `AUTH_INTERNAL_ERROR` | reserved compatibility code; not currently emitted |
| `SUBSCRIBER_CONNECTION_LIMIT` | close unused sessions or review limit |
| `PUBLISH_NOT_MESHCORE_TOPIC` | use meshcore namespace |
| `PUBLISH_BAD_TOPIC_SHAPE` | check canonical topic structure, depth and command path |
| `PUBLISH_PLACEHOLDER_IATA` | replace XXX with primary IATA |
| `PUBLISH_TEST_INGRESS_DISABLED` | use permitted primary or explicitly enable test ingress for testing |
| `PUBLISH_INVALID_IATA_FORMAT` | use three-letter IATA code |
| `PUBLISH_SECONDARY_IATA` | use configured primary code |
| `PUBLISH_UNKNOWN_IATA` | verify allowed primary list |
| `PUBLISH_KEY_MISMATCH` | topic key must match authenticated observer |
| `PUBLISH_STALE_CONNECTION` | another established connection owns key; investigate duplicate sessions |
| `PUBLISH_STALE_STATUS` | reserved legacy code; no longer emitted (device clocks are not interpreted) |
| `PUBLISH_RESERVED_SUBTOPIC` | check protected root, command ACL or observer subscription |
| `PUBLISH_SERIAL_RESPONSE_INVALID` | three nonempty base64url-shaped parts required |
| `PUBLISH_PAYLOAD_TOO_LARGE` | reduce payload within configured/topic limits |
| `PUBLISH_INVALID_JSON` | send valid JSON object |
| `PUBLISH_ORIGIN_MISSING` | include nonempty origin_id except exact packets topic and retained clear |
| `PUBLISH_ORIGIN_MISMATCH` | origin_id must match authenticated key |
| `PUBLISH_UNKNOWN_CLIENT` | authenticate first (ACL rejection reason for unknown identity) |
| `PUBLISH_INTERNAL_ERROR` | reserved compatibility code; not currently emitted |

Some enum variants are reserved or used only in particular paths. Listing a code does not guarantee emission by every protocol version. MQTT acknowledgements and disconnects differ from observer JSON notifications. A denial may trigger a delayed close; QoS 0 cannot guarantee notification arrival.

## Recovery

Save sanitized logs, exact image/commit, status snapshot and reproducible client steps before restart. Follow [rollback](deployment.md#upgrades-and-rollback). Rotate compromised credentials by editing configuration and restarting; revoke access in external services independently. Report security issues privately per [SECURITY.md](../SECURITY.md). RAM-only messages cannot be recovered.

Retained capacity is bounded by the limits in [the MQTT protocol guide](protocol.md#retention-and-delivery). Watch the `retained storage quota exceeded` warnings (aggregated at powers of two). A rejected replacement preserves the previous retained value. Explicit retained clears and MQTT 5 expiry release quota; restart resets all state. Optional integration exports remain independent of local retention.

Session state is retained for at most five minutes after disconnect. Delayed observer Wills are not supported; configure immediate Wills. The broker deduplicates scheduled denial closes per connection generation.

The 4096 total-session limit includes offline sessions. RMQTT's per-session mailbox is bounded to 1024 buffered entries plus one sender slot. At saturation, messages may be dropped and a new connection refused; reduce fan-out/publish rates and check slow consumers. MQTT 5 QoS 1/2 retained quota failures are negative acknowledgements (0x97); other versions or QoS 0 disconnect on quota failure.
