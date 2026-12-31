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
    "maxAccountedBytes": 0,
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
| retained.entries, retained.accountedBytes | always zero; retained storage is disabled |
| retained.maxAccountedBytes | always zero; no retained storage budget |
| retained.capacityRejections | always zero; no retained quota |
| `target.enabled` | outbound bridge enabled |
| `target.connected` | target connection state (when enabled) |
| `target.successfulMessages` | successful outgoing QoS 0 write callbacks, not durable remote receipt |
| `target.droppedMessages` | offline, full queue, timeout, failed publish or shutdown-abandoned drops |
| `target.pendingMessages` | queued and active bridge messages |
| meshcoreIo.enabled | upload integration enabled |
| ingressPending | queued and active ingress work (maximum 1024) |
| jobsPending, jobsProcessing, jobsRetrying | upload job states |
| observerEntries, nodeEntries | radio and terminal-advert cache sizes, not global mesh totals |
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
| Successful SUBACK, no messages | actual publications, canonical IATA/key, concrete grants, protected roots, account regions, redaction drop |
| SUBACK 0x80 for a subscriber filter | the filter overlaps none of the account's read grants or regions (see [policies](policies.md#topic-matching-and-protected-routes)) |
| Unexpected missing fields | redact selectors and MQTT 5 property stripping |
| Duplicate observer disconnect | client ID collision, same-key takeover, stale connection errors |
| Status update rejected | observer ownership, IATA, JSON identity or size limits |
| Target disconnected or drops rise | URL, credentials, DNS, CA/hostname, remote availability, FIFO pressure |
| MeshCore.io jobs retry/drop | valid ADVERT, radio status, capacity, endpoint response and signing |
| Retained data disappeared | local retained storage is disabled; remote retention is independent |
| Memory growth | payload limits, concurrent sessions and ingress pressure |

