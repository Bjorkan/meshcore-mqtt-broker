# Beacon/Paho external compatibility check

[External integration checks](../README.md) · [Development](../../../docs/development.md)

This program uses the actual Eclipse Paho Go client as a FULL_ACCESS Beacon-style
subscriber and as a firmware-style Ed25519 observer. It verifies `/mqtt`, a QoS
1 `meshcore/#` subscription, QoS 1 status PUBACK, QoS 0 packets/neighbors,
disconnect/reconnect, resubscribe, absence of retained replay and fresh live
delivery for all three telemetry topics. Credentials and the observer key are
synthetic; no retained fixtures are created.

From this directory, run the probe against an isolated local test broker configured with subscriber `full` / `secret` (synthetic test credentials only), policy 2, allowed IATA `STO` and audience `integration`:

```sh
go run . -url ws://127.0.0.1:8883/mqtt
```

For production, use `-passive -timeout 30s` with its public
`wss://.../mqtt` URL and a FULL_ACCESS subscriber. Set the password using
`MQTT_PASSWORD`; avoid credentials in command arguments and logs. Passive mode
subscribes twice across a disconnect/reconnect and reports observed live/retained
counts by telemetry type without publishing. It requires some live traffic
and no retained traffic on each connection, but does not require every type to exist in a short
observation window. Missing types remain unverified by this mode.

Use `../run-deployment-wss.sh` for active deployment checks. It creates an
isolated broker and a temporary path through the actual Traefik endpoint.
Active mode uses a fresh random observer key, verifies all three exact topics,
payloads and cleared RETAIN flags, ignores unrelated traffic, and verifies
no replay before sending fresh live messages after reconnect. `-advert` publishes a fresh signed
synthetic ADVERT and radio status for the isolated HTTP image check.

This external check complements, rather than replaces, deterministic Rust CI.
Last Will authorization/takeover and policy projection remain covered by
[broker_core.rs](../../broker_core.rs), where socket termination and exact packets are
controlled reproducibly.
