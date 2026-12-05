# Outbound integrations

[Home](../README.md) · [All documentation](README.md)

These features are optional. If you have not installed the broker yet, start with [deployment](deployment.md#quick-start-with-docker-compose). Both integrations are independently authorized and process-local. They consume accepted original observer input, not a subscriber's redacted view. Review their data exposure independently. No durable delivery.

## Target MQTT

```yaml
target_mqtt:
  url: "mqtts://mqtt.example.org:8883"
  username: "<target-user>"
  password: "<target-secret>"
  reject_unauthorized: true
  reconnect_period_ms: 5000
  connect_timeout_ms: 30000
```

Empty URL disables. mqtt:// defaults to 1883 and mqtts:// to 8883; ordinary outbound TCP MQTT unlike inbound WS. Separate nonempty credentials override URL credentials independently; URL credentials are percent-decoded, not form-decoded. Use TLS. Certificate and hostname checks mandatory; false reject_unauthorized fails startup. For private CA mount appropriate bundle and configure SSL_CERT_FILE.

Only authorized observer-owned exact status, packets and neighbors telemetry is offered, original RETAIN preserved. A single bounded FIFO worker submits QoS 0 messages and records outgoing write callbacks. Offline, full queue, timeout or failed work drops; no durable retries or synthetic clears. Remote retention can outlive local restart. Watch target.connected, droppedMessages and successfulMessages.

## MeshCore.io

```yaml
meshcore_io:
  enabled: true
  dry_run: true
  private_key: ""
  workers: 1
  max_queued_uploads: 250
```

Start in dry-run. Extracts ADVERT candidates from authorized packets, verifies MeshCore advert signatures, uses radio state from status, signs HTTP upload requests for eligible repeater, room and sensor adverts. Test ingress not forwarded to this service. Empty signing key generates new key at startup; configure protected persistent key only if stable identity required. Key is 32-byte Ed25519 seed or valid 64-byte expanded MeshCore key encoded as hex. Default API URL is public map uploader; use HTTPS.

Bounded process-local queues, deduplication, per-node cooldown, workers and retries limit work. Transport errors and HTTP 408, 429, 5xx retryable; invalid adverts/signatures and permanent API failures terminal. Missing radio state may retry until status supplies it. Restart clears queue, caches, radio state, cooldowns and counters. Dry-run is not evidence remote service received anything.

Inspect /status and sanitized logs before disabling dry_run. Verify intended public data exposure. See [configuration](configuration.md), [operations](operations.md), [Target MQTT implementation](../src/target_mqtt/README.md), [MeshCore.io implementation](../src/meshcore_io/README.md) and [external tests](../tests/external/README.md).