Useful maintenance commands (see [upgrade and rollback](deployment.md#upgrades-and-rollback) before changing an image):

```sh
docker compose logs -f
docker compose restart
docker compose pull
docker compose up -d
docker compose down
```

Restarting or stopping the broker loses local runtime state. `broker.log_level` defaults to info; enable debug temporarily (edit the config file and restart), protect log access, sanitize before sharing. Usernames/client IDs and topics may be operationally sensitive.

### Reading client log lines

Lines about a client carry the same fields, so they can be filtered with `grep`. Text supplied by the client is quoted and escaped. `user` is the subscriber account or `v1_` plus the observer's public key. The following example uses synthetic values.

~~~text
WARN meshcore_mqtt_broker::mqtt::broker::denials: publish denied ip=192.0.2.1 user="v1_ABCD..." client_id="ESP32_a2F1FC" code=PUBLISH_RESERVED_SUBTOPIC reason="..." topic="meshcore/ORB/ABCD.../raw" repeated=118
~~~

A misconfigured client often repeats the same denied action for every packet. Publish, subscription and Last Will denials are therefore logged at `warn` once per user, action and code, then at most once an hour while they continue, also across reconnects. `repeated` is the number of denials left out since the previous line; it is absent when there were none. `topic` belongs to the denial that wrote the line. Set `broker.log_level: debug` to see every denial.

- A client that stops leaves its last count unreported. The `denied` field in [minute statistics](#minute-statistics) always counts every refused publication.
- `authentication denied` is never suppressed, because repeats can indicate password guessing.
- `PUBLISH_RATE_LIMITED` is also logged, so a client closed for exceeding its budget is visible.
- [Observer firmware](https://github.com/agessaman/MeshCore/blob/777cba150ddda8f38acd78c61b70660f8914a1bd/MQTT_IMPLEMENTATION.md) does not subscribe to its error topic, so its owner does not see the denial. The broker log is where it shows. Common fixes on that firmware:
  - `PUBLISH_RESERVED_SUBTOPIC` on `/raw`: `set mqtt.raw off`. It applies at once and to every broker the observer uses. `/packets` already contains the raw bytes.
  - `PUBLISH_UNKNOWN_IATA`, `PUBLISH_SECONDARY_IATA`: `set mqttN.iata <code>` with an allowed primary code, where `N` is the slot for this broker. `mqtt.iata` changes the default for every broker. This stops status, packets, raw and neighbors alike until it is fixed.
- Suppression state is bounded and local to the process. If it is full, new denials are logged without suppression.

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
| `PUBLISH_RATE_LIMITED` | publication budget exceeded, reduce rate or increase burst before reconnecting |
| `PUBLISH_PAYLOAD_TOO_LARGE` | reduce payload within configured/topic limits |
| `PUBLISH_INVALID_JSON` | send valid JSON object |
| `PUBLISH_ORIGIN_MISSING` | include nonempty origin_id except exact packets topic |
| `PUBLISH_ORIGIN_MISMATCH` | origin_id must match authenticated key |
| `PUBLISH_UNKNOWN_CLIENT` | authenticate first (ACL rejection reason for unknown identity) |
| `PUBLISH_INTERNAL_ERROR` | reserved compatibility code; not currently emitted |

Some enum variants are reserved or used only in particular paths. Listing a code does not guarantee emission by every protocol version. MQTT acknowledgements and disconnects differ from observer JSON notifications. A denial may trigger a delayed close; QoS 0 cannot guarantee notification arrival.

## Recovery

Save sanitized logs, exact image/commit, status snapshot and reproducible client steps before restart. Follow [rollback](deployment.md#upgrades-and-rollback). Rotate compromised credentials by editing configuration and restarting; revoke access in external services independently. Report security issues privately per [SECURITY.md](../SECURITY.md). RAM-only messages cannot be recovered.

Retained storage is disabled; all retained counters remain zero. Incoming RETAIN does not affect validation or routing. MQTT 5 explicit expiry still applies to ordinary MQTT delivery.

Session state is retained for at most five minutes after disconnect. Delayed observer Wills are not supported; configure immediate Wills. The broker deduplicates scheduled denial closes per connection generation.

The 4096 total-session limit includes offline sessions. RMQTT's per-session mailbox is bounded to 1024 buffered entries plus one sender slot. At saturation, messages may be dropped and a new connection refused; reduce fan-out/publish rates and check slow consumers.

### Observer registration

Set ingress.new_keys_per_ip_per_hour to 20 by default, or 0 to disable. The first verified admission of an unfamiliar key starts its hour. Reconnecting does not extend it. Accepted JSON, including status Wills, makes a key familiar across addresses for seven idle days. Serial responses and commands do not count. The oldest of 65,536 recent keys is evicted first. At 16,384 registration address groups or 65,536 pairs, enforce mode refuses new state only.

Every restart clears history. Measure the largest shared fleet before enforcement. A cold start with 25 keys behind one NAT and a limit of 20 leaves five waiting up to an hour. Use observe mode while sizing the threshold.

### Failed authentication

The default ingress.failed_logins_per_minute of 10 opens a hold of ingress.failed_login_block_seconds (300) on the tenth failure within 60 seconds of the first. Set the threshold to 0 to disable. Enforcement rejects new WebSocket upgrades with 429 and rechecks at CONNECT. A successful login does not clear other failures behind a NAT. Established peers remain connected. Credential errors and abandoned upgrades count once. Invalid HTTP, overload, quotas and shutdown are exempt. The fixed window table holds at most 16,384 address groups. While it is full, failures from addresses without a record are not counted; a full table never refuses an address.

### Live blocklist

Set ingress.blocklist_path to /run/meshcore-policy/blocked.txt and enable the read-only directory mount in compose.yaml.example. Make the directory traversable and the file readable by UID/GID 65532. An empty path disables loading. A configured file must be a readable regular file at startup. The broker checks every minute even in off mode. HTTP status remains available.

Use UTF-8, one rule per line. Blank lines and comments starting with # are ignored. Keys use 64 hexadecimal digits in either case. IP rules use full addresses or CIDR, including intentional /0 networks. IPv4-mapped hosts match native IPv4.

~~~text
# Example rules
192.0.2.14
198.51.100.0/25
2001:db8:42::/48
0123456789ABCDEF0123456789ABCDEF0123456789ABCDEF0123456789ABCDEF
~~~

Limit files to 1 MiB, 10,000 rules and 512 bytes per line. Write a temporary file in the same directory and rename it over the live file atomically. Invalid or missing replacements leave the last valid rules active. For rollback restore a saved copy with the same rename procedure, or install a valid empty file to clear all rules. Never delete the only valid file before restart. Matching connections close and must authenticate again after removal. Displaced owners are never restored.

## Minute statistics

The broker writes a plain [STATS] line to stdout every 60 seconds by default, even when the `broker` section is absent. Set `broker.stats_log: false` to disable these lines. Look in the normal container logs starting one minute after startup. HTTP status, MQTT topics, heartbeat and the healthcheck remain unchanged. The following example uses synthetic values.

~~~text
[STATS] publishers=12 subscribers=3 sockets=16 in=12.5/s (6.2KB/s) out=24.0/s denied=4 logins=7 failedLogins=2 queueFull=1 addressLimited=2 newKeysRefused=1 clockAhead=1 blocked=3 tracked=28 retained=0 simulated=0 capacity=0 cpu=3.5% rss=43008KiB
~~~

Rates use actual elapsed time. Missed intervals are skipped. Counts describe the interval unless listed as current values. Linux process measurements show NA when unavailable. Each counter rotates independently, so a publication and its byte count can fall into adjacent intervals.

| Fields | Interpretation |
| --- | --- |
| publishers, subscribers | Current authenticated connections by role, including successful admissions awaiting CONNACK. Disconnects and handshake failures release the exact generation. |
| sockets | Open external WebSockets after upgrade, including those awaiting CONNECT. |
| in, KB/s | Accepted client publications per second and their MQTT payload bytes per second divided by 1,024. Includes Wills and commands. Excludes generated system traffic. |
| out | Authorized recipient delivery decisions per second, including projected messages and retransmission passes. |
| denied | Refused client publish decisions, including Wills. Excludes subscriptions and delivery filtering. |
| logins, failedLogins | Auth admissions and classified credential failures or abandoned upgraded connections. |
| queueFull | RMQTT queue-full events for authenticated sessions. Several events can belong to one client. |
| addressLimited | Enforced per-address publish refusals included in denied. |
| newKeysRefused | CONNECT attempts refused by the distinct-key window. |
| clockAhead | Admitted observers with verified iat more than 300 seconds ahead. |
| blocked | Explicit host or key blocklist refusals and revocations. Excludes temporary login holds. |
| tracked | Current distinct JSON publishers active within seven days, subject to the bounded history. |
| retained | Current retained-store entries. Expected to stay zero. |
| cpu | Process CPU time over elapsed time. Multiple busy cores can exceed 100%. |
| rss | Current resident memory in KiB from Linux procfs. |
| simulated | Would-be socket, publication and registration refusals in observe mode. |
| capacity | Publication budget evictions and registration capacity events. |

The broker uses its own queue events and process metrics. It does not sample TCP backlogs, allocator internals or event-loop pauses. Statistics leave the WebSocket copy path and message payloads unchanged.
